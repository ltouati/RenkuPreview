// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use gpui::{
    AnyWindowHandle, Bounds, Context, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, ObjectFit, ParentElement, Pixels, Render, RenderImage, SharedString,
    StatefulInteractiveElement, Styled, StyledImage, Window, canvas, div, img, px, rgb, rgba,
};
use gpui_renku::RenkuPlatform;
use renku_kit::HaikuTheme;
use renku_kit::animation::{Animated, Edge, Motion, RenkuAnimateExt, Transition, ms};
use renku_kit::{
    MenuBarState, MenuItem, TopMenu, renku_menu_bar_backdrop, renku_menu_bar_height,
    renku_menu_bar_with_submenus,
};
use renku_preview::document::{
    DocumentTab, ExportFormat, OutlineItem, PageSlot, SidebarMode, ViewMode,
};
use renku_preview::i18n::Catalog;
use renku_preview::markup::{
    Annotation, AnnotationKind, source_to_view_rect, view_to_source_rect,
};
use renku_preview::open_dialog::{
    merge_open_paths, should_auto_open_file_dialog, show_native_open_dialog,
    show_native_save_dialog,
};
use renku_preview::recent::RecentDocuments;
use renku_preview::render::{
    MAX_FILE_BYTES, MAX_RASTER_DIM, RasterPage, decode_raster_image, parse_pdf, pdf_page_count,
    read_regular_bounded, render_pdf_page, render_pdf_page_from_doc,
};
use renku_window::{PrintJob, compute_print_target_px, print_page_setup};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const SIDEBAR_WIDTH: f32 = 210.0;
const MAX_MAIN_IMAGE_CACHE: usize = 8;
const MAX_PDF_PAGES: usize = 2_000;
const MAX_OPEN_TABS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreviewCmd {
    Open,
    OpenRecent(usize),
    ClearRecent,
    CloseTab,
    Export(ExportFormat),
    PageSetup,
    Print,
    Quit,
    Undo,
    Redo,
    ToggleFind,
    MovePageUp,
    MovePageDown,
    DeletePage,
    ToggleSidebar,
    SetSidebarMode(SidebarMode),
    SetViewMode(ViewMode),
    ZoomIn,
    ZoomOut,
    ZoomActual,
    PrevPage,
    NextPage,
    RotateLeft,
    RotateRight,
    FlipHorizontal,
    FlipVertical,
    ToggleMarkup,
    ToggleAdjust,
}

#[derive(Debug, Clone, Copy)]
struct MenuCapabilities {
    has_doc: bool,
    is_multi_page: bool,
    can_undo: bool,
    can_redo: bool,
    can_prev_page: bool,
    can_next_page: bool,
    can_move_up: bool,
    can_move_down: bool,
    sidebar_open: bool,
    sidebar_mode: SidebarMode,
    view_mode: ViewMode,
    flip_h: bool,
    flip_v: bool,
    markup_open: bool,
    adjust_open: bool,
}

struct TabRuntime {
    tab: DocumentTab,
    pdf_bytes: Option<Arc<Vec<u8>>>,
    raster_pages: HashMap<usize, RasterPage>,
    page_dims: HashMap<usize, (u32, u32)>,
    thumb_images: HashMap<usize, Arc<RenderImage>>,
    main_images: HashMap<(usize, u32, u16), Arc<RenderImage>>,
    main_image_order: VecDeque<(usize, u32, u16)>,
}

pub struct PreviewView {
    platform: Rc<RenkuPlatform>,
    window_handle: AnyWindowHandle,
    focus_handle: FocusHandle,
    theme: HaikuTheme,
    catalog: Catalog,
    tabs: Vec<TabRuntime>,
    active_tab: usize,
    next_tab_id: u64,
    dialog_open: bool,
    open_menu: Option<usize>,
    open_submenu: Option<usize>,
    recent_docs: RecentDocuments,
    sidebar_open: bool,
    sidebar_user_override: bool,
    sidebar_mode: SidebarMode,
    markup_open: bool,
    adjust_open: bool,
    search_open: bool,
    search_query: String,
    search_cursor: usize,
    active_tool: AnnotationKind,
    active_color: u32,
    page_bounds: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    rotation_anim: Animated<f32>,
    rotation_anim_slot: Option<usize>,
    rotation_anim_proxy: Option<RasterPage>,
    rotation_anim_image: Option<Arc<RenderImage>>,
    pending_drop_images: Vec<Arc<RenderImage>>,
    last_window_title: String,
    print_settings: Option<Vec<u8>>,
    print_cancel: Arc<AtomicBool>,
    toast: Option<(String, Instant)>,
}

impl Drop for PreviewView {
    fn drop(&mut self) {
        self.print_cancel.store(true, Ordering::Release);
    }
}

impl Focusable for PreviewView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl PreviewView {
    pub fn new(
        platform: Rc<RenkuPlatform>,
        theme: HaikuTheme,
        catalog: Catalog,
        files: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let window_handle = window.window_handle();
        let initial_files = merge_open_paths(files, platform.poll_app_open_paths());
        let mut tabs = Vec::new();
        let mut next_tab_id = 1u64;
        let mut recent_docs = RecentDocuments::load_default();
        let mut recorded_any = false;
        for path in initial_files.into_iter().take(MAX_OPEN_TABS) {
            if let Some(rt) = Self::open_file_tab(next_tab_id, path.clone()) {
                recent_docs.record(path);
                recorded_any = true;
                tabs.push(rt);
                next_tab_id += 1;
            }
        }
        if recorded_any {
            recent_docs.save_default();
        }
        let initial_sidebar = tabs.first().is_some_and(|rt| rt.tab.page_count() > 1);

        let mut view = Self {
            platform,
            window_handle,
            focus_handle,
            theme,
            catalog,
            tabs,
            active_tab: 0,
            next_tab_id,
            dialog_open: false,
            open_menu: None,
            open_submenu: None,
            recent_docs,
            sidebar_open: initial_sidebar,
            sidebar_user_override: false,
            sidebar_mode: SidebarMode::Thumbnails,
            markup_open: false,
            adjust_open: false,
            search_open: false,
            search_query: String::new(),
            search_cursor: 0,
            active_tool: AnnotationKind::Highlight,
            active_color: 0xFFE066,
            page_bounds: Rc::new(RefCell::new(HashMap::new())),
            rotation_anim: Animated::new(0.0),
            rotation_anim_slot: None,
            rotation_anim_proxy: None,
            rotation_anim_image: None,
            pending_drop_images: Vec::new(),
            last_window_title: String::new(),
            print_settings: None,
            print_cancel: Arc::new(AtomicBool::new(false)),
            toast: None,
        };
        view.start_incoming_file_watcher(cx);
        if view.tabs.is_empty() {
            // Wait briefly for the main window to activate AND for any Tracker
            // B_REFS_RECEIVED launch message to arrive before auto-opening the
            // native Open File dialog.
            view.open_file_dialog_delayed(Duration::from_millis(350), true, cx);
        } else {
            view.ensure_active_rendered();
        }
        view
    }

    fn poll_incoming_paths(&self) -> Vec<String> {
        let mut paths = self.platform.poll_app_open_paths();
        paths.extend(self.platform.poll_dropped_paths(self.window_handle));
        paths
    }

    fn open_incoming_paths(&mut self, paths: Vec<String>, cx: &mut Context<Self>) -> usize {
        let merged = merge_open_paths(Vec::new(), paths);
        if merged.is_empty() {
            return 0;
        }
        let mut opened = 0usize;
        let mut failed = 0usize;
        for path in merged {
            if self.open_or_focus_path(path) {
                opened += 1;
            } else {
                failed += 1;
            }
        }
        if opened > 0 {
            self.recent_docs.save_default();
            self.sync_sidebar_for_active_tab();
            self.ensure_active_rendered();
        }
        if failed > 0 {
            self.set_toast(format!(
                "Could not open {failed} file(s) — select a valid PDF or image"
            ));
        }
        cx.notify();
        opened
    }

    fn start_incoming_file_watcher(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
                let alive = this.update(cx, |view, cx| {
                    let paths = view.poll_incoming_paths();
                    if !paths.is_empty() {
                        view.open_incoming_paths(paths, cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn tr(&self, key: &str) -> String {
        self.catalog.tr(key).to_string()
    }

    fn sync_sidebar_for_active_tab(&mut self) {
        if !self.sidebar_user_override {
            self.sidebar_open = self
                .tabs
                .get(self.active_tab)
                .is_some_and(|rt| rt.tab.page_count() > 1);
        }
    }

    fn open_file_dialog(&mut self, cx: &mut Context<Self>) {
        self.open_file_dialog_delayed(Duration::ZERO, false, cx);
    }

    fn open_file_dialog_delayed(
        &mut self,
        delay: Duration,
        only_if_empty: bool,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open {
            return;
        }
        if delay.is_zero() {
            self.dialog_open = true;
        }
        cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
                let proceed = this
                    .update(cx, |view, cx| {
                        let pending = view.poll_incoming_paths();
                        let should_open = should_auto_open_file_dialog(
                            if only_if_empty { view.tabs.len() } else { 0 },
                            view.dialog_open,
                            &pending,
                        );
                        if !pending.is_empty() {
                            view.open_incoming_paths(pending, cx);
                        }
                        if should_open && (!only_if_empty || view.tabs.is_empty()) {
                            view.dialog_open = true;
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if !proceed {
                    return;
                }
            }
            let result = cx
                .background_executor()
                .spawn(async { show_native_open_dialog() })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.dialog_open = false;
                match result {
                    Ok(paths) => {
                        let mut opened = 0usize;
                        let mut failed = 0usize;
                        for path in paths {
                            if view.open_or_focus_path(path) {
                                opened += 1;
                            } else {
                                failed += 1;
                            }
                        }
                        if opened > 0 {
                            view.recent_docs.save_default();
                            view.sync_sidebar_for_active_tab();
                            view.ensure_active_rendered();
                        }
                        if failed > 0 {
                            view.set_toast(format!(
                                "Could not open {failed} file(s) — select a valid PDF or image"
                            ));
                        }
                    }
                    Err(e) => view.set_toast(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_or_focus_path(&mut self, path: PathBuf) -> bool {
        let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if let Some(idx) = self.tabs.iter().position(|rt| {
            rt.tab
                .path
                .as_ref()
                .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()) == canonical)
                .unwrap_or(false)
        }) {
            self.active_tab = idx;
            self.recent_docs.record(canonical);
            return true;
        }
        if self.tabs.len() >= MAX_OPEN_TABS {
            self.set_toast(format!(
                "Maximum of {MAX_OPEN_TABS} open tabs reached — close a tab first"
            ));
            return false;
        }
        let id = self.next_tab_id;
        if let Some(rt) = Self::open_file_tab(id, path) {
            self.recent_docs.record(canonical);
            self.tabs.push(rt);
            self.next_tab_id += 1;
            self.active_tab = self.tabs.len() - 1;
            true
        } else {
            false
        }
    }

    fn open_recent_index(&mut self, recent_idx: usize, window: &mut Window) {
        let Some(path) = self.recent_docs.entries().get(recent_idx).cloned() else {
            return;
        };
        if self.open_or_focus_path(path.clone()) {
            self.recent_docs.save_default();
            self.cancel_rotation_anim(window);
            self.sync_sidebar_for_active_tab();
            self.ensure_active_rendered();
        } else {
            self.recent_docs.remove(&path);
            self.recent_docs.save_default();
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            self.set_toast(format!("Could not open {name} — removed from recent documents"));
        }
    }

    fn open_file_tab(id: u64, path: PathBuf) -> Option<TabRuntime> {
        let bytes = read_regular_bounded(&path, MAX_FILE_BYTES).ok()?;
        let title = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Document".into());

        if bytes.starts_with(b"%PDF-") {
            let arc = Arc::new(bytes);
            let total = pdf_page_count(Arc::clone(&arc))?.min(MAX_PDF_PAGES);
            if total == 0 {
                return None;
            }
            let pages: Vec<PageSlot> = (0..total)
                .map(|i| PageSlot {
                    source_index: i,
                    rotation_deg: 0,
                    label: format!("Page {}", i + 1),
                    searchable_text: format!("{title} page {}", i + 1),
                })
                .collect();
            let mut tab = DocumentTab::new(id, title, Some(path), true, pages);
            tab.outline = (0..total.min(8))
                .map(|i| OutlineItem {
                    title: format!("Section {}", i + 1),
                    page_index: i,
                    level: 0,
                })
                .collect();
            Some(TabRuntime {
                tab,
                pdf_bytes: Some(arc),
                raster_pages: HashMap::new(),
                page_dims: HashMap::new(),
                thumb_images: HashMap::new(),
                main_images: HashMap::new(),
                main_image_order: VecDeque::new(),
            })
        } else {
            let raster = decode_raster_image(&bytes).ok()?;
            let dims = (raster.width, raster.height);
            let pages = vec![PageSlot {
                source_index: 0,
                rotation_deg: 0,
                label: "Image".into(),
                searchable_text: title.clone(),
            }];
            let tab = DocumentTab::new(id, title, Some(path), false, pages);
            let mut raster_pages = HashMap::new();
            raster_pages.insert(0, raster);
            let mut page_dims = HashMap::new();
            page_dims.insert(0, dims);
            Some(TabRuntime {
                tab,
                pdf_bytes: None,
                raster_pages,
                page_dims,
                thumb_images: HashMap::new(),
                main_images: HashMap::new(),
                main_image_order: VecDeque::new(),
            })
        }
    }

    fn close_tab_at(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        let removed = self.tabs.remove(idx);
        self.pending_drop_images
            .extend(removed.main_images.into_values());
        self.pending_drop_images
            .extend(removed.thumb_images.into_values());
        if self.tabs.is_empty() {
            self.active_tab = 0;
            self.markup_open = false;
            self.adjust_open = false;
            self.search_open = false;
            self.search_query.clear();
            self.sidebar_open = false;
            self.sidebar_user_override = false;
        } else {
            if self.active_tab >= self.tabs.len() {
                self.active_tab = self.tabs.len() - 1;
            }
            self.sync_sidebar_for_active_tab();
            self.ensure_active_rendered();
        }
    }

    fn ensure_active_rendered(&mut self) {
        let Some(rt) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        let cur_idx = rt.tab.current_page;
        let source_indices: Vec<usize> = rt.tab.pages.iter().map(|p| p.source_index).collect();

        // Render thumbnails (capped to first 12 for instant startup)
        for &src_idx in source_indices.iter().take(12) {
            if !rt.thumb_images.contains_key(&src_idx) {
                let page_raster = if let Some(existing) = rt.raster_pages.get(&src_idx) {
                    Some(existing.clone())
                } else if let Some(ref pdf) = rt.pdf_bytes {
                    render_pdf_page(Arc::clone(pdf), src_idx, 220)
                } else {
                    None
                };
                if let Some(rp) = page_raster {
                    rt.page_dims.entry(src_idx).or_insert((rp.width, rp.height));
                    if let Some(img) =
                        rp.to_gpui_image(&rt.tab.adjustments, src_idx, &rt.tab.annotations, 0)
                    {
                        rt.thumb_images.insert(src_idx, img);
                    }
                }
            }
        }

        // Render active page(s) with bounded cache eviction
        let visible_slots: Vec<usize> = match rt.tab.view_mode {
            ViewMode::SinglePage => vec![cur_idx],
            ViewMode::TwoPage => {
                if cur_idx + 1 < rt.tab.pages.len() {
                    vec![cur_idx, cur_idx + 1]
                } else {
                    vec![cur_idx]
                }
            }
        };
        let target_dim = (840.0 * rt.tab.zoom).clamp(320.0, 2200.0) as u32;
        for slot_idx in visible_slots {
            let Some(slot) = rt.tab.pages.get(slot_idx) else {
                continue;
            };
            let src_idx = slot.source_index;
            let rot = slot.rotation_deg;
            let key = (src_idx, target_dim / 64, rot);
            if !rt.main_images.contains_key(&key) {
                let raster = if let Some(existing) = rt.raster_pages.get(&src_idx) {
                    Some(existing.clone())
                } else if let Some(ref pdf) = rt.pdf_bytes {
                    render_pdf_page(Arc::clone(pdf), src_idx, target_dim)
                } else {
                    None
                };
                if let Some(rp) = raster {
                    rt.page_dims.insert(src_idx, (rp.width, rp.height));
                    if let Some(img) =
                        rp.to_gpui_image(&rt.tab.adjustments, src_idx, &rt.tab.annotations, rot)
                    {
                        while rt.main_images.len() >= MAX_MAIN_IMAGE_CACHE {
                            if let Some(oldest) = rt.main_image_order.pop_front() {
                                if let Some(evicted) = rt.main_images.remove(&oldest) {
                                    self.pending_drop_images.push(evicted);
                                }
                            } else {
                                break;
                            }
                        }
                        rt.main_images.insert(key, img);
                        rt.main_image_order.push_back(key);
                    }
                }
            }
        }
    }

    fn invalidate_active_renders(&mut self) {
        if let Some(rt) = self.tabs.get_mut(self.active_tab) {
            self.pending_drop_images
                .extend(rt.main_images.drain().map(|(_, im)| im));
            rt.main_image_order.clear();
            self.pending_drop_images
                .extend(rt.thumb_images.drain().map(|(_, im)| im));
        }
        self.ensure_active_rendered();
    }

    fn cancel_rotation_anim(&mut self, window: &mut Window) {
        self.rotation_anim.snap_to(0.0);
        self.rotation_anim_slot = None;
        self.rotation_anim_proxy = None;
        if let Some(prev) = self.rotation_anim_image.take() {
            let _ = window.drop_image(prev);
        }
    }

    fn start_rotation_anim(&mut self, delta_deg: i32) {
        let Some(rt) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        let slot_idx = rt.tab.current_page;
        let cur_visual = if self.rotation_anim_slot == Some(slot_idx)
            && !self.rotation_anim.is_settled()
        {
            self.rotation_anim.value()
        } else {
            0.0
        };
        rt.tab.rotate_current(delta_deg);
        let Some(slot) = rt.tab.pages.get(slot_idx) else {
            return;
        };
        let src_idx = slot.source_index;
        let new_rot = slot.rotation_deg;
        let adjustments = rt.tab.adjustments;
        let annotations = rt.tab.annotations.clone();
        let raw_raster = if let Some(existing) = rt.raster_pages.get(&src_idx) {
            Some(existing.clone())
        } else if let Some(ref pdf) = rt.pdf_bytes {
            render_pdf_page(Arc::clone(pdf), src_idx, 420)
        } else {
            None
        };
        if let Some(rp) = raw_raster {
            let proxy = rp.animation_proxy(&adjustments, src_idx, &annotations, new_rot, 420);
            self.rotation_anim_slot = Some(slot_idx);
            self.rotation_anim_proxy = Some(proxy);
            let start_offset = (cur_visual - delta_deg as f32).clamp(-360.0, 360.0);
            self.rotation_anim
                .animate_from_to(start_offset, 0.0, Motion::ease_out(ms(280)));
        }
        self.ensure_active_rendered();
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn export_current_page(&mut self, format: ExportFormat, cx: &mut Context<Self>) {
        if self.dialog_open {
            return;
        }
        let Some(rt) = self.tabs.get(self.active_tab) else {
            return;
        };
        let Some(slot) = rt.tab.pages.get(rt.tab.current_page) else {
            return;
        };
        let src_idx = slot.source_index;
        let rot = slot.rotation_deg;
        let adjustments = rt.tab.adjustments;
        let annotations = rt.tab.annotations.clone();
        let default_name = format!(
            "preview-page-{}.{}",
            rt.tab.current_page + 1,
            format.extension()
        );
        let dialog_title = format!("Export as {}", format.label());
        let raster = if let Some(existing) = rt.raster_pages.get(&src_idx) {
            Some(existing.clone())
        } else if let Some(ref pdf) = rt.pdf_bytes {
            render_pdf_page(Arc::clone(pdf), src_idx, 1600)
        } else {
            None
        };
        let Some(rp) = raster else {
            self.set_toast("No page raster available to export");
            return;
        };
        self.dialog_open = true;
        cx.spawn(async move |this, cx| {
            let chosen = cx
                .background_executor()
                .spawn(async move { show_native_save_dialog(&dialog_title, &default_name) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.dialog_open = false;
                match chosen {
                    Ok(Some(out)) => match rp.export_to_file(
                        &out,
                        format,
                        &adjustments,
                        src_idx,
                        &annotations,
                        rot,
                    ) {
                        Ok(()) => view.set_toast(format!("Exported to {}", out.display())),
                        Err(e) => view.set_toast(format!("Export failed: {e}")),
                    },
                    Ok(None) => {}
                    Err(e) => view.set_toast(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_page_setup(&mut self, cx: &mut Context<Self>) {
        if self.dialog_open {
            return;
        }
        let Some(rt) = self.tabs.get(self.active_tab) else {
            return;
        };
        let title = rt.tab.title.clone();
        let prev_settings = self.print_settings.clone();
        self.dialog_open = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { print_page_setup(&title, prev_settings.as_deref()) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.dialog_open = false;
                match result {
                    Ok(Some(bytes)) => {
                        view.print_settings = Some(bytes);
                        view.set_toast("Page setup updated");
                    }
                    Ok(None) => {}
                    Err(e) => view.set_toast(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn print_active_document(&mut self, cx: &mut Context<Self>) {
        if self.dialog_open {
            return;
        }
        let Some(rt) = self.tabs.get(self.active_tab) else {
            return;
        };
        if rt.tab.pages.is_empty() {
            self.set_toast("No pages to print");
            return;
        }
        let title = rt.tab.title.clone();
        let pages: Vec<(usize, u16)> = rt
            .tab
            .pages
            .iter()
            .map(|p| (p.source_index, p.rotation_deg))
            .collect();
        let pdf_bytes = rt.pdf_bytes.clone();
        let raster_pages = if pdf_bytes.is_none() {
            rt.raster_pages.clone()
        } else {
            HashMap::new()
        };
        let adjustments = rt.tab.adjustments;
        let annotations = rt.tab.annotations.clone();
        let prev_settings = self.print_settings.clone();
        let cancel_flag = Arc::clone(&self.print_cancel);
        cancel_flag.store(false, Ordering::Release);

        self.dialog_open = true;
        cx.spawn(async move |this, cx| {
            let outcome: Result<Option<(usize, Vec<u8>)>, String> = cx
                .background_executor()
                .spawn(async move {
                    let Some((mut job, info, updated_settings)) =
                        PrintJob::configure(&title, prev_settings.as_deref(), pages.len())?
                    else {
                        return Ok(None);
                    };

                    if cancel_flag.load(Ordering::Acquire) {
                        return Ok(None);
                    }
                    let parsed_pdf = match pdf_bytes {
                        Some(ref bytes) => {
                            Some(parse_pdf(Arc::clone(bytes)).ok_or_else(|| {
                                "Failed to parse PDF document for printing".to_string()
                            })?)
                        }
                        None => None,
                    };

                    job.begin()?;
                    let target_px = compute_print_target_px(
                        info.printable_width_pt,
                        info.printable_height_pt,
                        info.x_dpi,
                        info.y_dpi,
                        MAX_RASTER_DIM,
                    );

                    let mut spooled = 0usize;
                    for page_num in info.first_page..=info.last_page {
                        if cancel_flag.load(Ordering::Acquire) {
                            return Ok(None);
                        }
                        let Some(&(src_idx, rot_deg)) = pages.get(page_num - 1) else {
                            continue;
                        };
                        let raw_raster = if let Some(ref pdf) = parsed_pdf {
                            render_pdf_page_from_doc(pdf, src_idx, target_px)
                        } else {
                            raster_pages.get(&src_idx).cloned()
                        };
                        let Some(rp) = raw_raster else {
                            return Err(format!("Failed to render page {page_num} for printing"));
                        };
                        let print_page =
                            rp.to_print_rgba(&adjustments, src_idx, &annotations, rot_deg);
                        job.spool_rgba_page(
                            &print_page.rgba,
                            print_page.width,
                            print_page.height,
                        )?;
                        spooled += 1;
                    }

                    if spooled == 0 {
                        return Err("No pages in selected range".into());
                    }
                    if cancel_flag.load(Ordering::Acquire) {
                        return Ok(None);
                    }
                    job.commit()?;
                    Ok(Some((spooled, updated_settings)))
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.dialog_open = false;
                match outcome {
                    Ok(Some((count, updated))) => {
                        if !updated.is_empty() {
                            view.print_settings = Some(updated);
                        }
                        view.set_toast(format!(
                            "Sent {count} {} to printer",
                            if count == 1 { "page" } else { "pages" }
                        ));
                    }
                    Ok(None) => {}
                    Err(e) => view.set_toast(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn place_markup_at(&mut self, slot_idx: usize, norm_x: f32, norm_y: f32) {
        let tool = self.active_tool;
        let color = self.active_color;
        let (w, h) = match tool {
            AnnotationKind::StickyNote => (0.26_f32, 0.11_f32),
            AnnotationKind::Rectangle | AnnotationKind::Redact => (0.28, 0.10),
            AnnotationKind::Signature => (0.24, 0.08),
            _ => (0.30, 0.045),
        };
        let vx = (norm_x - w * 0.5).clamp(0.02, 1.0 - w - 0.02);
        let vy = (norm_y - h * 0.5).clamp(0.02, 1.0 - h - 0.02);
        if let Some(rt) = self.tabs.get_mut(self.active_tab)
            && let Some(slot) = rt.tab.pages.get(slot_idx)
        {
            let src_idx = slot.source_index;
            let (sx, sy, sw, sh) = view_to_source_rect(
                vx,
                vy,
                w,
                h,
                rt.tab.adjustments.flip_h,
                rt.tab.adjustments.flip_v,
                slot.rotation_deg,
            );
            rt.tab.add_annotation(Annotation {
                id: 0,
                page_source_index: src_idx,
                kind: tool,
                x: sx,
                y: sy,
                w: sw,
                h: sh,
                color_rgb: color,
                text: tool.label().to_string(),
            });
        }
        self.invalidate_active_renders();
        self.set_toast(format!("Added {} markup", tool.label()));
    }

    fn jump_search_match(&mut self, delta: isize) {
        let Some(rt) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        let matches = rt.tab.search_pages(&self.search_query);
        if let Some((next_cursor, target_page)) =
            step_search_match(&matches, self.search_cursor, delta)
        {
            self.search_cursor = next_cursor;
            rt.tab.current_page = target_page;
            self.ensure_active_rendered();
        }
    }

    fn capabilities(&self) -> MenuCapabilities {
        if let Some(rt) = self.tabs.get(self.active_tab) {
            let pages = rt.tab.page_count();
            let cur = rt.tab.current_page;
            MenuCapabilities {
                has_doc: true,
                is_multi_page: pages > 1,
                can_undo: rt.tab.can_undo(),
                can_redo: rt.tab.can_redo(),
                can_prev_page: cur > 0,
                can_next_page: cur + 1 < pages,
                can_move_up: pages > 1 && cur > 0,
                can_move_down: pages > 1 && cur + 1 < pages,
                sidebar_open: self.sidebar_open,
                sidebar_mode: self.sidebar_mode,
                view_mode: rt.tab.view_mode,
                flip_h: rt.tab.adjustments.flip_h,
                flip_v: rt.tab.adjustments.flip_v,
                markup_open: self.markup_open,
                adjust_open: self.adjust_open,
            }
        } else {
            MenuCapabilities {
                has_doc: false,
                is_multi_page: false,
                can_undo: false,
                can_redo: false,
                can_prev_page: false,
                can_next_page: false,
                can_move_up: false,
                can_move_down: false,
                sidebar_open: false,
                sidebar_mode: self.sidebar_mode,
                view_mode: ViewMode::SinglePage,
                flip_h: false,
                flip_v: false,
                markup_open: false,
                adjust_open: false,
            }
        }
    }

    fn execute_cmd(&mut self, cmd: PreviewCmd, window: &mut Window, cx: &mut Context<Self>) {
        self.open_menu = None;
        self.open_submenu = None;
        match cmd {
            PreviewCmd::Open => self.open_file_dialog(cx),
            PreviewCmd::OpenRecent(idx) => self.open_recent_index(idx, window),
            PreviewCmd::ClearRecent => {
                self.recent_docs.clear();
                self.recent_docs.save_default();
                self.set_toast("Cleared recent documents");
            }
            PreviewCmd::CloseTab => {
                self.cancel_rotation_anim(window);
                self.close_tab_at(self.active_tab);
            }
            PreviewCmd::Export(fmt) => self.export_current_page(fmt, cx),
            PreviewCmd::PageSetup => self.open_page_setup(cx),
            PreviewCmd::Print => self.print_active_document(cx),
            PreviewCmd::Quit => {
                self.print_cancel.store(true, Ordering::Release);
                window.remove_window();
                cx.quit();
            }
            PreviewCmd::Undo => {
                if let Some(rt) = self.tabs.get_mut(self.active_tab)
                    && rt.tab.undo()
                {
                    self.cancel_rotation_anim(window);
                    self.invalidate_active_renders();
                    self.set_toast("Undid last action");
                }
            }
            PreviewCmd::Redo => {
                if let Some(rt) = self.tabs.get_mut(self.active_tab)
                    && rt.tab.redo()
                {
                    self.cancel_rotation_anim(window);
                    self.invalidate_active_renders();
                    self.set_toast("Redid last action");
                }
            }
            PreviewCmd::ToggleFind => {
                if !self.tabs.is_empty() {
                    self.search_open = !self.search_open;
                    self.search_cursor = 0;
                    if !self.search_open {
                        self.search_query.clear();
                    }
                }
            }
            PreviewCmd::MovePageUp => {
                if let Some(rt) = self.tabs.get_mut(self.active_tab) {
                    let cur = rt.tab.current_page;
                    if cur > 0 && rt.tab.move_page(cur, cur - 1) {
                        self.cancel_rotation_anim(window);
                        self.invalidate_active_renders();
                    }
                }
            }
            PreviewCmd::MovePageDown => {
                if let Some(rt) = self.tabs.get_mut(self.active_tab) {
                    let cur = rt.tab.current_page;
                    if cur + 1 < rt.tab.page_count() && rt.tab.move_page(cur, cur + 1) {
                        self.cancel_rotation_anim(window);
                        self.invalidate_active_renders();
                    }
                }
            }
            PreviewCmd::DeletePage => {
                if let Some(rt) = self.tabs.get_mut(self.active_tab) {
                    let cur = rt.tab.current_page;
                    if rt.tab.delete_page(cur) {
                        self.cancel_rotation_anim(window);
                        self.invalidate_active_renders();
                        self.set_toast("Deleted page");
                    }
                }
            }
            PreviewCmd::ToggleSidebar => {
                if !self.tabs.is_empty() {
                    self.sidebar_user_override = true;
                    self.sidebar_open = !self.sidebar_open;
                }
            }
            PreviewCmd::SetSidebarMode(mode) => {
                if !self.tabs.is_empty() {
                    self.sidebar_user_override = true;
                    self.sidebar_open = true;
                    self.sidebar_mode = mode;
                }
            }
            PreviewCmd::SetViewMode(mode) => {
                if let Some(rt) = self.tabs.get_mut(self.active_tab) {
                    rt.tab.view_mode = mode;
                    self.ensure_active_rendered();
                }
            }
            PreviewCmd::ZoomIn => {
                if let Some(rt) = self.tabs.get_mut(self.active_tab) {
                    rt.tab.zoom_in();
                    self.ensure_active_rendered();
                }
            }
            PreviewCmd::ZoomOut => {
                if let Some(rt) = self.tabs.get_mut(self.active_tab) {
                    rt.tab.zoom_out();
                    self.ensure_active_rendered();
                }
            }
            PreviewCmd::ZoomActual => {
                if let Some(rt) = self.tabs.get_mut(self.active_tab) {
                    rt.tab.set_zoom(1.0);
                    self.ensure_active_rendered();
                }
            }
            PreviewCmd::PrevPage => {
                if let Some(rt) = self.tabs.get_mut(self.active_tab)
                    && rt.tab.current_page > 0
                {
                    rt.tab.current_page -= 1;
                    self.cancel_rotation_anim(window);
                    self.ensure_active_rendered();
                }
            }
            PreviewCmd::NextPage => {
                if let Some(rt) = self.tabs.get_mut(self.active_tab)
                    && rt.tab.current_page + 1 < rt.tab.page_count()
                {
                    rt.tab.current_page += 1;
                    self.cancel_rotation_anim(window);
                    self.ensure_active_rendered();
                }
            }
            PreviewCmd::RotateLeft => {
                self.start_rotation_anim(-90);
            }
            PreviewCmd::RotateRight => {
                self.start_rotation_anim(90);
            }
            PreviewCmd::FlipHorizontal => {
                if let Some(rt) = self.tabs.get_mut(self.active_tab) {
                    rt.tab.adjustments.flip_h = !rt.tab.adjustments.flip_h;
                    self.cancel_rotation_anim(window);
                    self.invalidate_active_renders();
                }
            }
            PreviewCmd::FlipVertical => {
                if let Some(rt) = self.tabs.get_mut(self.active_tab) {
                    rt.tab.adjustments.flip_v = !rt.tab.adjustments.flip_v;
                    self.cancel_rotation_anim(window);
                    self.invalidate_active_renders();
                }
            }
            PreviewCmd::ToggleMarkup => {
                if !self.tabs.is_empty() {
                    self.markup_open = !self.markup_open;
                }
            }
            PreviewCmd::ToggleAdjust => {
                if !self.tabs.is_empty() {
                    self.adjust_open = !self.adjust_open;
                }
            }
        }
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;
        let accel = mods.alt || mods.control || mods.platform;

        if key == "escape" {
            if self.open_menu.is_some() {
                self.open_menu = None;
                self.open_submenu = None;
                cx.notify();
                return;
            }
            if self.search_open {
                self.search_open = false;
                self.search_query.clear();
                cx.notify();
                return;
            }
            if self.markup_open {
                self.markup_open = false;
                cx.notify();
                return;
            }
            if self.adjust_open {
                self.adjust_open = false;
                cx.notify();
                return;
            }
            return;
        }

        if accel {
            let cmd = match key {
                "o" => Some(PreviewCmd::Open),
                "w" if !self.tabs.is_empty() => Some(PreviewCmd::CloseTab),
                "p" if !self.tabs.is_empty() => Some(PreviewCmd::Print),
                "q" => Some(PreviewCmd::Quit),
                "z" if mods.shift => Some(PreviewCmd::Redo),
                "z" => Some(PreviewCmd::Undo),
                "f" => Some(PreviewCmd::ToggleFind),
                "b" => Some(PreviewCmd::ToggleSidebar),
                "l" => Some(PreviewCmd::RotateLeft),
                "r" => Some(PreviewCmd::RotateRight),
                "=" | "+" => Some(PreviewCmd::ZoomIn),
                "-" => Some(PreviewCmd::ZoomOut),
                "0" => Some(PreviewCmd::ZoomActual),
                _ => None,
            };
            if let Some(c) = cmd {
                self.execute_cmd(c, window, cx);
                return;
            }
        }

        if self.search_open {
            if key == "backspace" {
                self.search_query.pop();
                self.search_cursor = 0;
                cx.notify();
            } else if key == "enter" {
                self.jump_search_match(if mods.shift { -1 } else { 1 });
                cx.notify();
            } else if let Some(ch) = event.keystroke.key_char.as_deref()
                && !ch.chars().all(|c| c.is_control())
                && self.search_query.len() < 80
            {
                self.search_query.push_str(ch);
                self.search_cursor = 0;
                cx.notify();
            }
            return;
        }

        if !self.tabs.is_empty() {
            match key {
                "right" | "pagedown" => self.execute_cmd(PreviewCmd::NextPage, window, cx),
                "left" | "pageup" => self.execute_cmd(PreviewCmd::PrevPage, window, cx),
                "=" | "+" => self.execute_cmd(PreviewCmd::ZoomIn, window, cx),
                "-" => self.execute_cmd(PreviewCmd::ZoomOut, window, cx),
                "0" => self.execute_cmd(PreviewCmd::ZoomActual, window, cx),
                _ => {}
            }
        }
    }

    fn palette(&self) -> PreviewPalette {
        if self.theme.is_dark() {
            PreviewPalette {
                bg: 0x1A1B1E,
                canvas: 0x141518,
                toolbar: 0x24262B,
                sidebar: 0x1E2024,
                surface: 0x2E3138,
                border: 0x363A43,
                text: 0xECEFF4,
                muted: 0x9BA3B0,
                accent: 0x3B82F6,
            }
        } else {
            PreviewPalette {
                bg: 0xECEEF2,
                canvas: 0xDFE3EA,
                toolbar: 0xF4F5F7,
                sidebar: 0xEBEEF3,
                surface: 0xFFFFFF,
                border: 0xD0D5DD,
                text: 0x1C1E21,
                muted: 0x5C6470,
                accent: 0x2F7CF6,
            }
        }
    }
}

#[derive(Clone, Copy)]
struct PreviewPalette {
    bg: u32,
    canvas: u32,
    toolbar: u32,
    sidebar: u32,
    surface: u32,
    border: u32,
    text: u32,
    muted: u32,
    accent: u32,
}

type MenuEntryRow = (MenuItem, Option<PreviewCmd>);
type SubmenuCmdMap = HashMap<(usize, usize), Vec<Option<PreviewCmd>>>;
type MenuSpec = (Vec<TopMenu>, Vec<Vec<Option<PreviewCmd>>>, SubmenuCmdMap);

fn build_menu_spec(
    caps: MenuCapabilities,
    recent_labels: &[String],
    tr: impl Fn(&str) -> String,
) -> MenuSpec {
    let mut recent_items = Vec::new();
    let mut recent_cmds = Vec::new();
    if recent_labels.is_empty() {
        recent_items.push(MenuItem::disabled(tr("No Recent Documents")));
        recent_cmds.push(None);
    } else {
        for (i, label) in recent_labels.iter().enumerate() {
            recent_items.push(MenuItem::action(label.clone()));
            recent_cmds.push(Some(PreviewCmd::OpenRecent(i)));
        }
        recent_items.push(MenuItem::Separator);
        recent_cmds.push(None);
        recent_items.push(MenuItem::action(tr("Clear Recent")));
        recent_cmds.push(Some(PreviewCmd::ClearRecent));
    }

    let entries: Vec<(String, Vec<MenuEntryRow>)> = vec![
        (
            tr("File"),
            vec![
                (
                    MenuItem::action(tr("Open…")).with_shortcut("Alt+O"),
                    Some(PreviewCmd::Open),
                ),
                (MenuItem::submenu(tr("Open Recent"), recent_items), None),
                (
                    MenuItem::action(tr("Close Tab"))
                        .with_shortcut("Alt+W")
                        .with_enabled(caps.has_doc),
                    Some(PreviewCmd::CloseTab),
                ),
                (MenuItem::Separator, None),
                (
                    MenuItem::action(tr("Export as PNG…")).with_enabled(caps.has_doc),
                    Some(PreviewCmd::Export(ExportFormat::Png)),
                ),
                (
                    MenuItem::action(tr("Export as JPEG…")).with_enabled(caps.has_doc),
                    Some(PreviewCmd::Export(ExportFormat::Jpeg)),
                ),
                (
                    MenuItem::action(tr("Export as WebP…")).with_enabled(caps.has_doc),
                    Some(PreviewCmd::Export(ExportFormat::Webp)),
                ),
                (MenuItem::Separator, None),
                (
                    MenuItem::action(tr("Page Setup…")).with_enabled(caps.has_doc),
                    Some(PreviewCmd::PageSetup),
                ),
                (
                    MenuItem::action(tr("Print…"))
                        .with_shortcut("Alt+P")
                        .with_enabled(caps.has_doc),
                    Some(PreviewCmd::Print),
                ),
                (MenuItem::Separator, None),
                (
                    MenuItem::action(tr("Quit")).with_shortcut("Alt+Q"),
                    Some(PreviewCmd::Quit),
                ),
            ],
        ),
        (
            tr("Edit"),
            vec![
                (
                    MenuItem::action(tr("Undo"))
                        .with_shortcut("Alt+Z")
                        .with_enabled(caps.can_undo),
                    Some(PreviewCmd::Undo),
                ),
                (
                    MenuItem::action(tr("Redo"))
                        .with_shortcut("Shift+Alt+Z")
                        .with_enabled(caps.can_redo),
                    Some(PreviewCmd::Redo),
                ),
                (MenuItem::Separator, None),
                (
                    MenuItem::action(tr("Find…"))
                        .with_shortcut("Alt+F")
                        .with_enabled(caps.has_doc),
                    Some(PreviewCmd::ToggleFind),
                ),
                (MenuItem::Separator, None),
                (
                    MenuItem::action(tr("Move Page Up")).with_enabled(caps.can_move_up),
                    Some(PreviewCmd::MovePageUp),
                ),
                (
                    MenuItem::action(tr("Move Page Down")).with_enabled(caps.can_move_down),
                    Some(PreviewCmd::MovePageDown),
                ),
                (
                    MenuItem::action(tr("Delete Page")).with_enabled(caps.is_multi_page),
                    Some(PreviewCmd::DeletePage),
                ),
            ],
        ),
        (
            tr("View"),
            vec![
                (
                    MenuItem::action(tr("Sidebar"))
                        .with_shortcut("Alt+B")
                        .with_checked(caps.sidebar_open)
                        .with_enabled(caps.has_doc),
                    Some(PreviewCmd::ToggleSidebar),
                ),
                (
                    MenuItem::action(tr("Thumbnails"))
                        .with_checked(caps.has_doc && caps.sidebar_mode == SidebarMode::Thumbnails)
                        .with_enabled(caps.has_doc),
                    Some(PreviewCmd::SetSidebarMode(SidebarMode::Thumbnails)),
                ),
                (
                    MenuItem::action(tr("Outline"))
                        .with_checked(caps.has_doc && caps.sidebar_mode == SidebarMode::Outline)
                        .with_enabled(caps.has_doc),
                    Some(PreviewCmd::SetSidebarMode(SidebarMode::Outline)),
                ),
                (MenuItem::Separator, None),
                (
                    MenuItem::action(tr("Single Page"))
                        .with_checked(caps.has_doc && caps.view_mode == ViewMode::SinglePage)
                        .with_enabled(caps.has_doc),
                    Some(PreviewCmd::SetViewMode(ViewMode::SinglePage)),
                ),
                (
                    MenuItem::action(tr("Two Pages"))
                        .with_checked(caps.has_doc && caps.view_mode == ViewMode::TwoPage)
                        .with_enabled(caps.is_multi_page),
                    Some(PreviewCmd::SetViewMode(ViewMode::TwoPage)),
                ),
                (MenuItem::Separator, None),
                (
                    MenuItem::action(tr("Zoom In"))
                        .with_shortcut("Alt++")
                        .with_enabled(caps.has_doc),
                    Some(PreviewCmd::ZoomIn),
                ),
                (
                    MenuItem::action(tr("Zoom Out"))
                        .with_shortcut("Alt+-")
                        .with_enabled(caps.has_doc),
                    Some(PreviewCmd::ZoomOut),
                ),
                (
                    MenuItem::action(tr("Actual Size"))
                        .with_shortcut("Alt+0")
                        .with_enabled(caps.has_doc),
                    Some(PreviewCmd::ZoomActual),
                ),
                (MenuItem::Separator, None),
                (
                    MenuItem::action(tr("Previous Page"))
                        .with_shortcut("Left")
                        .with_enabled(caps.can_prev_page),
                    Some(PreviewCmd::PrevPage),
                ),
                (
                    MenuItem::action(tr("Next Page"))
                        .with_shortcut("Right")
                        .with_enabled(caps.can_next_page),
                    Some(PreviewCmd::NextPage),
                ),
            ],
        ),
        (
            tr("Tools"),
            vec![
                (
                    MenuItem::action(tr("Rotate Left"))
                        .with_shortcut("Alt+L")
                        .with_enabled(caps.has_doc),
                    Some(PreviewCmd::RotateLeft),
                ),
                (
                    MenuItem::action(tr("Rotate Right"))
                        .with_shortcut("Alt+R")
                        .with_enabled(caps.has_doc),
                    Some(PreviewCmd::RotateRight),
                ),
                (MenuItem::Separator, None),
                (
                    MenuItem::action(tr("Flip Horizontal"))
                        .with_checked(caps.has_doc && caps.flip_h)
                        .with_enabled(caps.has_doc),
                    Some(PreviewCmd::FlipHorizontal),
                ),
                (
                    MenuItem::action(tr("Flip Vertical"))
                        .with_checked(caps.has_doc && caps.flip_v)
                        .with_enabled(caps.has_doc),
                    Some(PreviewCmd::FlipVertical),
                ),
                (MenuItem::Separator, None),
                (
                    MenuItem::action(tr("Markup Toolbar"))
                        .with_checked(caps.has_doc && caps.markup_open)
                        .with_enabled(caps.has_doc),
                    Some(PreviewCmd::ToggleMarkup),
                ),
                (
                    MenuItem::action(tr("Adjust Color"))
                        .with_checked(caps.has_doc && caps.adjust_open)
                        .with_enabled(caps.has_doc),
                    Some(PreviewCmd::ToggleAdjust),
                ),
            ],
        ),
    ];

    let mut top_menus = Vec::with_capacity(entries.len());
    let mut cmd_table = Vec::with_capacity(entries.len());
    for (title, rows) in entries {
        let mut items = Vec::with_capacity(rows.len());
        let mut cmds = Vec::with_capacity(rows.len());
        for (item, cmd) in rows {
            items.push(item);
            cmds.push(cmd);
        }
        top_menus.push(TopMenu::new(title, items));
        cmd_table.push(cmds);
    }
    let mut submenu_cmds = SubmenuCmdMap::new();
    submenu_cmds.insert((0, 1), recent_cmds);
    (top_menus, cmd_table, submenu_cmds)
}

fn compute_page_display_size(
    raw_dims: Option<(u32, u32)>,
    rotation_deg: u16,
    zoom: f32,
    two_page: bool,
    avail_canvas: (f32, f32),
) -> (f32, f32) {
    let (rw, rh) = raw_dims.unwrap_or((460, 590));
    let (ew, eh) = if rotation_deg % 180 == 90 {
        (rh.max(1) as f32, rw.max(1) as f32)
    } else {
        (rw.max(1) as f32, rh.max(1) as f32)
    };
    let (canvas_w, canvas_h) = avail_canvas;
    let max_base_w = if two_page {
        ((canvas_w - 16.0) * 0.5).max(160.0)
    } else {
        canvas_w.max(200.0)
    };
    let max_base_h = canvas_h.max(180.0);
    let base_scale = (max_base_w / ew).min(max_base_h / eh);
    let w = (ew * base_scale * zoom).clamp(140.0, 1440.0);
    let h = (eh * base_scale * zoom).clamp(120.0, 1240.0);
    (w.round(), h.round())
}

fn normalized_click_coords(
    click_x: f32,
    click_y: f32,
    origin_x: f32,
    origin_y: f32,
    width: f32,
    height: f32,
) -> (f32, f32) {
    if !click_x.is_finite()
        || !click_y.is_finite()
        || !origin_x.is_finite()
        || !origin_y.is_finite()
        || !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
    {
        return (0.5, 0.5);
    }
    let nx = ((click_x - origin_x) / width).clamp(0.0, 1.0);
    let ny = ((click_y - origin_y) / height).clamp(0.0, 1.0);
    (nx, ny)
}

fn step_search_match(matches: &[usize], current_cursor: usize, delta: isize) -> Option<(usize, usize)> {
    if matches.is_empty() {
        return None;
    }
    let len = matches.len() as isize;
    let cur = (current_cursor.min(matches.len() - 1)) as isize;
    let next = (cur + delta).rem_euclid(len) as usize;
    Some((next, matches[next]))
}

impl Render for PreviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for dead in self.pending_drop_images.drain(..) {
            let _ = window.drop_image(dead);
        }
        if !self.focus_handle.is_focused(window) {
            window.focus(&self.focus_handle, cx);
        }
        let desired_title = match self.tabs.get(self.active_tab) {
            Some(rt) => format!("{} — Preview", rt.tab.title),
            None => "Preview".to_string(),
        };
        if desired_title != self.last_window_title {
            self.last_window_title = desired_title.clone();
            window.set_window_title(&desired_title);
        }
        if let Some((_, ts)) = &self.toast
            && ts.elapsed() > Duration::from_secs(4)
        {
            self.toast = None;
        }
        let pal = self.palette();
        let has_doc = !self.tabs.is_empty();
        let show_tabs = self.tabs.len() >= 2;

        // Haiku Menu Bar (File | Edit | View | Tools)
        let caps = self.capabilities();
        let recent_labels = self.recent_docs.display_labels();
        let (top_menus, cmd_table, submenu_cmds) =
            build_menu_spec(caps, &recent_labels, |k| self.tr(k));
        let menu_bar_state = MenuBarState {
            menus: top_menus,
            open_menu: self.open_menu,
        };
        let entity_toggle = cx.entity().clone();
        let entity_hover = cx.entity().clone();
        let entity_sub_hover = cx.entity().clone();
        let entity_select = cx.entity().clone();
        let entity_sub_select = cx.entity().clone();
        let entity_dismiss = cx.entity().clone();
        let cmd_table = Arc::new(cmd_table);
        let submenu_cmds = Arc::new(submenu_cmds);
        let menu_bar = renku_menu_bar_with_submenus(
            &self.theme,
            &menu_bar_state,
            self.open_submenu,
            move |menu_idx, _ev, _window, app| {
                entity_toggle.update(app, |this, cx| {
                    this.open_menu = if this.open_menu == Some(menu_idx) {
                        None
                    } else {
                        Some(menu_idx)
                    };
                    this.open_submenu = None;
                    cx.notify();
                });
            },
            move |menu_idx, _window, app| {
                entity_hover.update(app, |this, cx| {
                    if this.open_menu.is_some() && this.open_menu != Some(menu_idx) {
                        this.open_menu = Some(menu_idx);
                        this.open_submenu = None;
                        cx.notify();
                    }
                });
            },
            move |sub_idx, _window, app| {
                entity_sub_hover.update(app, |this, cx| {
                    if this.open_submenu != sub_idx {
                        this.open_submenu = sub_idx;
                        cx.notify();
                    }
                });
            },
            move |menu_idx, item_idx, _ev, window, app| {
                let cmd = cmd_table
                    .get(menu_idx)
                    .and_then(|row| row.get(item_idx))
                    .copied()
                    .flatten();
                entity_select.update(app, |this, cx| {
                    if let Some(c) = cmd {
                        this.execute_cmd(c, window, cx);
                    } else {
                        this.open_menu = None;
                        this.open_submenu = None;
                        cx.notify();
                    }
                });
            },
            move |menu_idx, item_idx, sub_idx, _ev, window, app| {
                let cmd = submenu_cmds
                    .get(&(menu_idx, item_idx))
                    .and_then(|rows| rows.get(sub_idx))
                    .copied()
                    .flatten();
                entity_sub_select.update(app, |this, cx| {
                    if let Some(c) = cmd {
                        this.execute_cmd(c, window, cx);
                    } else {
                        this.open_menu = None;
                        this.open_submenu = None;
                        cx.notify();
                    }
                });
            },
        );
        let menu_backdrop = renku_menu_bar_backdrop(
            &self.theme,
            self.open_menu.is_some(),
            move |_ev, _window, app| {
                entity_dismiss.update(app, |this, cx| {
                    this.open_menu = None;
                    this.open_submenu = None;
                    cx.notify();
                });
            },
        );

        let tab_headers: Vec<(usize, String, bool)> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, rt)| (i, rt.tab.title.clone(), i == self.active_tab))
            .collect();

        let (
            cur_page,
            total_pages,
            zoom_pct,
            cur_rot,
            exposure,
            contrast,
            saturation,
            search_matches,
        ) = if let Some(rt) = self.tabs.get(self.active_tab) {
            let rot = rt
                .tab
                .pages
                .get(rt.tab.current_page)
                .map(|p| p.rotation_deg)
                .unwrap_or(0);
            (
                rt.tab.current_page,
                rt.tab.page_count(),
                (rt.tab.zoom * 100.0).round() as u32,
                rot,
                rt.tab.adjustments.exposure,
                rt.tab.adjustments.contrast,
                rt.tab.adjustments.saturation,
                rt.tab.search_pages(&self.search_query),
            )
        } else {
            (0, 0, 100, 0, 0.0, 0.0, 0.0, Vec::new())
        };

        let doc_summary = self.tabs.get(self.active_tab).map(|rt| {
            if rt.tab.is_pdf {
                format!("PDF • {} page(s)", rt.tab.page_count())
            } else {
                "Image".to_string()
            }
        });

        // Document Tab Bar (shown only when 2+ documents are open)
        let tab_bar = show_tabs.then(|| {
            div()
                .w_full()
                .h(px(32.0))
                .px(px(8.0))
                .bg(rgb(pal.sidebar))
                .border_b_1()
                .border_color(rgb(pal.border))
                .flex()
                .items_center()
                .gap(px(4.0))
                .children(tab_headers.into_iter().map(|(i, title, active)| {
                    div()
                        .id(SharedString::from(format!("tab-{i}")))
                        .pl(px(10.0))
                        .pr(px(6.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .text_xs()
                        .text_color(rgb(if active { 0xFFFFFF } else { pal.text }))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.cancel_rotation_anim(window);
                            this.active_tab = i;
                            this.sync_sidebar_for_active_tab();
                            this.ensure_active_rendered();
                            cx.notify();
                        }))
                        .child(title)
                        .child(
                            div()
                                .id(SharedString::from(format!("tab-close-{i}")))
                                .px(px(4.0))
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .text_xs()
                                .text_color(rgb(if active { 0xE2E8F0 } else { pal.muted }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.cancel_rotation_anim(window);
                                        this.close_tab_at(i);
                                        cx.notify();
                                    }),
                                )
                                .child("×"),
                        )
                        .animated(
                            SharedString::from(format!("tab-anim-{i}")),
                            Motion::snappy(),
                        )
                        .bg(if active { pal.accent } else { pal.surface })
                }))
        });

        // On-demand Collapsible Markup Strip (toggled from Tools → Markup Toolbar)
        let markup_bar = (has_doc && self.markup_open).then(|| {
            let swatches = [0xFFE066u32, 0xFF6B6B, 0x4ECDC4, 0x3B82F6, 0x111827];
            div()
                .w_full()
                .h(px(38.0))
                .px(px(12.0))
                .bg(rgb(pal.surface))
                .border_b_1()
                .border_color(rgb(pal.border))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .children(AnnotationKind::TOOLBAR.into_iter().map(|tool| {
                            let active = self.active_tool == tool;
                            div()
                                .id(SharedString::from(format!("tool-{}", tool.label())))
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(5.0))
                                .cursor_pointer()
                                .text_xs()
                                .text_color(rgb(if active { 0xFFFFFF } else { pal.text }))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.active_tool = tool;
                                    cx.notify();
                                }))
                                .child(tool.label())
                                .animated(
                                    SharedString::from(format!("tool-anim-{}", tool.label())),
                                    Motion::snappy(),
                                )
                                .bg(if active { pal.accent } else { pal.toolbar })
                        })),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(pal.muted))
                                .child(self.tr("Click page to place")),
                        )
                        .children(swatches.into_iter().enumerate().map(|(i, col)| {
                            let sel = self.active_color == col;
                            div()
                                .id(SharedString::from(format!("swatch-{i}")))
                                .w(px(16.0))
                                .h(px(16.0))
                                .rounded_full()
                                .bg(rgb(col))
                                .border_2()
                                .border_color(rgb(if sel { pal.accent } else { pal.border }))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.active_color = col;
                                    cx.notify();
                                }))
                        }))
                        .child(self.strip_btn(
                            "btn-markup-undo",
                            &self.tr("Undo"),
                            false,
                            pal,
                            cx,
                            |this| {
                                if let Some(rt) = this.tabs.get_mut(this.active_tab)
                                    && rt.tab.undo()
                                {
                                    this.invalidate_active_renders();
                                }
                            },
                        ))
                        .child(self.strip_btn("btn-markup-close", "×", false, pal, cx, |this| {
                            this.markup_open = false;
                        })),
                )
                .animated("markup-bar", Motion::snappy())
                .transition(
                    true,
                    Transition::move_edge(Edge::Top, 8.0).combined(Transition::opacity_from(0.5)),
                )
        });

        // On-demand Adjust Color Strip (toggled from Tools → Adjust Color)
        let adjust_bar = (has_doc && self.adjust_open).then(|| {
            div()
                .w_full()
                .h(px(38.0))
                .px(px(12.0))
                .bg(rgb(pal.surface))
                .border_b_1()
                .border_color(rgb(pal.border))
                .flex()
                .items_center()
                .justify_between()
                .text_xs()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(14.0))
                        .child(self.adjust_control(
                            "exp",
                            &self.tr("Exposure"),
                            exposure,
                            pal,
                            cx,
                            |a, d| a.exposure = (a.exposure + d).clamp(-1.0, 1.0),
                        ))
                        .child(self.adjust_control(
                            "con",
                            &self.tr("Contrast"),
                            contrast,
                            pal,
                            cx,
                            |a, d| a.contrast = (a.contrast + d).clamp(-1.0, 1.0),
                        ))
                        .child(self.adjust_control(
                            "sat",
                            &self.tr("Saturation"),
                            saturation,
                            pal,
                            cx,
                            |a, d| a.saturation = (a.saturation + d).clamp(-1.0, 1.0),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(self.strip_btn(
                            "btn-adj-reset",
                            &self.tr("Reset"),
                            false,
                            pal,
                            cx,
                            |this| {
                                if let Some(rt) = this.tabs.get_mut(this.active_tab) {
                                    rt.tab.adjustments.exposure = 0.0;
                                    rt.tab.adjustments.contrast = 0.0;
                                    rt.tab.adjustments.saturation = 0.0;
                                }
                                this.invalidate_active_renders();
                            },
                        ))
                        .child(self.strip_btn("btn-adj-close", "×", false, pal, cx, |this| {
                            this.adjust_open = false;
                        })),
                )
                .animated("adjust-bar", Motion::snappy())
                .transition(
                    true,
                    Transition::move_edge(Edge::Top, 8.0).combined(Transition::opacity_from(0.5)),
                )
        });

        // On-demand Find Strip (toggled from Edit → Find…)
        let search_bar = (has_doc && self.search_open).then(|| {
            let match_summary = if self.search_query.is_empty() {
                String::new()
            } else if search_matches.is_empty() {
                "0 matches".to_string()
            } else {
                format!(
                    "{} / {}",
                    self.search_cursor.min(search_matches.len() - 1) + 1,
                    search_matches.len()
                )
            };
            div()
                .w_full()
                .h(px(36.0))
                .px(px(12.0))
                .bg(rgb(pal.toolbar))
                .border_b_1()
                .border_color(rgb(pal.border))
                .flex()
                .items_center()
                .justify_between()
                .text_xs()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(self.tr("Find:"))
                        .child(
                            div()
                                .w(px(240.0))
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(5.0))
                                .bg(rgb(pal.surface))
                                .border_1()
                                .border_color(rgb(pal.accent))
                                .text_color(rgb(if self.search_query.is_empty() {
                                    pal.muted
                                } else {
                                    pal.text
                                }))
                                .child(if self.search_query.is_empty() {
                                    self.tr("Type to search pages…")
                                } else {
                                    self.search_query.clone()
                                }),
                        )
                        .child(div().text_color(rgb(pal.muted)).child(match_summary))
                        .child(self.strip_btn(
                            "btn-find-prev",
                            &self.tr("Prev"),
                            false,
                            pal,
                            cx,
                            |this| {
                                this.jump_search_match(-1);
                            },
                        ))
                        .child(self.strip_btn(
                            "btn-find-next",
                            &self.tr("Next"),
                            false,
                            pal,
                            cx,
                            |this| {
                                this.jump_search_match(1);
                            },
                        )),
                )
                .child(self.strip_btn("btn-find-close", "×", false, pal, cx, |this| {
                    this.search_open = false;
                    this.search_query.clear();
                }))
                .animated("search-bar", Motion::ease_out(ms(150)))
                .transition(true, Transition::opacity_from(0.5))
        });

        // Collapsible Sidebar (auto-shown only for multi-page PDFs; toggleable from View → Sidebar)
        let sidebar = (has_doc && self.sidebar_open).then(|| {
            let mut sb = div()
                .w(px(SIDEBAR_WIDTH))
                .h_full()
                .bg(rgb(pal.sidebar))
                .border_r_1()
                .border_color(rgb(pal.border))
                .p(px(10.0))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .gap(px(4.0))
                        .child(self.strip_btn(
                            "sb-thumbs",
                            &self.tr("Thumbnails"),
                            self.sidebar_mode == SidebarMode::Thumbnails,
                            pal,
                            cx,
                            |this| {
                                this.sidebar_mode = SidebarMode::Thumbnails;
                            },
                        ))
                        .child(self.strip_btn(
                            "sb-outline",
                            &self.tr("Outline"),
                            self.sidebar_mode == SidebarMode::Outline,
                            pal,
                            cx,
                            |this| {
                                this.sidebar_mode = SidebarMode::Outline;
                            },
                        )),
                );

            if let Some(rt) = self.tabs.get(self.active_tab) {
                match self.sidebar_mode {
                    SidebarMode::Thumbnails => {
                        let items: Vec<(usize, String, Option<Arc<RenderImage>>)> = rt
                            .tab
                            .pages
                            .iter()
                            .enumerate()
                            .take(12)
                            .map(|(i, p)| {
                                (i, p.label.clone(), rt.thumb_images.get(&p.source_index).cloned())
                            })
                            .collect();
                        sb = sb.children(items.into_iter().map(|(i, label, thumb)| {
                            let active = i == cur_page;
                            div()
                                .id(SharedString::from(format!("thumb-{i}")))
                                .p(px(6.0))
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(4.0))
                                .border_2()
                                .border_color(rgb(if active { pal.accent } else { pal.border }))
                                .bg(rgb(pal.surface))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.cancel_rotation_anim(window);
                                    if let Some(rt) = this.tabs.get_mut(this.active_tab) {
                                        rt.tab.current_page = i;
                                    }
                                    this.ensure_active_rendered();
                                    cx.notify();
                                }))
                                .children(thumb.map(|t| {
                                    img(t)
                                        .w(px(110.0))
                                        .h(px(130.0))
                                        .object_fit(ObjectFit::Contain)
                                        .rounded(px(3.0))
                                }))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(if active { pal.accent } else { pal.muted }))
                                        .child(label),
                                )
                        }));
                    }
                    SidebarMode::Outline => {
                        let outline = rt.tab.outline.clone();
                        sb = sb.children(outline.into_iter().enumerate().map(|(i, item)| {
                            let active = item.page_index == cur_page;
                            div()
                                .id(SharedString::from(format!("outline-{i}")))
                                .px(px(8.0))
                                .py(px(6.0))
                                .rounded(px(5.0))
                                .cursor_pointer()
                                .text_xs()
                                .bg(rgb(if active { pal.accent } else { pal.sidebar }))
                                .text_color(rgb(if active { 0xFFFFFF } else { pal.text }))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.cancel_rotation_anim(window);
                                    if let Some(rt) = this.tabs.get_mut(this.active_tab) {
                                        rt.tab.current_page = item
                                            .page_index
                                            .min(rt.tab.page_count().saturating_sub(1));
                                    }
                                    this.ensure_active_rendered();
                                    cx.notify();
                                }))
                                .child(item.title)
                        }));
                    }
                }
            }
            sb.animated("preview-sidebar", Motion::snappy())
                .transition(true, Transition::opacity_from(0.55))
        });

        // Advance smooth rotation animation (if active) and reclaim prior atlas frame
        let rot_offset = self.rotation_anim.sample(window, cx);
        let active_rot_frame: Option<(usize, Arc<RenderImage>, u32, u32)> =
            if !self.rotation_anim.is_settled()
                && rot_offset.abs() > 0.35
                && let (Some(slot), Some(proxy)) =
                    (self.rotation_anim_slot, self.rotation_anim_proxy.as_ref())
            {
                if let Some((img, rw, rh)) = proxy.rotated_arbitrary_to_gpui(rot_offset, pal.canvas)
                {
                    if let Some(prev) = self.rotation_anim_image.replace(Arc::clone(&img)) {
                        let _ = window.drop_image(prev);
                    }
                    Some((slot, img, rw, rh))
                } else {
                    None
                }
            } else {
                if self.rotation_anim_image.is_some() || self.rotation_anim_proxy.is_some() {
                    self.rotation_anim_slot = None;
                    self.rotation_anim_proxy = None;
                    if let Some(prev) = self.rotation_anim_image.take() {
                        let _ = window.drop_image(prev);
                    }
                }
                None
            };

        let vp = window.viewport_size();
        let top_chrome_h = renku_menu_bar_height(&self.theme)
            + if show_tabs { 32.0 } else { 0.0 }
            + if has_doc && self.markup_open { 38.0 } else { 0.0 }
            + if has_doc && self.adjust_open { 38.0 } else { 0.0 }
            + if has_doc && self.search_open { 36.0 } else { 0.0 }
            + 26.0;
        let sidebar_w = if has_doc && self.sidebar_open {
            SIDEBAR_WIDTH
        } else {
            0.0
        };
        let avail_canvas = (
            (f32::from(vp.width) - sidebar_w - 40.0).max(200.0),
            (f32::from(vp.height) - top_chrome_h - 40.0).max(180.0),
        );

        // Main Document Canvas
        self.page_bounds.borrow_mut().clear();
        let mut canvas_pages = Vec::new();
        if let Some(rt) = self.tabs.get(self.active_tab) {
            let target_dim = (840.0 * rt.tab.zoom).clamp(320.0, 2200.0) as u32;
            let key_bucket = target_dim / 64;
            let two_page = rt.tab.view_mode == ViewMode::TwoPage && rt.tab.pages.len() > 1;
            let slots: Vec<usize> = if two_page && rt.tab.current_page + 1 < rt.tab.pages.len() {
                vec![rt.tab.current_page, rt.tab.current_page + 1]
            } else {
                vec![rt.tab.current_page]
            };
            let markup_active = self.markup_open;
            for (view_slot_i, slot_idx) in slots.into_iter().enumerate() {
                if let Some(slot) = rt.tab.pages.get(slot_idx) {
                    if let Some((anim_slot, ref anim_img, rw, rh)) = active_rot_frame
                        && anim_slot == slot_idx
                    {
                        let (rot_w, rot_h) = compute_page_display_size(
                            Some((rw, rh)),
                            0,
                            rt.tab.zoom,
                            two_page,
                            avail_canvas,
                        );
                        canvas_pages.push(
                            div()
                                .id(SharedString::from(format!("page-rot-{slot_idx}")))
                                .relative()
                                .w(px(rot_w))
                                .h(px(rot_h))
                                .bg(rgb(pal.canvas))
                                .overflow_hidden()
                                .child(img(Arc::clone(anim_img)).size_full().object_fit(ObjectFit::Contain))
                                .into_any_element(),
                        );
                        continue;
                    }
                    let src_idx = slot.source_index;
                    let raw_dims = rt.page_dims.get(&src_idx).copied();
                    let (page_w, page_h) = compute_page_display_size(
                        raw_dims,
                        slot.rotation_deg,
                        rt.tab.zoom,
                        two_page,
                        avail_canvas,
                    );
                    let page_img = rt
                        .main_images
                        .get(&(src_idx, key_bucket, slot.rotation_deg))
                        .cloned();
                    let annots: Vec<Annotation> = rt
                        .tab
                        .annotations
                        .iter()
                        .filter(|a| a.page_source_index == src_idx)
                        .cloned()
                        .collect();

                    let bounds_rec = Rc::clone(&self.page_bounds);
                    let bounds_tracker = canvas(
                        move |bounds, _window, _cx| {
                            bounds_rec.borrow_mut().insert(slot_idx, bounds);
                        },
                        |_, (), _, _| {},
                    )
                    .absolute()
                    .size_full();

                    let flip_h = rt.tab.adjustments.flip_h;
                    let flip_v = rt.tab.adjustments.flip_v;
                    let slot_rot = slot.rotation_deg;
                    let mut frame = div()
                        .id(SharedString::from(format!("page-slot-{slot_idx}")))
                        .relative()
                        .w(px(page_w))
                        .h(px(page_h))
                        .bg(rgb(0xFFFFFF))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(rgb(pal.border))
                        .overflow_hidden()
                        .child(bounds_tracker)
                        .children(page_img.map(|im| img(im).size_full().object_fit(ObjectFit::Contain)))
                        .children(annots.into_iter().map(move |a| {
                            let (vx, vy, vw, vh) = source_to_view_rect(
                                a.x, a.y, a.w, a.h, flip_h, flip_v, slot_rot,
                            );
                            let bg = if a.kind == AnnotationKind::Redact {
                                rgba(0x000000FF)
                            } else {
                                rgba((a.color_rgb << 8) | 0x99)
                            };
                            div()
                                .absolute()
                                .left(px(vx * page_w))
                                .top(px(vy * page_h))
                                .w(px(vw * page_w))
                                .h(px(vh * page_h))
                                .rounded(px(3.0))
                                .bg(bg)
                                .px(px(4.0))
                                .py(px(2.0))
                                .text_xs()
                                .text_color(rgb(0x1C1E21))
                                .child(if a.kind == AnnotationKind::StickyNote {
                                    a.text
                                } else {
                                    String::new()
                                })
                        }));

                    if markup_active {
                        frame = frame.cursor_pointer().on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                                if !this.markup_open {
                                    return;
                                }
                                let maybe_bounds = this.page_bounds.borrow().get(&slot_idx).copied();
                                let (nx, ny) = if let Some(b) = maybe_bounds {
                                    normalized_click_coords(
                                        f32::from(ev.position.x),
                                        f32::from(ev.position.y),
                                        f32::from(b.origin.x),
                                        f32::from(b.origin.y),
                                        f32::from(b.size.width),
                                        f32::from(b.size.height),
                                    )
                                } else {
                                    (0.5, 0.5)
                                };
                                this.place_markup_at(slot_idx, nx, ny);
                                cx.notify();
                            }),
                        );
                    }

                    let page_frame = frame
                        .animated(
                            SharedString::from(format!("page-card-slot-{view_slot_i}")),
                            Motion::ease_out(ms(160)),
                        )
                        .transition(true, Transition::opacity_from(0.55))
                        .into_any_element();
                    canvas_pages.push(page_frame);
                }
            }
        }

        let status_msg = self
            .toast
            .as_ref()
            .map(|(s, _)| s.clone())
            .unwrap_or_else(|| {
                if has_doc {
                    format!(
                        "Page {} of {}  •  Zoom {}%  •  Rotation {}°",
                        cur_page + 1,
                        total_pages.max(1),
                        zoom_pct,
                        cur_rot
                    )
                } else {
                    self.tr("No document open  •  Press Alt+O to open a PDF or image")
                }
            });

        let workspace = if has_doc {
            div()
                .flex_1()
                .w_full()
                .min_h(px(0.0))
                .flex()
                .overflow_hidden()
                .children(sidebar)
                .child(
                    div()
                        .flex_1()
                        .h_full()
                        .bg(rgb(pal.canvas))
                        .p(px(20.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(16.0))
                        .overflow_hidden()
                        .children(canvas_pages),
                )
                .into_any_element()
        } else {
            div()
                .flex_1()
                .w_full()
                .min_h(px(0.0))
                .bg(rgb(pal.canvas))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w(px(420.0))
                        .p(px(28.0))
                        .rounded(px(12.0))
                        .bg(rgb(pal.surface))
                        .border_1()
                        .border_color(rgb(pal.border))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            div()
                                .text_base()
                                .text_color(rgb(pal.text))
                                .child(self.tr("Open a PDF or Image")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(pal.muted))
                                .child(self.tr(
                                    "Supported formats: PDF • PNG • JPEG • WebP • GIF • BMP",
                                )),
                        )
                        .child(
                            div()
                                .id("btn-empty-open")
                                .mt(px(4.0))
                                .px(px(18.0))
                                .py(px(8.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.accent))
                                .text_color(rgb(0xFFFFFF))
                                .text_xs()
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_file_dialog(cx);
                                    cx.notify();
                                }))
                                .child(self.tr("Open File…")),
                        ),
                )
                .into_any_element()
        };

        div()
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .bg(rgb(pal.bg))
            .text_color(rgb(pal.text))
            .flex()
            .flex_col()
            .on_key_down(cx.listener(Self::on_key_down))
            .child(menu_bar)
            .children(tab_bar)
            .children(markup_bar)
            .children(adjust_bar)
            .children(search_bar)
            .child(workspace)
            .child(
                div()
                    .w_full()
                    .h(px(26.0))
                    .px(px(12.0))
                    .bg(rgb(pal.toolbar))
                    .border_t_1()
                    .border_color(rgb(pal.border))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(rgb(pal.muted))
                    .child(status_msg)
                    .child(doc_summary.unwrap_or_default()),
            )
            .children(menu_backdrop)
    }
}

impl PreviewView {
    fn strip_btn(
        &self,
        id: &'static str,
        label: &str,
        active: bool,
        pal: PreviewPalette,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .px(px(8.0))
            .py(px(3.0))
            .rounded(px(5.0))
            .cursor_pointer()
            .border_1()
            .border_color(rgb(if active { pal.accent } else { pal.border }))
            .text_xs()
            .text_color(rgb(if active { 0xFFFFFF } else { pal.text }))
            .on_click(cx.listener(move |this, _, _, cx| {
                action(this);
                cx.notify();
            }))
            .child(label.to_string())
            .animated(SharedString::from(format!("strip-anim-{id}")), Motion::snappy())
            .bg(if active { pal.accent } else { pal.toolbar })
    }

    fn adjust_control(
        &self,
        key: &'static str,
        label: &str,
        value: f32,
        pal: PreviewPalette,
        cx: &mut Context<Self>,
        mutate: impl Fn(&mut renku_preview::document::ImageAdjustments, f32) + Copy + 'static,
    ) -> impl IntoElement {
        let id_minus: SharedString = format!("btn-adj-{key}-m").into();
        let id_plus: SharedString = format!("btn-adj-{key}-p").into();
        div()
            .flex()
            .items_center()
            .gap(px(5.0))
            .child(div().text_color(rgb(pal.muted)).child(format!("{label}:")))
            .child(
                div()
                    .id(id_minus)
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(rgb(pal.toolbar))
                    .border_1()
                    .border_color(rgb(pal.border))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(rt) = this.tabs.get_mut(this.active_tab) {
                            mutate(&mut rt.tab.adjustments, -0.2);
                        }
                        this.invalidate_active_renders();
                        cx.notify();
                    }))
                    .child("-"),
            )
            .child(
                div()
                    .w(px(34.0))
                    .flex()
                    .justify_center()
                    .text_color(rgb(pal.text))
                    .child(format!("{value:+.1}")),
            )
            .child(
                div()
                    .id(id_plus)
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(rgb(pal.toolbar))
                    .border_1()
                    .border_color(rgb(pal.border))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(rt) = this.tabs.get_mut(this.active_tab) {
                            mutate(&mut rt.tab.adjustments, 0.2);
                        }
                        this.invalidate_active_renders();
                        cx.notify();
                    }))
                    .child("+"),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_four_haiku_menus_with_consistent_command_table_and_enable_states() {
        let empty_caps = MenuCapabilities {
            has_doc: false,
            is_multi_page: false,
            can_undo: false,
            can_redo: false,
            can_prev_page: false,
            can_next_page: false,
            can_move_up: false,
            can_move_down: false,
            sidebar_open: false,
            sidebar_mode: SidebarMode::Thumbnails,
            view_mode: ViewMode::SinglePage,
            flip_h: false,
            flip_v: false,
            markup_open: false,
            adjust_open: false,
        };
        let (menus, cmds, empty_sub_cmds) = build_menu_spec(empty_caps, &[], |s| s.to_string());
        assert_eq!(menus.len(), 4);
        assert_eq!(
            menus.iter().map(|m| m.title.as_str()).collect::<Vec<_>>(),
            vec!["File", "Edit", "View", "Tools"]
        );
        for (m, c) in menus.iter().zip(cmds.iter()) {
            assert_eq!(m.items.len(), c.len());
        }
        assert_eq!(empty_sub_cmds.get(&(0, 1)), Some(&vec![None]));
        // Open, Open Recent submenu, and Quit stay enabled even with no doc; Close Tab and Export are disabled
        assert!(matches!(
            &menus[0].items[0],
            MenuItem::Action {
                enabled: true,
                shortcut: Some(sc),
                ..
            } if sc == "Alt+O"
        ));
        assert!(matches!(
            &menus[0].items[1],
            MenuItem::Submenu { enabled: true, items, .. } if items.len() == 1
        ));
        assert!(matches!(
            &menus[0].items[2],
            MenuItem::Action { enabled: false, .. }
        ));
        assert!(matches!(
            menus[0].items.last(),
            Some(MenuItem::Action { enabled: true, .. })
        ));
        // Page Setup and Print (Alt+P) are disabled when no doc is open
        assert!(matches!(
            &menus[0].items[8],
            MenuItem::Action { enabled: false, .. }
        ));
        assert!(matches!(
            &menus[0].items[9],
            MenuItem::Action {
                enabled: false,
                shortcut: Some(sc),
                ..
            } if sc == "Alt+P"
        ));

        // Multi-page PDF enables Two Pages, Delete Page, shows active checkmarks, and populates Open Recent
        let pdf_caps = MenuCapabilities {
            has_doc: true,
            is_multi_page: true,
            can_undo: true,
            can_redo: true,
            can_prev_page: false,
            can_next_page: true,
            can_move_up: false,
            can_move_down: true,
            sidebar_open: true,
            sidebar_mode: SidebarMode::Thumbnails,
            view_mode: ViewMode::TwoPage,
            flip_h: true,
            flip_v: false,
            markup_open: true,
            adjust_open: false,
        };
        let recents = vec!["a.pdf".to_string(), "b.jpg".to_string()];
        let (pdf_menus, _, sub_cmds) = build_menu_spec(pdf_caps, &recents, |s| s.to_string());
        assert_eq!(
            sub_cmds.get(&(0, 1)),
            Some(&vec![
                Some(PreviewCmd::OpenRecent(0)),
                Some(PreviewCmd::OpenRecent(1)),
                None,
                Some(PreviewCmd::ClearRecent),
            ])
        );
        assert!(matches!(
            &pdf_menus[0].items[1],
            MenuItem::Submenu { enabled: true, items, .. } if items.len() == 4
        ));
        assert!(matches!(
            &pdf_menus[0].items[8],
            MenuItem::Action { enabled: true, .. }
        ));
        assert!(matches!(
            &pdf_menus[0].items[9],
            MenuItem::Action {
                enabled: true,
                shortcut: Some(sc),
                ..
            } if sc == "Alt+P"
        ));
        assert!(matches!(
            &pdf_menus[2].items[0],
            MenuItem::Action {
                checked: true,
                enabled: true,
                ..
            }
        ));
        assert!(matches!(
            &pdf_menus[3].items[3],
            MenuItem::Action {
                checked: true,
                enabled: true,
                ..
            }
        ));
    }

    #[test]
    fn computes_aspect_preserving_page_size_and_normalized_click_coords() {
        let (lw, lh) =
            compute_page_display_size(Some((1600, 900)), 0, 1.0, false, (800.0, 560.0));
        assert!(lw > lh && lw <= 800.0 && lh <= 560.0);
        let (rw, rh) =
            compute_page_display_size(Some((1600, 900)), 90, 1.0, false, (800.0, 560.0));
        assert!(rh > rw && rw <= 800.0 && rh <= 560.0);

        assert_eq!(
            normalized_click_coords(150.0, 200.0, 100.0, 100.0, 200.0, 400.0),
            (0.25, 0.25)
        );
        assert_eq!(
            normalized_click_coords(-10.0, 999.0, 0.0, 0.0, 100.0, 100.0),
            (0.0, 1.0)
        );
    }

    #[test]
    fn steps_search_matches_with_wraparound() {
        let matches = vec![1, 4, 7];
        assert_eq!(step_search_match(&matches, 0, 1), Some((1, 4)));
        assert_eq!(step_search_match(&matches, 2, 1), Some((0, 1)));
        assert_eq!(step_search_match(&matches, 0, -1), Some((2, 7)));
        assert_eq!(step_search_match(&[], 0, 1), None);
    }
}
