// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use gpui::{
    AnyElement, AnyWindowHandle, Bounds, Context, FocusHandle, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ObjectFit, ParentElement, Pixels, Point, Render, RenderImage, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, StyledImage, Subscription, Task, Window, canvas, div, img,
    px, rgb, rgba,
};
use gpui_renku::RenkuPlatform;
use renku_kit::animation::{Animated, Edge, Motion, RenkuAnimateExt, Transition, ms};
use renku_kit::{
    B_DARKEN_1_TINT, CaretBlinkState, HaikuTheme, MenuBarState, MenuItem, TopMenu,
    renku_menu_bar_backdrop, renku_menu_bar_height, renku_menu_bar_with_submenus, tint_color,
};
use renku_preview::document::{DocumentTab, ExportFormat, PageSlot, SidebarMode, ViewMode};
use renku_preview::i18n::Catalog;
use renku_preview::markup::{
    Annotation, AnnotationKind, source_to_view_rect, view_to_source_rect,
};
use renku_preview::open_dialog::{
    merge_open_paths, should_auto_open_file_dialog, show_native_open_dialog_with_title,
    show_native_save_dialog,
};
use renku_preview::recent::RecentDocuments;
use renku_preview::render::{
    MAX_FILE_BYTES, MAX_RASTER_DIM, RasterPage, decode_raster_image, inspect_pdf, parse_pdf,
    read_regular_bounded, render_pdf_page, render_pdf_page_from_doc,
};
use renku_window::{PrintJob, compute_print_target_px, print_page_setup};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const SIDEBAR_WIDTH: f32 = 210.0;
const TOAST_DURATION: Duration = Duration::from_secs(4);
const MAX_MAIN_IMAGE_CACHE: usize = 8;
const MAX_PDF_PAGES: usize = 2_000;
const MAX_OPEN_TABS: usize = 16;
const MAX_SIDEBAR_THUMBNAILS: usize = 100;
const THUMB_WINDOW_BEFORE: usize = 12;
const THUMB_WINDOW_AFTER: usize = 16;
const MAX_THUMB_CACHE: usize = 100;
const MAX_DISPLAY_DIM: f32 = 2400.0;

#[derive(Debug, Clone, Copy, PartialEq)]
struct PreviewLayoutMetrics {
    ui_scale: f32,
    tab_bar_h: f32,
    toolbar_h: f32,
    markup_bar_h: f32,
    adjust_bar_h: f32,
    search_bar_h: f32,
    status_bar_h: f32,
    sidebar_w: f32,
    thumb_w: f32,
    thumb_h: f32,
    search_input_w: f32,
    color_value_w: f32,
    zoom_value_w: f32,
    caret_h: f32,
    swatch_sz: f32,
    empty_card_w: f32,
    pad_x: f32,
    pad_y: f32,
    gap_sm: f32,
    gap_md: f32,
}

impl PreviewLayoutMetrics {
    fn for_theme(theme: &HaikuTheme) -> Self {
        let s = (theme.plain_font_size / 12.0).clamp(1.0, 2.0);
        Self {
            ui_scale: s,
            tab_bar_h: (32.0 * s).round(),
            toolbar_h: (36.0 * s).round(),
            markup_bar_h: (38.0 * s).round(),
            adjust_bar_h: (38.0 * s).round(),
            search_bar_h: (36.0 * s).round(),
            status_bar_h: (26.0 * s).round(),
            sidebar_w: (SIDEBAR_WIDTH * s).round(),
            thumb_w: (110.0 * s).round(),
            thumb_h: (130.0 * s).round(),
            search_input_w: (240.0 * s).round(),
            color_value_w: (36.0 * s).round(),
            zoom_value_w: (44.0 * s).round(),
            caret_h: (14.0 * s).round(),
            swatch_sz: (16.0 * s).round(),
            empty_card_w: (420.0 * s).round(),
            pad_x: (8.0 * s).round(),
            pad_y: (3.0 * s).round(),
            gap_sm: (4.0 * s).round(),
            gap_md: (8.0 * s).round(),
        }
    }
}

/// Adaptive polling interval for window-level drag-and-drop (`B_SIMPLE_DATA`)
/// fallback. `B_REFS_RECEIVED` (Tracker / `open`) is delivered event-driven at
/// 0 Hz via `Application::on_open_urls`; this coarse fallback backs off to
/// 2000 ms (0.5 Hz) when idle instead of spinning at 80 ms (12.5 Hz).
fn next_incoming_poll_delay(idle_polls: u32) -> Duration {
    match idle_polls {
        0..=3 => Duration::from_millis(250),
        4..=7 => Duration::from_millis(500),
        _ => Duration::from_millis(2000),
    }
}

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
    auto_open_dialog_scheduled: bool,
    open_menu: Option<usize>,
    open_submenu: Option<usize>,
    recent_docs: RecentDocuments,
    recent_storage_path: Option<PathBuf>,
    sidebar_open: bool,
    sidebar_user_override: bool,
    sidebar_mode: SidebarMode,
    sidebar_scroll: ScrollHandle,
    canvas_scroll: ScrollHandle,
    pan_drag_start: Option<(Pixels, Pixels, Pixels, Pixels)>,
    markup_open: bool,
    adjust_open: bool,
    search_open: bool,
    search_query: String,
    search_cursor: usize,
    search_caret: CaretBlinkState,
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
    toast_seq: u64,
    toast_timer: Option<Task<()>>,
    _incoming_watcher_task: Option<Task<()>>,
    _activation_sub: Option<Subscription>,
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
        Self::new_with_recent_path(
            platform,
            theme,
            catalog,
            files,
            RecentDocuments::default_storage_path(),
            window,
            cx,
        )
    }

    fn new_with_recent_path(
        platform: Rc<RenkuPlatform>,
        theme: HaikuTheme,
        catalog: Catalog,
        files: Vec<PathBuf>,
        recent_storage_path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let window_handle = window.window_handle();
        let initial_files = merge_open_paths(files, platform.poll_app_open_paths());
        let had_initial_files = !initial_files.is_empty();
        let mut tabs = Vec::new();
        let mut next_tab_id = 1u64;
        let mut recent_docs = recent_storage_path
            .as_deref()
            .map(RecentDocuments::load_from_file)
            .unwrap_or_default();
        let mut recorded_any = false;
        let mut failed_names = Vec::new();
        for path in initial_files.into_iter().take(MAX_OPEN_TABS) {
            if let Some(rt) = Self::open_file_tab(next_tab_id, path.clone(), &catalog) {
                recent_docs.record(path);
                recorded_any = true;
                tabs.push(rt);
                next_tab_id += 1;
            } else {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                failed_names.push(name);
            }
        }
        if recorded_any
            && let Some(ref storage) = recent_storage_path
        {
            let _ = recent_docs.save_to_file(storage);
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
            auto_open_dialog_scheduled: false,
            open_menu: None,
            open_submenu: None,
            recent_docs,
            recent_storage_path,
            sidebar_open: initial_sidebar,
            sidebar_user_override: false,
            sidebar_mode: SidebarMode::Thumbnails,
            sidebar_scroll: ScrollHandle::new(),
            canvas_scroll: ScrollHandle::new(),
            pan_drag_start: None,
            markup_open: false,
            adjust_open: false,
            search_open: false,
            search_query: String::new(),
            search_cursor: 0,
            search_caret: CaretBlinkState::new(),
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
            toast_seq: 0,
            toast_timer: None,
            _incoming_watcher_task: None,
            _activation_sub: None,
        };
        if !failed_names.is_empty() {
            let prefix = view.tr("Failed to open");
            view.set_toast(format!("{prefix}: {}", failed_names.join(", ")), cx);
        }
        view._activation_sub = Some(cx.observe_window_activation(window, |view, _window, cx| {
            let paths = view.poll_incoming_paths();
            if !paths.is_empty() {
                view.open_incoming_paths(paths, cx);
            }
        }));
        view.start_incoming_file_watcher(cx);
        if view.tabs.is_empty() && !had_initial_files {
            // Wait briefly for the main window to activate AND for any Tracker
            // B_REFS_RECEIVED launch message to arrive before auto-opening the
            // native Open File dialog. Never auto-open when explicit CLI paths
            // were passed and failed to open.
            view.auto_open_dialog_scheduled = true;
            view.open_file_dialog_delayed(Duration::from_millis(350), true, cx);
        } else if !view.tabs.is_empty() {
            view.ensure_active_rendered();
        }
        view
    }

    fn save_recent_docs(&self) {
        if let Some(ref storage) = self.recent_storage_path {
            let _ = self.recent_docs.save_to_file(storage);
        }
    }

    fn reset_canvas_scroll(&mut self) {
        self.canvas_scroll.set_offset(Point::default());
        self.pan_drag_start = None;
    }

    fn poll_incoming_paths(&self) -> Vec<String> {
        let mut paths = self.platform.poll_app_open_paths();
        paths.extend(self.platform.poll_dropped_paths(self.window_handle));
        paths
    }

    pub fn open_incoming_paths(&mut self, paths: Vec<String>, cx: &mut Context<Self>) -> usize {
        let merged = merge_open_paths(Vec::new(), paths);
        if merged.is_empty() {
            return 0;
        }
        let mut opened = 0usize;
        let mut failed = 0usize;
        for path in merged {
            if self.open_or_focus_path(path, cx) {
                opened += 1;
            } else {
                failed += 1;
            }
        }
        if opened > 0 {
            self.save_recent_docs();
            self.sync_sidebar_for_active_tab();
            self.ensure_active_rendered();
        }
        if failed > 0 {
            let count = failed.to_string();
            let msg = self.tr_fmt(
                "Could not open {count} file(s) — select a valid PDF or image",
                &[("{count}", &count)],
            );
            self.set_toast(msg, cx);
        }
        cx.notify();
        opened
    }

    fn start_incoming_file_watcher(&mut self, cx: &mut Context<Self>) {
        self._incoming_watcher_task = Some(cx.spawn(async move |this, cx| {
            let mut idle_polls: u32 = 0;
            loop {
                cx.background_executor()
                    .timer(next_incoming_poll_delay(idle_polls))
                    .await;
                let outcome = this.update(cx, |view, cx| {
                    let paths = view.poll_incoming_paths();
                    if !paths.is_empty() {
                        view.open_incoming_paths(paths, cx);
                        true
                    } else {
                        false
                    }
                });
                match outcome {
                    Ok(true) => idle_polls = 0,
                    Ok(false) => idle_polls = idle_polls.saturating_add(1),
                    Err(_) => break,
                }
            }
        }));
    }

    fn tr(&self, key: &str) -> String {
        self.catalog.tr(key).to_string()
    }

    fn tr_fmt(&self, key: &str, pairs: &[(&str, &str)]) -> String {
        self.catalog.tr_fmt(key, pairs)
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
        let open_title = self.tr("Open PDF or Image");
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
                .spawn(async move { show_native_open_dialog_with_title(&open_title) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.dialog_open = false;
                match result {
                    Ok(paths) => {
                        let mut opened = 0usize;
                        let mut failed = 0usize;
                        for path in paths {
                            if view.open_or_focus_path(path, cx) {
                                opened += 1;
                            } else {
                                failed += 1;
                            }
                        }
                        if opened > 0 {
                            view.save_recent_docs();
                            view.sync_sidebar_for_active_tab();
                            view.ensure_active_rendered();
                        }
                        if failed > 0 {
                            let count = failed.to_string();
                            let msg = view.tr_fmt(
                                "Could not open {count} file(s) — select a valid PDF or image",
                                &[("{count}", &count)],
                            );
                            view.set_toast(msg, cx);
                        }
                    }
                    Err(e) => {
                        let msg = view.tr(&e);
                        view.set_toast(msg, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_or_focus_path(&mut self, path: PathBuf, cx: &mut Context<Self>) -> bool {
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
            let max = MAX_OPEN_TABS.to_string();
            let msg = self.tr_fmt(
                "Maximum of {max} open tabs reached — close a tab first",
                &[("{max}", &max)],
            );
            self.set_toast(msg, cx);
            return false;
        }
        let id = self.next_tab_id;
        if let Some(rt) = Self::open_file_tab(id, path, &self.catalog) {
            self.recent_docs.record(canonical);
            self.tabs.push(rt);
            self.next_tab_id += 1;
            self.active_tab = self.tabs.len() - 1;
            true
        } else {
            false
        }
    }

    fn open_recent_index(&mut self, recent_idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.recent_docs.entries().get(recent_idx).cloned() else {
            return;
        };
        if self.open_or_focus_path(path.clone(), cx) {
            self.save_recent_docs();
            self.cancel_rotation_anim(window);
            self.reset_canvas_scroll();
            self.sync_sidebar_for_active_tab();
            self.ensure_active_rendered();
        } else {
            self.recent_docs.remove(&path);
            self.save_recent_docs();
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            let msg = self.tr_fmt(
                "Could not open {name} — removed from recent documents",
                &[("{name}", &name)],
            );
            self.set_toast(msg, cx);
        }
    }

    fn open_file_tab(id: u64, path: PathBuf, catalog: &Catalog) -> Option<TabRuntime> {
        let bytes = read_regular_bounded(&path, MAX_FILE_BYTES).ok()?;
        let title = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| catalog.tr("Document").to_string());

        if bytes.starts_with(b"%PDF-") {
            let arc = Arc::new(bytes);
            let info = inspect_pdf(Arc::clone(&arc), MAX_PDF_PAGES)?;
            let total = info.page_count;
            if total == 0 {
                return None;
            }
            let pages: Vec<PageSlot> = (0..total)
                .map(|i| {
                    let extracted = info.page_texts.get(i).map(String::as_str).unwrap_or("");
                    let searchable_text = if extracted.is_empty() {
                        format!("{title} page {}", i + 1)
                    } else {
                        format!("{extracted} {title} page {}", i + 1)
                    };
                    let page_num = (i + 1).to_string();
                    PageSlot {
                        source_index: i,
                        rotation_deg: 0,
                        label: catalog.tr_fmt("Page {page}", &[("{page}", &page_num)]),
                        searchable_text,
                    }
                })
                .collect();
            let mut tab = DocumentTab::new(id, title, Some(path), true, pages);
            tab.outline = info.outline;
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
                label: catalog.tr("Image").to_string(),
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
        self.reset_canvas_scroll();
        if self.tabs.is_empty() {
            self.active_tab = 0;
            self.markup_open = false;
            self.adjust_open = false;
            self.search_open = false;
            self.search_query.clear();
            self.search_caret.disarm();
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

        // Lazily render thumbnails in a generous window around the active page
        // (supporting documents well past 12 pages while keeping startup snappy).
        let win_start = cur_idx.saturating_sub(THUMB_WINDOW_BEFORE);
        let win_end = (cur_idx + THUMB_WINDOW_AFTER + 1).min(source_indices.len());
        let mut thumb_targets: Vec<usize> = source_indices[win_start..win_end].to_vec();
        for &first_src in source_indices.iter().take(4) {
            if !thumb_targets.contains(&first_src) {
                thumb_targets.push(first_src);
            }
        }
        for src_idx in thumb_targets {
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
                        if rt.thumb_images.len() >= MAX_THUMB_CACHE {
                            let active_src = rt
                                .tab
                                .pages
                                .get(cur_idx)
                                .map(|p| p.source_index)
                                .unwrap_or(0);
                            if let Some(&farthest) = rt
                                .thumb_images
                                .keys()
                                .max_by_key(|k| k.abs_diff(active_src))
                                && let Some(evicted) = rt.thumb_images.remove(&farthest)
                            {
                                self.pending_drop_images.push(evicted);
                            }
                        }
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

    fn set_toast(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.toast_seq = self.toast_seq.wrapping_add(1);
        let seq = self.toast_seq;
        self.toast = Some((msg.into(), Instant::now()));
        self.toast_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TOAST_DURATION).await;
            let _ = this.update(cx, |view, cx| {
                if view.toast_seq == seq {
                    view.toast = None;
                    view.toast_timer = None;
                    cx.notify();
                }
            });
        }));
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
        let dialog_title = self.tr_fmt("Export as {format}", &[("{format}", format.label())]);
        let raster = if let Some(existing) = rt.raster_pages.get(&src_idx) {
            Some(existing.clone())
        } else if let Some(ref pdf) = rt.pdf_bytes {
            render_pdf_page(Arc::clone(pdf), src_idx, 1600)
        } else {
            None
        };
        let Some(rp) = raster else {
            let msg = self.tr("Could not prepare this page for export");
            self.set_toast(msg, cx);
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
                        Ok(()) => {
                            let path_str = out.display().to_string();
                            let msg = view.tr_fmt("Exported to {path}", &[("{path}", &path_str)]);
                            view.set_toast(msg, cx);
                        }
                        Err(e) => {
                            let msg = view.tr_fmt("Export failed: {error}", &[("{error}", &e)]);
                            view.set_toast(msg, cx);
                        }
                    },
                    Ok(None) => {}
                    Err(e) => {
                        let msg = view.tr(&e);
                        view.set_toast(msg, cx);
                    }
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
                        let msg = view.tr("Page setup updated");
                        view.set_toast(msg, cx);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        let msg = view.tr(&e);
                        view.set_toast(msg, cx);
                    }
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
            let msg = self.tr("No pages to print");
            self.set_toast(msg, cx);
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
        let catalog_bg = self.catalog.clone();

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
                        Some(ref bytes) => Some(parse_pdf(Arc::clone(bytes)).ok_or_else(|| {
                            catalog_bg
                                .tr("Could not read this PDF for printing")
                                .to_string()
                        })?),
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
                            let page_str = page_num.to_string();
                            return Err(catalog_bg.tr_fmt(
                                "Could not prepare page {page} for printing",
                                &[("{page}", &page_str)],
                            ));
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
                        return Err(catalog_bg.tr("No pages in selected range").to_string());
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
                        let msg = if count == 1 {
                            view.tr("Sent 1 page to printer")
                        } else {
                            let c = count.to_string();
                            view.tr_fmt("Sent {count} pages to printer", &[("{count}", &c)])
                        };
                        view.set_toast(msg, cx);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        let msg = view.tr(&e);
                        view.set_toast(msg, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn place_markup_at(
        &mut self,
        slot_idx: usize,
        norm_x: f32,
        norm_y: f32,
        cx: &mut Context<Self>,
    ) {
        let tool = self.active_tool;
        let tool_label = self.tr(tool.label());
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
                text: tool_label.clone(),
            });
        }
        self.invalidate_active_renders();
        let msg = self.tr_fmt("Added {tool} markup", &[("{tool}", &tool_label)]);
        self.set_toast(msg, cx);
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
            PreviewCmd::OpenRecent(idx) => self.open_recent_index(idx, window, cx),
            PreviewCmd::ClearRecent => {
                self.recent_docs.clear();
                self.save_recent_docs();
                let msg = self.tr("Cleared recent documents");
                self.set_toast(msg, cx);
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
                    let msg = self.tr("Undid last action");
                    self.set_toast(msg, cx);
                }
            }
            PreviewCmd::Redo => {
                if let Some(rt) = self.tabs.get_mut(self.active_tab)
                    && rt.tab.redo()
                {
                    self.cancel_rotation_anim(window);
                    self.invalidate_active_renders();
                    let msg = self.tr("Redid last action");
                    self.set_toast(msg, cx);
                }
            }
            PreviewCmd::ToggleFind => {
                if !self.tabs.is_empty() {
                    self.search_open = !self.search_open;
                    self.search_cursor = 0;
                    if self.search_open {
                        self.search_caret.reset();
                    } else {
                        self.search_query.clear();
                        self.search_caret.disarm();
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
                        let msg = self.tr("Deleted page");
                        self.set_toast(msg, cx);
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
                    self.reset_canvas_scroll();
                    self.ensure_active_rendered();
                }
            }
            PreviewCmd::PrevPage => {
                if let Some(rt) = self.tabs.get_mut(self.active_tab)
                    && rt.tab.current_page > 0
                {
                    rt.tab.current_page -= 1;
                    self.cancel_rotation_anim(window);
                    self.reset_canvas_scroll();
                    self.ensure_active_rendered();
                }
            }
            PreviewCmd::NextPage => {
                if let Some(rt) = self.tabs.get_mut(self.active_tab)
                    && rt.tab.current_page + 1 < rt.tab.page_count()
                {
                    rt.tab.current_page += 1;
                    self.cancel_rotation_anim(window);
                    self.reset_canvas_scroll();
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
                    rt.tab.toggle_flip_horizontal();
                    self.cancel_rotation_anim(window);
                    self.invalidate_active_renders();
                }
            }
            PreviewCmd::FlipVertical => {
                if let Some(rt) = self.tabs.get_mut(self.active_tab) {
                    rt.tab.toggle_flip_vertical();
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
                self.search_caret.disarm();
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

        if self.search_open && accel && key == "v" {
            if let Some(clip) = cx.read_from_clipboard().and_then(|item| item.text()) {
                for ch in clip.chars() {
                    if ch.is_control() {
                        continue;
                    }
                    if self.search_query.len() + ch.len_utf8() > 80 {
                        break;
                    }
                    self.search_query.push(ch);
                }
                self.search_cursor = 0;
                self.search_caret.reset();
                cx.notify();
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
                self.search_caret.reset();
                cx.notify();
            } else if key == "enter" {
                self.jump_search_match(if mods.shift { -1 } else { 1 });
                self.search_caret.reset();
                cx.notify();
            } else if let Some(ch) = event.keystroke.key_char.as_deref()
                && !ch.chars().all(|c| c.is_control())
                && self.search_query.len() < 80
            {
                self.search_query.push_str(ch);
                self.search_cursor = 0;
                self.search_caret.reset();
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
                bg: self.theme.panel_bg,
                canvas: tint_color(self.theme.doc_bg, B_DARKEN_1_TINT),
                toolbar: self.theme.panel_bg,
                sidebar: tint_color(self.theme.panel_bg, B_DARKEN_1_TINT),
                surface: self.theme.control_bg,
                button_bg: self.theme.control_bg,
                border: self.theme.control_border,
                text: self.theme.panel_text,
                muted: tint_color(self.theme.panel_text, 1.25),
                accent: self.theme.control_highlight,
                accent_text: self.theme.menu_selected_item_text,
            }
        } else {
            PreviewPalette {
                bg: self.theme.panel_bg,
                canvas: tint_color(self.theme.panel_bg, B_DARKEN_1_TINT),
                toolbar: tint_color(self.theme.panel_bg, 0.72),
                sidebar: tint_color(self.theme.panel_bg, 0.90),
                surface: self.theme.doc_bg,
                button_bg: self.theme.control_bg,
                border: self.theme.control_border,
                text: self.theme.panel_text,
                muted: tint_color(self.theme.panel_text, 0.70),
                accent: self.theme.control_highlight,
                accent_text: self.theme.menu_selected_item_text,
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
    button_bg: u32,
    border: u32,
    text: u32,
    muted: u32,
    accent: u32,
    accent_text: u32,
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
    let raw_w = ew * base_scale * zoom;
    let raw_h = eh * base_scale * zoom;
    let down_cap = (MAX_DISPLAY_DIM / raw_w.max(raw_h).max(1.0)).min(1.0);
    let w = (raw_w * down_cap).max(140.0);
    let h = (raw_h * down_cap).max(120.0);
    (w.round(), h.round())
}

fn sidebar_page_range(total_pages: usize, current_page: usize, max_items: usize) -> Range<usize> {
    if total_pages <= max_items || max_items == 0 {
        return 0..total_pages;
    }
    let half = max_items / 2;
    let max_start = total_pages - max_items;
    let start = current_page.saturating_sub(half).min(max_start);
    start..(start + max_items)
}

fn render_annotation_overlay(
    a: Annotation,
    vx: f32,
    vy: f32,
    vw: f32,
    vh: f32,
    page_w: f32,
    page_h: f32,
) -> AnyElement {
    let base = div()
        .id(SharedString::from(format!("annot-{}", a.id)))
        .absolute()
        .left(px(vx * page_w))
        .top(px(vy * page_h))
        .w(px((vw * page_w).max(6.0)))
        .h(px((vh * page_h).max(6.0)));

    match a.kind {
        AnnotationKind::Redact => base.bg(rgba(0x000000FF)).into_any_element(),
        AnnotationKind::Highlight => base
            .rounded(px(2.0))
            .bg(rgba((a.color_rgb << 8) | 0x66))
            .into_any_element(),
        AnnotationKind::Underline => base
            .flex()
            .flex_col()
            .justify_end()
            .child(div().w_full().h(px(2.5)).bg(rgb(a.color_rgb)))
            .into_any_element(),
        AnnotationKind::Strikethrough => base
            .flex()
            .items_center()
            .child(div().w_full().h(px(2.0)).bg(rgb(a.color_rgb)))
            .into_any_element(),
        AnnotationKind::Rectangle => base
            .rounded(px(2.0))
            .bg(rgba((a.color_rgb << 8) | 0x18))
            .border_2()
            .border_color(rgb(a.color_rgb))
            .into_any_element(),
        AnnotationKind::Arrow => base
            .flex()
            .items_center()
            .child(div().flex_1().h(px(2.5)).bg(rgb(a.color_rgb)))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(a.color_rgb))
                    .child("▶"),
            )
            .into_any_element(),
        AnnotationKind::StickyNote | AnnotationKind::Callout => base
            .rounded(px(4.0))
            .bg(rgb(0xFEF08A))
            .border_1()
            .border_color(rgb(0xCA8A04))
            .px(px(5.0))
            .py(px(3.0))
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(div().w_full().h(px(3.0)).rounded(px(1.0)).bg(rgb(0xEAB308)))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x422006))
                    .child(a.text),
            )
            .into_any_element(),
        AnnotationKind::FreehandPen => base
            .rounded(px(6.0))
            .bg(rgba((a.color_rgb << 8) | 0x22))
            .border_1()
            .border_color(rgba((a.color_rgb << 8) | 0x99))
            .px(px(4.0))
            .flex()
            .items_center()
            .child(div().w_full().h(px(3.0)).rounded_full().bg(rgb(a.color_rgb)))
            .into_any_element(),
        AnnotationKind::Signature => base
            .bg(rgba((a.color_rgb << 8) | 0x14))
            .border_b_1()
            .border_color(rgb(a.color_rgb))
            .px(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .italic()
            .text_color(rgb(a.color_rgb))
            .child(a.text)
            .into_any_element(),
    }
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
            Some(rt) => self.tr_fmt("{title} — Preview", &[("{title}", &rt.tab.title)]),
            None => self.tr("Preview"),
        };
        if desired_title != self.last_window_title {
            self.last_window_title = desired_title.clone();
            window.set_window_title(&desired_title);
        }
        if let Some((_, ts)) = &self.toast
            && ts.elapsed() > TOAST_DURATION
        {
            self.toast = None;
            self.toast_timer = None;
        }
        let pal = self.palette();
        let m = PreviewLayoutMetrics::for_theme(&self.theme);
        let has_doc = !self.tabs.is_empty();
        let show_tabs = self.tabs.len() >= 2;
        self.search_caret.ensure(has_doc && self.search_open, cx);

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

        let is_pdf_doc = self
            .tabs
            .get(self.active_tab)
            .is_some_and(|rt| rt.tab.is_pdf);

        let doc_summary = self.tabs.get(self.active_tab).map(|rt| {
            if rt.tab.is_pdf {
                let count = rt.tab.page_count();
                if count == 1 {
                    self.tr("PDF • 1 page")
                } else {
                    let c = count.to_string();
                    self.tr_fmt("PDF • {count} pages", &[("{count}", &c)])
                }
            } else {
                self.tr("Image")
            }
        });

        // Document Tab Bar (shown only when 2+ documents are open)
        let tab_bar = show_tabs.then(|| {
            div()
                .w_full()
                .h(px(m.tab_bar_h))
                .px(px(m.gap_md))
                .bg(rgb(pal.sidebar))
                .border_b_1()
                .border_color(rgb(pal.border))
                .flex()
                .items_center()
                .gap(px(m.gap_sm))
                .children(tab_headers.into_iter().map(|(i, title, active)| {
                    div()
                        .id(SharedString::from(format!("tab-{i}")))
                        .pl(px((10.0 * m.ui_scale).round()))
                        .pr(px((6.0 * m.ui_scale).round()))
                        .py(px((4.0 * m.ui_scale).round()))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px((6.0 * m.ui_scale).round()))
                        .text_xs()
                        .text_color(rgb(if active { pal.accent_text } else { pal.text }))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.cancel_rotation_anim(window);
                            this.reset_canvas_scroll();
                            this.active_tab = i;
                            this.sync_sidebar_for_active_tab();
                            this.ensure_active_rendered();
                            cx.notify();
                        }))
                        .child(title)
                        .child(
                            div()
                                .id(SharedString::from(format!("tab-close-{i}")))
                                .px(px(m.gap_sm))
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .text_xs()
                                .text_color(rgb(if active { pal.accent_text } else { pal.muted }))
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

        // Compact everyday Document Toolbar (Krug ergonomics: common actions 1 click away)
        let doc_toolbar = has_doc.then(|| {
            let show_pager = is_pdf_doc || total_pages > 1;
            let sep_h = (16.0 * m.ui_scale).round();
            let left_group = {
                let mut g = div()
                    .flex()
                    .items_center()
                    .gap(px((6.0 * m.ui_scale).round()))
                    .child(self.toolbar_cmd_btn(
                        "tb-sidebar",
                        &self.tr("Sidebar"),
                        self.sidebar_open,
                        true,
                        PreviewCmd::ToggleSidebar,
                        pal,
                        m,
                        cx,
                    ));
                if show_pager {
                    g = g
                        .child(div().w(px(1.0)).h(px(sep_h)).bg(rgb(pal.border)))
                        .child(self.toolbar_cmd_btn(
                            "tb-prev-page",
                            "<",
                            false,
                            caps.can_prev_page,
                            PreviewCmd::PrevPage,
                            pal,
                            m,
                            cx,
                        ))
                        .child(
                            div()
                                .px(px(m.gap_sm))
                                .text_xs()
                                .text_color(rgb(pal.muted))
                                .child(format!("{} / {}", cur_page + 1, total_pages.max(1))),
                        )
                        .child(self.toolbar_cmd_btn(
                            "tb-next-page",
                            ">",
                            false,
                            caps.can_next_page,
                            PreviewCmd::NextPage,
                            pal,
                            m,
                            cx,
                        ));
                }
                g
            };

            let center_group = div()
                .flex()
                .items_center()
                .gap(px(m.gap_sm))
                .child(self.toolbar_cmd_btn(
                    "tb-zoom-out",
                    "−",
                    false,
                    true,
                    PreviewCmd::ZoomOut,
                    pal,
                    m,
                    cx,
                ))
                .child(
                    div()
                        .w(px(m.zoom_value_w))
                        .flex()
                        .justify_center()
                        .text_xs()
                        .text_color(rgb(pal.text))
                        .child(format!("{zoom_pct}%")),
                )
                .child(self.toolbar_cmd_btn(
                    "tb-zoom-in",
                    "+",
                    false,
                    true,
                    PreviewCmd::ZoomIn,
                    pal,
                    m,
                    cx,
                ))
                .child(self.toolbar_cmd_btn(
                    "tb-zoom-fit",
                    &self.tr("Fit"),
                    false,
                    true,
                    PreviewCmd::ZoomActual,
                    pal,
                    m,
                    cx,
                ));

            let right_group = div()
                .flex()
                .items_center()
                .gap(px((6.0 * m.ui_scale).round()))
                .child(self.toolbar_cmd_btn(
                    "tb-rotate",
                    &self.tr("Rotate"),
                    false,
                    true,
                    PreviewCmd::RotateRight,
                    pal,
                    m,
                    cx,
                ))
                .child(self.toolbar_cmd_btn(
                    "tb-markup",
                    &self.tr("Markup"),
                    self.markup_open,
                    true,
                    PreviewCmd::ToggleMarkup,
                    pal,
                    m,
                    cx,
                ));

            div()
                .id("preview-doc-toolbar")
                .w_full()
                .h(px(m.toolbar_h))
                .px(px((12.0 * m.ui_scale).round()))
                .bg(rgb(pal.toolbar))
                .border_b_1()
                .border_color(rgb(pal.border))
                .flex()
                .items_center()
                .justify_between()
                .child(left_group)
                .child(center_group)
                .child(right_group)
        });

        // On-demand Collapsible Markup Strip (toggled from Tools → Markup Toolbar or toolbar)
        let markup_bar = (has_doc && self.markup_open).then(|| {
            let swatches = [0xFFE066u32, 0xFF6B6B, 0x4ECDC4, 0x3B82F6, 0x111827];
            div()
                .w_full()
                .h(px(m.markup_bar_h))
                .px(px((12.0 * m.ui_scale).round()))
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
                        .gap(px(m.gap_sm))
                        .children(AnnotationKind::TOOLBAR.into_iter().map(|tool| {
                            let active = self.active_tool == tool;
                            let tool_text = self.tr(tool.label());
                            div()
                                .id(SharedString::from(format!("tool-{}", tool.label())))
                                .px(px(m.pad_x))
                                .py(px((4.0 * m.ui_scale).round()))
                                .rounded(px(5.0))
                                .cursor_pointer()
                                .text_xs()
                                .text_color(rgb(if active { pal.accent_text } else { pal.text }))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.active_tool = tool;
                                    cx.notify();
                                }))
                                .child(tool_text)
                                .animated(
                                    SharedString::from(format!("tool-anim-{}", tool.label())),
                                    Motion::snappy(),
                                )
                                .bg(if active { pal.accent } else { pal.button_bg })
                        })),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(m.gap_md))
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
                                .w(px(m.swatch_sz))
                                .h(px(m.swatch_sz))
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
                        .child({
                            let can_undo = caps.can_undo;
                            let mut btn = div()
                                .id("btn-markup-undo")
                                .px(px(m.pad_x))
                                .py(px(m.pad_y))
                                .rounded(px(5.0))
                                .border_1()
                                .border_color(rgb(pal.border))
                                .bg(rgb(pal.button_bg))
                                .text_xs()
                                .text_color(rgb(if can_undo { pal.text } else { pal.muted }))
                                .child(self.tr("Undo"));
                            if can_undo {
                                btn = btn.cursor_pointer().on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.execute_cmd(PreviewCmd::Undo, window, cx);
                                    },
                                ));
                            } else {
                                btn = btn.opacity(0.45);
                            }
                            btn
                        })
                        .child(self.strip_btn(
                            "btn-markup-close",
                            "×",
                            false,
                            pal,
                            m,
                            cx,
                            |this| {
                                this.markup_open = false;
                            },
                        )),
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
                .h(px(m.adjust_bar_h))
                .px(px((12.0 * m.ui_scale).round()))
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
                        .gap(px((14.0 * m.ui_scale).round()))
                        .child(self.adjust_control(
                            "exp",
                            &self.tr("Exposure"),
                            exposure,
                            pal,
                            m,
                            cx,
                            |a, d| a.exposure = (a.exposure + d).clamp(-1.0, 1.0),
                        ))
                        .child(self.adjust_control(
                            "con",
                            &self.tr("Contrast"),
                            contrast,
                            pal,
                            m,
                            cx,
                            |a, d| a.contrast = (a.contrast + d).clamp(-1.0, 1.0),
                        ))
                        .child(self.adjust_control(
                            "sat",
                            &self.tr("Saturation"),
                            saturation,
                            pal,
                            m,
                            cx,
                            |a, d| a.saturation = (a.saturation + d).clamp(-1.0, 1.0),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px((6.0 * m.ui_scale).round()))
                        .child(self.strip_btn(
                            "btn-adj-reset",
                            &self.tr("Reset"),
                            false,
                            pal,
                            m,
                            cx,
                            |this| {
                                if let Some(rt) = this.tabs.get_mut(this.active_tab)
                                    && rt.tab.reset_color_adjustments()
                                {
                                    this.invalidate_active_renders();
                                }
                            },
                        ))
                        .child(self.strip_btn(
                            "btn-adj-close",
                            "×",
                            false,
                            pal,
                            m,
                            cx,
                            |this| {
                                this.adjust_open = false;
                            },
                        )),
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
                self.tr("0 matches")
            } else {
                format!(
                    "{} / {}",
                    self.search_cursor.min(search_matches.len() - 1) + 1,
                    search_matches.len()
                )
            };
            let caret_visible = self.search_caret.is_visible();
            let caret_color = if caret_visible {
                rgba((pal.text << 8) | 0xFF)
            } else {
                rgba(0x00000000)
            };
            let caret_el = div()
                .w(px(1.5))
                .h(px(m.caret_h))
                .flex_shrink_0()
                .bg(caret_color);
            let mut input_box = div()
                .w(px(m.search_input_w))
                .px(px(m.pad_x))
                .py(px((4.0 * m.ui_scale).round()))
                .rounded(px(5.0))
                .bg(rgb(pal.surface))
                .border_1()
                .border_color(rgb(pal.accent))
                .overflow_hidden()
                .flex()
                .items_center()
                .text_color(rgb(if self.search_query.is_empty() {
                    pal.muted
                } else {
                    pal.text
                }));
            if self.search_query.is_empty() {
                input_box = input_box
                    .child(caret_el)
                    .child(div().ml(px(1.0)).child(self.tr("Type to search pages…")));
            } else {
                input_box = input_box
                    .child(self.search_query.clone())
                    .child(div().ml(px(1.0)).child(caret_el));
            }
            div()
                .w_full()
                .h(px(m.search_bar_h))
                .px(px((12.0 * m.ui_scale).round()))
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
                        .gap(px(m.gap_md))
                        .child(self.tr("Find:"))
                        .child(input_box)
                        .child(div().text_color(rgb(pal.muted)).child(match_summary))
                        .child(self.strip_btn(
                            "btn-find-prev",
                            &self.tr("Prev"),
                            false,
                            pal,
                            m,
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
                            m,
                            cx,
                            |this| {
                                this.jump_search_match(1);
                            },
                        )),
                )
                .child(self.strip_btn(
                    "btn-find-close",
                    "×",
                    false,
                    pal,
                    m,
                    cx,
                    |this| {
                        this.search_open = false;
                        this.search_query.clear();
                        this.search_caret.disarm();
                    },
                ))
                .animated("search-bar", Motion::ease_out(ms(150)))
                .transition(true, Transition::opacity_from(0.5))
        });

        // Collapsible Sidebar (auto-shown only for multi-page PDFs; toggleable from View → Sidebar or toolbar)
        let sidebar = (has_doc && self.sidebar_open).then(|| {
            let mut sb = div()
                .w(px(m.sidebar_w))
                .h_full()
                .min_h(px(0.0))
                .bg(rgb(pal.sidebar))
                .border_r_1()
                .border_color(rgb(pal.border))
                .p(px((10.0 * m.ui_scale).round()))
                .flex()
                .flex_col()
                .gap(px((10.0 * m.ui_scale).round()))
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .gap(px(m.gap_sm))
                        .child(self.strip_btn(
                            "sb-thumbs",
                            &self.tr("Thumbnails"),
                            self.sidebar_mode == SidebarMode::Thumbnails,
                            pal,
                            m,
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
                            m,
                            cx,
                            |this| {
                                this.sidebar_mode = SidebarMode::Outline;
                            },
                        )),
                );

            let mut scroll_list = div()
                .id("sidebar-scroll-list")
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .overflow_y_scroll()
                .track_scroll(&self.sidebar_scroll)
                .flex()
                .flex_col()
                .gap(px(m.gap_md));

            if let Some(rt) = self.tabs.get(self.active_tab) {
                match self.sidebar_mode {
                    SidebarMode::Thumbnails => {
                        let range = sidebar_page_range(
                            rt.tab.pages.len(),
                            cur_page,
                            MAX_SIDEBAR_THUMBNAILS,
                        );
                        let is_pdf = rt.tab.is_pdf;
                        let items: Vec<(usize, String, Option<Arc<RenderImage>>)> = range
                            .filter_map(|i| {
                                let p = rt.tab.pages.get(i)?;
                                let label = if is_pdf {
                                    let page_num = (i + 1).to_string();
                                    self.tr_fmt("Page {page}", &[("{page}", &page_num)])
                                } else {
                                    self.tr("Image")
                                };
                                Some((i, label, rt.thumb_images.get(&p.source_index).cloned()))
                            })
                            .collect();
                        scroll_list = scroll_list.children(items.into_iter().map(
                            |(i, label, thumb)| {
                                let active = i == cur_page;
                                let preview_box = if let Some(t) = thumb {
                                    img(t)
                                        .w(px(m.thumb_w))
                                        .h(px(m.thumb_h))
                                        .object_fit(ObjectFit::Contain)
                                        .rounded(px(3.0))
                                        .into_any_element()
                                } else {
                                    div()
                                        .w(px(m.thumb_w))
                                        .h(px(m.thumb_h))
                                        .rounded(px(3.0))
                                        .bg(rgb(pal.toolbar))
                                        .border_1()
                                        .border_color(rgb(pal.border))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_xs()
                                        .text_color(rgb(pal.muted))
                                        .child(format!("{}", i + 1))
                                        .into_any_element()
                                };
                                div()
                                    .id(SharedString::from(format!("thumb-{i}")))
                                    .flex_shrink_0()
                                    .p(px((6.0 * m.ui_scale).round()))
                                    .rounded(px(6.0))
                                    .cursor_pointer()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap(px(m.gap_sm))
                                    .border_2()
                                    .border_color(rgb(if active { pal.accent } else { pal.border }))
                                    .bg(rgb(pal.surface))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.cancel_rotation_anim(window);
                                        this.reset_canvas_scroll();
                                        if let Some(rt) = this.tabs.get_mut(this.active_tab) {
                                            rt.tab.current_page = i;
                                        }
                                        this.ensure_active_rendered();
                                        cx.notify();
                                    }))
                                    .child(preview_box)
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(if active {
                                                pal.accent
                                            } else {
                                                pal.muted
                                            }))
                                            .child(label),
                                    )
                            },
                        ));
                    }
                    SidebarMode::Outline => {
                        let outline = rt.tab.outline.clone();
                        if outline.is_empty() {
                            scroll_list = scroll_list.child(
                                div()
                                    .id("outline-empty")
                                    .px(px(m.pad_x))
                                    .py(px((16.0 * m.ui_scale).round()))
                                    .text_xs()
                                    .text_color(rgb(pal.muted))
                                    .child(self.tr("No outline available")),
                            );
                        } else {
                            scroll_list = scroll_list.children(outline.into_iter().enumerate().map(
                                |(i, item)| {
                                    let active = item.page_index == cur_page;
                                    let indent =
                                        (8.0 + f32::from(item.level.min(6)) * 12.0) * m.ui_scale;
                                    div()
                                        .id(SharedString::from(format!("outline-{i}")))
                                        .flex_shrink_0()
                                        .pl(px(indent.round()))
                                        .pr(px(m.pad_x))
                                        .py(px((6.0 * m.ui_scale).round()))
                                        .rounded(px(5.0))
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px((6.0 * m.ui_scale).round()))
                                        .text_xs()
                                        .bg(rgb(if active { pal.accent } else { pal.sidebar }))
                                        .text_color(rgb(if active {
                                            pal.accent_text
                                        } else {
                                            pal.text
                                        }))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.cancel_rotation_anim(window);
                                            this.reset_canvas_scroll();
                                            if let Some(rt) = this.tabs.get_mut(this.active_tab) {
                                                rt.tab.current_page = item
                                                    .page_index
                                                    .min(rt.tab.page_count().saturating_sub(1));
                                            }
                                            this.ensure_active_rendered();
                                            cx.notify();
                                        }))
                                        .child(item.title)
                                        .child(
                                            div()
                                                .text_color(rgb(if active {
                                                    pal.accent_text
                                                } else {
                                                    pal.muted
                                                }))
                                                .child(format!("{}", item.page_index + 1)),
                                        )
                                },
                            ));
                        }
                    }
                }
            }
            sb = sb.child(scroll_list);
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
            + if show_tabs { m.tab_bar_h } else { 0.0 }
            + if has_doc { m.toolbar_h } else { 0.0 }
            + if has_doc && self.markup_open {
                m.markup_bar_h
            } else {
                0.0
            }
            + if has_doc && self.adjust_open {
                m.adjust_bar_h
            } else {
                0.0
            }
            + if has_doc && self.search_open {
                m.search_bar_h
            } else {
                0.0
            }
            + m.status_bar_h;
        let sidebar_w = if has_doc && self.sidebar_open {
            m.sidebar_w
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
        let mut pages_total_w = 0.0_f32;
        let mut pages_max_h = 0.0_f32;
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
                        if !canvas_pages.is_empty() {
                            pages_total_w += 16.0;
                        }
                        pages_total_w += rot_w;
                        pages_max_h = pages_max_h.max(rot_h);
                        canvas_pages.push(
                            div()
                                .id(SharedString::from(format!("page-rot-{slot_idx}")))
                                .flex_shrink_0()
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
                    if !canvas_pages.is_empty() {
                        pages_total_w += 16.0;
                    }
                    pages_total_w += page_w;
                    pages_max_h = pages_max_h.max(page_h);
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
                        .flex_shrink_0()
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
                            render_annotation_overlay(a, vx, vy, vw, vh, page_w, page_h)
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
                                this.place_markup_at(slot_idx, nx, ny, cx);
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
                    let page_str = (cur_page + 1).to_string();
                    let total_str = total_pages.max(1).to_string();
                    let zoom_str = zoom_pct.to_string();
                    let rot_str = cur_rot.to_string();
                    self.tr_fmt(
                        "Page {page} of {total}  •  Zoom {zoom}%  •  Rotation {rotation}°",
                        &[
                            ("{page}", &page_str),
                            ("{total}", &total_str),
                            ("{zoom}", &zoom_str),
                            ("{rotation}", &rot_str),
                        ],
                    )
                } else {
                    self.tr("No document open  •  Press Alt+O to open a PDF or image")
                }
            });

        let workspace = if has_doc {
            let mut canvas_area = div()
                .id("preview-canvas-scroll")
                .flex_1()
                .h_full()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .bg(rgb(pal.canvas))
                .overflow_scroll()
                .track_scroll(&self.canvas_scroll);
            if !self.markup_open {
                canvas_area = canvas_area
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, _, _| {
                            let max_off = this.canvas_scroll.max_offset();
                            if max_off.x > px(0.5) || max_off.y > px(0.5) {
                                let cur = this.canvas_scroll.offset();
                                this.pan_drag_start =
                                    Some((ev.position.x, ev.position.y, cur.x, cur.y));
                            }
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                        let Some((sx, sy, ox, oy)) = this.pan_drag_start else {
                            return;
                        };
                        if ev.pressed_button != Some(MouseButton::Left) {
                            this.pan_drag_start = None;
                            return;
                        }
                        let max_off = this.canvas_scroll.max_offset();
                        let nx = (ox + (ev.position.x - sx)).clamp(-max_off.x, px(0.0));
                        let ny = (oy + (ev.position.y - sy)).clamp(-max_off.y, px(0.0));
                        this.canvas_scroll.set_offset(Point::new(nx, ny));
                        cx.notify();
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseUpEvent, _, _| {
                            this.pan_drag_start = None;
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseUpEvent, _, _| {
                            this.pan_drag_start = None;
                        }),
                    );
            }
            let inner_w = (pages_total_w + 40.0).max(avail_canvas.0 + 40.0);
            let inner_h = (pages_max_h + 40.0).max(avail_canvas.1 + 40.0);
            div()
                .flex_1()
                .w_full()
                .min_h(px(0.0))
                .flex()
                .overflow_hidden()
                .children(sidebar)
                .child(
                    canvas_area.child(
                        div()
                            .w(px(inner_w))
                            .h(px(inner_h))
                            .flex_shrink_0()
                            .p(px(20.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(16.0))
                            .children(canvas_pages),
                    ),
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
                        .w(px(m.empty_card_w))
                        .p(px((28.0 * m.ui_scale).round()))
                        .rounded(px(12.0))
                        .bg(rgb(pal.surface))
                        .border_1()
                        .border_color(rgb(pal.border))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px((12.0 * m.ui_scale).round()))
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
                                .mt(px(m.gap_sm))
                                .px(px((18.0 * m.ui_scale).round()))
                                .py(px(m.gap_md))
                                .rounded(px(8.0))
                                .bg(rgb(pal.accent))
                                .text_color(rgb(pal.accent_text))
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
            .children(doc_toolbar)
            .children(markup_bar)
            .children(adjust_bar)
            .children(search_bar)
            .child(workspace)
            .child(
                div()
                    .w_full()
                    .h(px(m.status_bar_h))
                    .px(px((12.0 * m.ui_scale).round()))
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
    #[allow(clippy::too_many_arguments)]
    fn toolbar_cmd_btn(
        &self,
        id: &'static str,
        label: &str,
        active: bool,
        enabled: bool,
        cmd: PreviewCmd,
        pal: PreviewPalette,
        m: PreviewLayoutMetrics,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut btn = div()
            .id(id)
            .px(px(m.pad_x))
            .py(px(m.pad_y))
            .rounded(px(5.0))
            .border_1()
            .border_color(rgb(if active { pal.accent } else { pal.border }))
            .bg(rgb(if active { pal.accent } else { pal.button_bg }))
            .text_xs()
            .text_color(rgb(if active {
                pal.accent_text
            } else if enabled {
                pal.text
            } else {
                pal.muted
            }))
            .child(label.to_string());
        if enabled {
            btn = btn
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.execute_cmd(cmd, window, cx);
                }));
        } else {
            btn = btn.opacity(0.42);
        }
        btn.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn strip_btn(
        &self,
        id: &'static str,
        label: &str,
        active: bool,
        pal: PreviewPalette,
        m: PreviewLayoutMetrics,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .px(px(m.pad_x))
            .py(px(m.pad_y))
            .rounded(px(5.0))
            .cursor_pointer()
            .border_1()
            .border_color(rgb(if active { pal.accent } else { pal.border }))
            .text_xs()
            .text_color(rgb(if active { pal.accent_text } else { pal.text }))
            .on_click(cx.listener(move |this, _, _, cx| {
                action(this);
                cx.notify();
            }))
            .child(label.to_string())
            .animated(
                SharedString::from(format!("strip-anim-{id}")),
                Motion::snappy(),
            )
            .bg(if active { pal.accent } else { pal.button_bg })
    }

    #[allow(clippy::too_many_arguments)]
    fn adjust_control(
        &self,
        key: &'static str,
        label: &str,
        value: f32,
        pal: PreviewPalette,
        m: PreviewLayoutMetrics,
        cx: &mut Context<Self>,
        mutate: impl Fn(&mut renku_preview::document::ImageAdjustments, f32) + Copy + 'static,
    ) -> impl IntoElement {
        let id_minus: SharedString = format!("btn-adj-{key}-m").into();
        let id_plus: SharedString = format!("btn-adj-{key}-p").into();
        let step_px = (6.0 * m.ui_scale).round();
        let step_py = (2.0 * m.ui_scale).round();
        div()
            .flex()
            .items_center()
            .gap(px((5.0 * m.ui_scale).round()))
            .child(div().text_color(rgb(pal.muted)).child(format!("{label}:")))
            .child(
                div()
                    .id(id_minus)
                    .px(px(step_px))
                    .py(px(step_py))
                    .rounded(px(4.0))
                    .bg(rgb(pal.button_bg))
                    .border_1()
                    .border_color(rgb(pal.border))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(rt) = this.tabs.get_mut(this.active_tab)
                            && rt.tab.adjust_color(|a| mutate(a, -0.2))
                        {
                            this.invalidate_active_renders();
                        }
                        cx.notify();
                    }))
                    .child("-"),
            )
            .child(
                div()
                    .w(px(m.color_value_w))
                    .flex()
                    .justify_center()
                    .text_color(rgb(pal.text))
                    .child(format!("{value:+.1}")),
            )
            .child(
                div()
                    .id(id_plus)
                    .px(px(step_px))
                    .py(px(step_py))
                    .rounded(px(4.0))
                    .bg(rgb(pal.button_bg))
                    .border_1()
                    .border_color(rgb(pal.border))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(rt) = this.tabs.get_mut(this.active_tab)
                            && rt.tab.adjust_color(|a| mutate(a, 0.2))
                        {
                            this.invalidate_active_renders();
                        }
                        cx.notify();
                    }))
                    .child("+"),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AppContext;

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

    fn make_pdf_bytes(page_texts: &[&str], with_outlines: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let mut offsets = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n");
        let push_obj = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, id: usize, body: &str| {
            offsets.push(out.len());
            out.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
        };
        let n = page_texts.len();
        let first_page = 3usize;
        let first_stream = first_page + n;
        let outlines_id = first_stream + n;
        let catalog = if with_outlines && n >= 2 {
            format!("<< /Type /Catalog /Pages 2 0 R /Outlines {outlines_id} 0 R >>")
        } else {
            "<< /Type /Catalog /Pages 2 0 R >>".to_string()
        };
        push_obj(&mut out, &mut offsets, 1, &catalog);
        let kids: String = (0..n)
            .map(|i| format!("{} 0 R", first_page + i))
            .collect::<Vec<_>>()
            .join(" ");
        push_obj(
            &mut out,
            &mut offsets,
            2,
            &format!("<< /Type /Pages /Kids [{kids}] /Count {n} >>"),
        );
        for i in 0..n {
            push_obj(
                &mut out,
                &mut offsets,
                first_page + i,
                &format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 240 160] /Contents {} 0 R >>",
                    first_stream + i
                ),
            );
        }
        for (i, text) in page_texts.iter().enumerate() {
            let stream = format!("BT /F1 12 Tf 10 100 Td ({text}) Tj ET");
            push_obj(
                &mut out,
                &mut offsets,
                first_stream + i,
                &format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
            );
        }
        if with_outlines && n >= 2 {
            let item1 = outlines_id + 1;
            let item2 = outlines_id + 2;
            push_obj(
                &mut out,
                &mut offsets,
                outlines_id,
                &format!("<< /Type /Outlines /First {item1} 0 R /Last {item2} 0 R /Count 2 >>"),
            );
            push_obj(
                &mut out,
                &mut offsets,
                item1,
                &format!(
                    "<< /Title (Cover) /Parent {outlines_id} 0 R /Next {item2} 0 R /Dest [{first_page} 0 R /Fit] >>"
                ),
            );
            push_obj(
                &mut out,
                &mut offsets,
                item2,
                &format!(
                    "<< /Title (Appendix) /Parent {outlines_id} 0 R /Prev {item1} 0 R /Dest [{} 0 R /Fit] >>",
                    first_page + n - 1
                ),
            );
        }
        let xref_pos = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", offsets.len() + 1).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for off in &offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
                offsets.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn sidebar_page_range_supports_more_than_twelve_pages_and_centers_large_docs() {
        assert_eq!(sidebar_page_range(16, 0, MAX_SIDEBAR_THUMBNAILS), 0..16);
        assert_eq!(sidebar_page_range(100, 50, MAX_SIDEBAR_THUMBNAILS), 0..100);
        assert_eq!(sidebar_page_range(500, 0, MAX_SIDEBAR_THUMBNAILS), 0..100);
        assert_eq!(sidebar_page_range(500, 250, MAX_SIDEBAR_THUMBNAILS), 200..300);
        assert_eq!(sidebar_page_range(500, 499, MAX_SIDEBAR_THUMBNAILS), 400..500);
    }

    fn test_mouse_down(button: MouseButton, x: f32, y: f32) -> gpui::PlatformInput {
        gpui::PlatformInput::MouseDown(MouseDownEvent {
            button,
            position: Point::new(px(x), px(y)),
            modifiers: gpui::Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        })
    }

    fn test_mouse_move(pressed: Option<MouseButton>, x: f32, y: f32) -> gpui::PlatformInput {
        gpui::PlatformInput::MouseMove(MouseMoveEvent {
            position: Point::new(px(x), px(y)),
            pressed_button: pressed,
            modifiers: gpui::Modifiers::default(),
        })
    }

    fn test_mouse_up(button: MouseButton, x: f32, y: f32) -> gpui::PlatformInput {
        gpui::PlatformInput::MouseUp(MouseUpEvent {
            button,
            position: Point::new(px(x), px(y)),
            modifiers: gpui::Modifiers::default(),
            click_count: 1,
        })
    }

    fn test_click(x: f32, y: f32) -> [gpui::PlatformInput; 2] {
        [
            test_mouse_down(MouseButton::Left, x, y),
            test_mouse_up(MouseButton::Left, x, y),
        ]
    }

    fn test_scroll(x: f32, y: f32, delta_x: f32, delta_y: f32) -> gpui::PlatformInput {
        gpui::PlatformInput::Scroll(gpui::ScrollEvent {
            position: Point::new(px(x), px(y)),
            delta: gpui::ScrollDelta::Pixels(Point::new(px(delta_x), px(delta_y))),
            modifiers: gpui::Modifiers::default(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        })
    }

    fn test_key(key: &str, key_char: Option<&str>, mods: gpui::Modifiers) -> gpui::PlatformInput {
        gpui::PlatformInput::KeyDown(KeyDownEvent {
            keystroke: gpui::Keystroke {
                modifiers: mods,
                key: key.to_string(),
                key_char: key_char.map(str::to_string),
            },
            is_held: false,
            prefer_character_input: false,
        })
    }

    fn make_png_file(path: &std::path::Path, w: u32, h: u32) {
        let page = RasterPage {
            width: w,
            height: h,
            rgba: vec![200u8; (w * h * 4) as usize],
        };
        page.export_to_file(
            path,
            ExportFormat::Png,
            &renku_preview::document::ImageAdjustments::default(),
            0,
            &[],
            0,
        )
        .unwrap();
    }

    fn run_headless_window(
        files: Vec<PathBuf>,
        recent_storage: PathBuf,
        f: impl FnOnce(gpui::WindowHandle<PreviewView>, &mut gpui::AsyncApp) + 'static,
    ) {
        use gpui::{AppContext, Application, WindowBounds, WindowOptions, size};
        let platform = RenkuPlatform::new_headless_software(2);
        let platform_for_app = platform.clone();
        let passed = Rc::new(std::cell::Cell::new(false));
        let passed_app = passed.clone();

        Application::with_platform(platform).run(move |cx| {
            let bounds = Bounds::centered(None, size(px(1080.0), px(680.0)), cx);
            let open_task = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: None,
                    ..Default::default()
                },
                move |window, cx| {
                    let theme = HaikuTheme::light();
                    let catalog = Catalog::default();
                    cx.new(|cx| {
                        PreviewView::new_with_recent_path(
                            platform_for_app,
                            theme,
                            catalog,
                            files,
                            Some(recent_storage),
                            window,
                            cx,
                        )
                    })
                },
            );
            let passed_win = passed_app.clone();
            cx.spawn(async move |cx| {
                let handle = open_task.await.unwrap();
                f(handle, cx);
                passed_win.set(true);
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
        assert!(passed.get(), "headless GPUI test callback did not finish");
    }

    fn draw_win(cx: &mut gpui::AsyncApp, win: AnyWindowHandle) {
        let _ = cx.update_window(win, |_, window, cx| {
            let _ = window.draw(cx);
        });
    }

    fn dispatch_win(cx: &mut gpui::AsyncApp, win: AnyWindowHandle, ev: gpui::PlatformInput) {
        let _ = cx.update_window(win, |_, window, cx| {
            window.dispatch_event(ev, cx);
        });
    }

    fn click_win(cx: &mut gpui::AsyncApp, win: AnyWindowHandle, x: f32, y: f32) {
        for ev in test_click(x, y) {
            dispatch_win(cx, win, ev);
        }
    }

    #[test]
    fn corrupt_cli_file_shows_error_toast_and_suppresses_filepanel_auto_open() {
        let dir = std::env::temp_dir().join(format!(
            "renku_preview_corrupt_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let corrupt = dir.join("corrupt.pdf");
        std::fs::write(&corrupt, b"%PDF-1.4\ntruncated-corrupt").unwrap();
        let recent = dir.join("recent.txt");

        run_headless_window(vec![corrupt], recent.clone(), |handle, cx| {
            let win: AnyWindowHandle = handle.into();
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert!(view.tabs.is_empty());
                assert!(
                    !view.auto_open_dialog_scheduled,
                    "corrupt CLI path must NOT auto-open filepanel"
                );
                assert!(
                    view.toast
                        .as_ref()
                        .is_some_and(|(m, _)| m.contains("Failed to open")
                            && m.contains("corrupt.pdf")),
                    "expected error toast, got: {:?}",
                    view.toast
                );
            });
        });

        // Launching with zero CLI files DOES schedule auto-open filepanel
        run_headless_window(Vec::new(), recent, |handle, cx| {
            let _ = handle.update(cx, |view, _, _| {
                assert!(view.tabs.is_empty());
                assert!(
                    view.auto_open_dialog_scheduled,
                    "empty launch with no CLI paths should schedule filepanel auto-open"
                );
                assert!(view.toast.is_none());
            });
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn menubar_open_hover_dismiss_and_open_recent_clear_recent_persistence() {
        let dir = std::env::temp_dir().join(format!(
            "renku_preview_menu_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pdf_a = dir.join("recent_alpha.pdf");
        std::fs::write(&pdf_a, make_pdf_bytes(&["Alpha Doc"], false)).unwrap();
        let pdf_b = dir.join("open_beta.pdf");
        std::fs::write(&pdf_b, make_pdf_bytes(&["Beta Doc"], false)).unwrap();
        let recent_file = dir.join("recent_documents.txt");

        // Pre-populate recent_documents.txt with pdf_a
        let mut seed_recent = RecentDocuments::new();
        seed_recent.record(pdf_a.clone());
        seed_recent.save_to_file(&recent_file).unwrap();

        let recent_check = recent_file.clone();
        run_headless_window(vec![pdf_b], recent_file, move |handle, cx| {
            let win: AnyWindowHandle = handle.into();
            draw_win(cx, win);

            // 1. Click File menu -> open_menu == Some(0)
            dispatch_win(cx, win, test_mouse_down(MouseButton::Left, 18.0, 10.0));
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.open_menu, Some(0));
            });

            // 2. Hover across Edit, View, Tools top menus
            dispatch_win(cx, win, test_mouse_move(None, 52.0, 10.0));
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.open_menu, Some(1));
            });
            dispatch_win(cx, win, test_mouse_move(None, 92.0, 10.0));
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.open_menu, Some(2));
            });

            // 3. Escape dismisses open menu
            dispatch_win(cx, win, test_key("escape", None, gpui::Modifiers::default()));
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.open_menu, None);
            });

            // 4. Open File -> hover Open Recent -> click recent_alpha.pdf in submenu
            let bar_h = renku_menu_bar_height(&HaikuTheme::light());
            dispatch_win(cx, win, test_mouse_down(MouseButton::Left, 18.0, 10.0));
            draw_win(cx, win);
            // Open Recent is item index 1 in File dropdown (row height ~24px)
            let open_recent_y = bar_h + 36.0;
            dispatch_win(cx, win, test_mouse_move(None, 60.0, open_recent_y));
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(
                    view.open_submenu,
                    Some(1),
                    "hovering Open Recent must open its cascading submenu"
                );
            });
            // Submenu opens to the right of the File popup (~200-260px); recent_alpha.pdf is item 1 (beta is 0)
            // Find submenu popup x by probing right of dropdown width (popup_w ~180..220)
            dispatch_win(
                cx,
                win,
                test_mouse_down(MouseButton::Left, 240.0, open_recent_y + 24.0),
            );
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(
                    view.tabs.len(),
                    2,
                    "clicking recent_alpha.pdf in Open Recent submenu must open a 2nd tab"
                );
                assert_eq!(view.tabs[view.active_tab].tab.title, "recent_alpha.pdf");
            });

            // 5. Open File -> hover Open Recent -> click Clear Recent and verify disk persistence
            dispatch_win(cx, win, test_mouse_down(MouseButton::Left, 18.0, 10.0));
            draw_win(cx, win);
            dispatch_win(cx, win, test_mouse_move(None, 60.0, open_recent_y));
            draw_win(cx, win);
            // Submenu items: [0] 22px, [1] 22px, Separator 7px, [3] Clear Recent at bar_h + 88
            dispatch_win(
                cx,
                win,
                test_mouse_down(MouseButton::Left, 240.0, bar_h + 88.0),
            );
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert!(
                    view.recent_docs.is_empty(),
                    "Clear Recent must empty in-memory recent_docs"
                );
            });
            let persisted = RecentDocuments::load_from_file(&recent_check);
            assert!(
                persisted.is_empty(),
                "Clear Recent must persist empty list to disk"
            );
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multitab_switch_close_and_alt_w_to_empty_state() {
        let dir = std::env::temp_dir().join(format!(
            "renku_preview_multitab_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let doc1 = dir.join("one.pdf");
        let doc2 = dir.join("two.png");
        std::fs::write(&doc1, make_pdf_bytes(&["One"], false)).unwrap();
        make_png_file(&doc2, 80, 60);
        let recent = dir.join("recent.txt");

        run_headless_window(vec![doc1, doc2], recent, |handle, cx| {
            let win: AnyWindowHandle = handle.into();
            draw_win(cx, win);

            let bar_h = renku_menu_bar_height(&HaikuTheme::light());
            let tab_y = bar_h + 16.0;
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.tabs.len(), 2);
                assert_eq!(view.active_tab, 0);
            });

            // Click tab-1 ("two.png")
            click_win(cx, win, 115.0, tab_y);
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.active_tab, 1, "clicking tab-1 must activate second tab");
            });

            // Click tab-close-1 ("×" on right side of second tab chip)
            for probe_x in [164.0_f32, 170.0, 176.0, 182.0, 188.0] {
                let count = handle.update(cx, |v, _, _| v.tabs.len()).unwrap();
                if count == 1 {
                    break;
                }
                dispatch_win(cx, win, test_mouse_down(MouseButton::Left, probe_x, tab_y));
                draw_win(cx, win);
            }
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.tabs.len(), 1, "clicking tab-close-1 must close second tab");
                assert_eq!(view.active_tab, 0);
                assert_eq!(view.tabs[0].tab.title, "one.pdf");
            });

            // Alt+W closes remaining tab to empty state
            let alt = gpui::Modifiers {
                alt: true,
                ..Default::default()
            };
            dispatch_win(cx, win, test_key("w", None, alt));
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert!(view.tabs.is_empty(), "Alt+W must close last tab to empty state");
                assert!(!view.sidebar_open);
                assert!(!view.markup_open);
                assert!(!view.adjust_open);
                assert!(!view.search_open);
            });
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keyboard_nav_zoom_scroll_pan_sidebar_thumbnails_outline_and_find_strip() {
        let dir = std::env::temp_dir().join(format!(
            "renku_preview_nav_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pdf16 = dir.join("handbook.pdf");
        let page_texts: Vec<String> = (1..=16)
            .map(|i| match i {
                1 | 5 | 14 => format!("Page {i} SharedTerm Chapter"),
                15 => "Page 15 UniqueNeedlePage15".to_string(),
                _ => format!("Page {i} Regular Body"),
            })
            .collect();
        let refs: Vec<&str> = page_texts.iter().map(String::as_str).collect();
        std::fs::write(&pdf16, make_pdf_bytes(&refs, true)).unwrap();
        let recent = dir.join("recent.txt");

        run_headless_window(vec![pdf16], recent, |handle, cx| {
            let win: AnyWindowHandle = handle.into();
            draw_win(cx, win);

            let none_mod = gpui::Modifiers::default();
            let alt = gpui::Modifiers {
                alt: true,
                ..Default::default()
            };
            let shift = gpui::Modifiers {
                shift: true,
                ..Default::default()
            };

            // Verify real outline bookmarks extracted (Cover -> 0, Appendix -> 15) & sidebar scrollable
            let _ = handle.update(cx, |view, _, _| {
                assert!(view.sidebar_open);
                assert_eq!(view.tabs[0].tab.page_count(), 16);
                assert_eq!(view.tabs[0].tab.outline.len(), 2);
                assert_eq!(view.tabs[0].tab.outline[0].title, "Cover");
                assert_eq!(view.tabs[0].tab.outline[1].title, "Appendix");
                assert_eq!(view.tabs[0].tab.outline[1].page_index, 15);
                assert!(
                    view.sidebar_scroll.max_offset().y > px(100.0),
                    "16-page thumbnail sidebar must be vertically scrollable, got max_offset={:?}",
                    view.sidebar_scroll.max_offset()
                );
            });

            // Scroll sidebar thumbnails down and click a page beyond page 12 (thumb-14)
            let sb_bounds = handle
                .update(cx, |view, _, _| view.sidebar_scroll.bounds())
                .unwrap();
            let sb_cx = f32::from(sb_bounds.origin.x + sb_bounds.size.width * 0.5);
            let sb_cy = f32::from(sb_bounds.origin.y + sb_bounds.size.height * 0.5);
            dispatch_win(cx, win, test_scroll(sb_cx, sb_cy, 0.0, -500.0));
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert!(
                    view.sidebar_scroll.offset().y < px(0.0),
                    "scrolling sidebar must update sidebar_scroll offset, got {:?}",
                    view.sidebar_scroll.offset()
                );
            });
            // Scroll to item 14 and click it directly via its layout bounds
            let _ = handle.update(cx, |view, _, cx| {
                view.sidebar_scroll.scroll_to_top_of_item(14);
                cx.notify();
            });
            draw_win(cx, win);
            let item14_click = handle
                .update(cx, |view, _, _| {
                    let b = view
                        .sidebar_scroll
                        .bounds_for_item(14)
                        .expect("thumb-14 must be laid out beyond old 12-page cap");
                    let off = view.sidebar_scroll.offset();
                    (
                        f32::from(b.origin.x + off.x + b.size.width * 0.5),
                        f32::from(b.origin.y + off.y + b.size.height * 0.5),
                    )
                })
                .unwrap();
            click_win(cx, win, item14_click.0, item14_click.1);
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(
                    view.tabs[0].tab.current_page, 14,
                    "clicking thumb-14 must jump to page 15 (index 14)"
                );
            });

            // Left / Right keyboard navigation
            dispatch_win(cx, win, test_key("left", None, none_mod));
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.tabs[0].tab.current_page, 13);
            });
            dispatch_win(cx, win, test_key("right", None, none_mod));
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.tabs[0].tab.current_page, 14);
            });

            // Zoom in (+/-) + canvas scroll wheel & drag-pan + 0 reset
            dispatch_win(cx, win, test_key("+", None, none_mod));
            dispatch_win(cx, win, test_key("+", None, none_mod));
            dispatch_win(cx, win, test_key("+", None, none_mod));
            draw_win(cx, win);
            let canvas_bounds = handle
                .update(cx, |view, _, _| {
                    assert!(view.tabs[0].tab.zoom > 1.8);
                    let max_off = view.canvas_scroll.max_offset();
                    assert!(
                        max_off.x > px(10.0) && max_off.y > px(10.0),
                        "zoomed canvas must overflow in both X and Y, got max_offset={max_off:?}"
                    );
                    view.canvas_scroll.bounds()
                })
                .unwrap();
            let cv_cx = f32::from(canvas_bounds.origin.x + canvas_bounds.size.width * 0.5);
            let cv_cy = f32::from(canvas_bounds.origin.y + canvas_bounds.size.height * 0.5);

            // Scroll wheel pans zoomed canvas
            dispatch_win(cx, win, test_scroll(cv_cx, cv_cy, -40.0, -80.0));
            draw_win(cx, win);
            let off_after_wheel = handle
                .update(cx, |view, _, _| view.canvas_scroll.offset())
                .unwrap();
            assert!(
                off_after_wheel.y < px(0.0),
                "scroll wheel must scroll zoomed canvas vertically, got {off_after_wheel:?}"
            );

            // Drag pan moves zoomed canvas
            dispatch_win(cx, win, test_mouse_down(MouseButton::Left, cv_cx, cv_cy));
            dispatch_win(
                cx,
                win,
                test_mouse_move(Some(MouseButton::Left), cv_cx - 60.0, cv_cy - 50.0),
            );
            dispatch_win(
                cx,
                win,
                test_mouse_up(MouseButton::Left, cv_cx - 60.0, cv_cy - 50.0),
            );
            draw_win(cx, win);
            let off_after_drag = handle
                .update(cx, |view, _, _| view.canvas_scroll.offset())
                .unwrap();
            assert!(
                off_after_drag.x < off_after_wheel.x && off_after_drag.y < off_after_wheel.y,
                "drag pan must shift zoomed canvas offset: before={off_after_wheel:?} after={off_after_drag:?}"
            );

            // Zoom out (-) and Actual Size (0) resets zoom & scroll offset
            let z_before = handle.update(cx, |v, _, _| v.tabs[0].tab.zoom).unwrap();
            dispatch_win(cx, win, test_key("-", None, none_mod));
            let _ = handle.update(cx, |v, _, _| {
                assert!(v.tabs[0].tab.zoom < z_before);
            });
            dispatch_win(cx, win, test_key("0", None, none_mod));
            draw_win(cx, win);
            let _ = handle.update(cx, |v, _, _| {
                assert!((v.tabs[0].tab.zoom - 1.0).abs() < 1e-4);
                assert_eq!(v.canvas_scroll.offset(), Point::default());
            });

            // Alt+R / Alt+L rotate
            dispatch_win(cx, win, test_key("r", None, alt));
            let _ = handle.update(cx, |v, _, _| {
                assert_eq!(v.tabs[0].tab.pages[14].rotation_deg, 90);
            });
            dispatch_win(cx, win, test_key("l", None, alt));
            let _ = handle.update(cx, |v, _, _| {
                assert_eq!(v.tabs[0].tab.pages[14].rotation_deg, 0);
            });

            // Switch sidebar to Outline tab via click and click "Appendix" (outline-1) -> jumps to page 15
            let light = HaikuTheme::light();
            let bar_h = renku_menu_bar_height(&light);
            let m = PreviewLayoutMetrics::for_theme(&light);
            let sb_tabs_y = bar_h + m.toolbar_h + 20.0;
            click_win(cx, win, 118.0, sb_tabs_y);
            draw_win(cx, win);
            let _ = handle.update(cx, |v, _, _| {
                assert_eq!(v.sidebar_mode, SidebarMode::Outline);
            });
            let outline1_click = handle
                .update(cx, |v, _, _| {
                    let b = v
                        .sidebar_scroll
                        .bounds_for_item(1)
                        .expect("outline-1 (Appendix) must be laid out");
                    let off = v.sidebar_scroll.offset();
                    (
                        f32::from(b.origin.x + off.x + b.size.width * 0.5),
                        f32::from(b.origin.y + off.y + b.size.height * 0.5),
                    )
                })
                .unwrap();
            click_win(cx, win, outline1_click.0, outline1_click.1);
            draw_win(cx, win);
            let _ = handle.update(cx, |v, _, _| {
                assert_eq!(
                    v.tabs[0].tab.current_page, 15,
                    "clicking Appendix outline item must jump to page 16 (index 15)"
                );
            });

            // Alt+B sidebar toggle
            dispatch_win(cx, win, test_key("b", None, alt));
            let _ = handle.update(cx, |v, _, _| assert!(!v.sidebar_open));
            dispatch_win(cx, win, test_key("b", None, alt));
            let _ = handle.update(cx, |v, _, _| assert!(v.sidebar_open));

            // Alt+F Find strip -> type SharedTerm -> Enter / Shift+Enter -> Escape
            dispatch_win(cx, win, test_key("f", None, alt));
            draw_win(cx, win);
            let _ = handle.update(cx, |v, _, _| assert!(v.search_open));
            for ch in "SharedTerm".chars() {
                let s = ch.to_string();
                dispatch_win(cx, win, test_key(&s.to_ascii_lowercase(), Some(&s), none_mod));
            }
            let _ = handle.update(cx, |v, _, _| {
                assert_eq!(v.search_query, "SharedTerm");
                assert_eq!(v.tabs[0].tab.search_pages(&v.search_query), vec![0, 4, 13]);
            });
            // Enter steps forward through matches: 0 -> 4 -> 13
            dispatch_win(cx, win, test_key("enter", None, none_mod));
            let _ = handle.update(cx, |v, _, _| assert_eq!(v.tabs[0].tab.current_page, 4));
            dispatch_win(cx, win, test_key("enter", None, none_mod));
            let _ = handle.update(cx, |v, _, _| assert_eq!(v.tabs[0].tab.current_page, 13));
            // Shift+Enter steps backward to match 4
            dispatch_win(cx, win, test_key("enter", None, shift));
            let _ = handle.update(cx, |v, _, _| assert_eq!(v.tabs[0].tab.current_page, 4));
            // Escape closes Find strip and clears query
            dispatch_win(cx, win, test_key("escape", None, none_mod));
            let _ = handle.update(cx, |v, _, _| {
                assert!(!v.search_open);
                assert!(v.search_query.is_empty());
            });
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markup_tools_distinct_overlays_undo_button_and_keyboard_undo_redo() {
        let dir = std::env::temp_dir().join(format!(
            "renku_preview_markup_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pdf = dir.join("markup.pdf");
        std::fs::write(&pdf, make_pdf_bytes(&["Markup Page"], false)).unwrap();
        let recent = dir.join("recent.txt");

        run_headless_window(vec![pdf], recent, |handle, cx| {
            let win: AnyWindowHandle = handle.into();
            draw_win(cx, win);

            // Toggle Markup Toolbar on
            let _ = handle.update(cx, |view, window, cx| {
                view.execute_cmd(PreviewCmd::ToggleMarkup, window, cx);
                assert!(view.markup_open);
                assert!(!view.tabs[0].tab.can_undo());
            });
            draw_win(cx, win);

            // Clicking disabled btn-markup-undo when !can_undo is a safe no-op (no toast)
            let light = HaikuTheme::light();
            let bar_h = renku_menu_bar_height(&light);
            let m = PreviewLayoutMetrics::for_theme(&light);
            let markup_y = bar_h + m.toolbar_h + m.markup_bar_h * 0.5;
            let undo_btn_x = 1080.0 - 12.0 - 24.0 - 8.0 - 22.0;
            click_win(cx, win, undo_btn_x, markup_y);
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert!(view.toast.is_none());
            });

            // Select "Underline" tool (2nd button in markup toolbar) and a color swatch via real clicks
            click_win(cx, win, 96.0, markup_y);
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(
                    view.active_tool,
                    AnnotationKind::Underline,
                    "clicking Underline tool button must activate Underline tool"
                );
            });
            // Click swatch-1 (red 0xFF6B6B): swatches sit left of Undo button (5 swatches, 16px each, 8px gap)
            for probe_x in [900.0_f32, 916.0, 924.0, 932.0, 940.0, 948.0] {
                if handle.update(cx, |v, _, _| v.active_color == 0xFF6B6B).unwrap() {
                    break;
                }
                click_win(cx, win, probe_x, markup_y);
                draw_win(cx, win);
            }
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(
                    view.active_color, 0xFF6B6B,
                    "clicking red swatch must select 0xFF6B6B"
                );
            });

            let page_center = handle
                .update(cx, |view, _, _| {
                    let b = *view
                        .page_bounds
                        .borrow()
                        .get(&0)
                        .expect("page-slot-0 bounds must be recorded");
                    (
                        f32::from(b.origin.x + b.size.width * 0.5),
                        f32::from(b.origin.y + b.size.height * 0.5),
                    )
                })
                .unwrap();

            // Click page-slot-0 to place Underline annotation with selected swatch color
            dispatch_win(
                cx,
                win,
                test_mouse_down(MouseButton::Left, page_center.0, page_center.1),
            );
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.tabs[0].tab.annotations.len(), 1);
                assert_eq!(view.tabs[0].tab.annotations[0].kind, AnnotationKind::Underline);
                assert_eq!(view.tabs[0].tab.annotations[0].color_rgb, 0xFF6B6B);
                assert!(view.tabs[0].tab.can_undo());
            });

            // Place every distinct toolbar annotation kind and draw to verify all overlays render cleanly
            for &tool in &AnnotationKind::TOOLBAR {
                let _ = handle.update(cx, |view, _, cx| {
                    view.active_tool = tool;
                    cx.notify();
                });
                dispatch_win(
                    cx,
                    win,
                    test_mouse_down(MouseButton::Left, page_center.0, page_center.1),
                );
                draw_win(cx, win);
            }
            let expected_count = 1 + AnnotationKind::TOOLBAR.len();
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.tabs[0].tab.annotations.len(), expected_count);
            });

            // Click enabled btn-markup-undo -> dispatches PreviewCmd::Undo
            click_win(cx, win, undo_btn_x, markup_y);
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(
                    view.tabs[0].tab.annotations.len(),
                    expected_count - 1,
                    "btn-markup-undo must undo last annotation via PreviewCmd::Undo"
                );
                assert!(
                    view.toast
                        .as_ref()
                        .is_some_and(|(m, _)| m == "Undid last action"),
                    "btn-markup-undo must emit standard Undo toast, got {:?}",
                    view.toast
                );
            });

            // Shift+Alt+Z redoes, Alt+Z undoes
            let alt = gpui::Modifiers {
                alt: true,
                ..Default::default()
            };
            let shift_alt = gpui::Modifiers {
                alt: true,
                shift: true,
                ..Default::default()
            };
            dispatch_win(cx, win, test_key("z", None, shift_alt));
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.tabs[0].tab.annotations.len(), expected_count);
            });
            dispatch_win(cx, win, test_key("z", None, alt));
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.tabs[0].tab.annotations.len(), expected_count - 1);
            });
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn adjust_color_flip_and_multipage_reorder_delete_undo_redo() {
        let dir = std::env::temp_dir().join(format!(
            "renku_preview_edit_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pdf = dir.join("three.pdf");
        std::fs::write(&pdf, make_pdf_bytes(&["P1", "P2", "P3"], false)).unwrap();
        let recent = dir.join("recent.txt");

        run_headless_window(vec![pdf], recent, |handle, cx| {
            let win: AnyWindowHandle = handle.into();
            draw_win(cx, win);

            let alt = gpui::Modifiers {
                alt: true,
                ..Default::default()
            };
            let shift_alt = gpui::Modifiers {
                alt: true,
                shift: true,
                ..Default::default()
            };

            // 1. Open Adjust Color strip, click real +/- controls for exposure, contrast, saturation, then click Reset + Undo/Redo
            let _ = handle.update(cx, |view, window, cx| {
                view.execute_cmd(PreviewCmd::ToggleAdjust, window, cx);
                assert!(view.adjust_open);
            });
            draw_win(cx, win);

            let light = HaikuTheme::light();
            let bar_h = renku_menu_bar_height(&light);
            let m = PreviewLayoutMetrics::for_theme(&light);
            let adjust_y = bar_h + m.toolbar_h + m.adjust_bar_h * 0.5;
            // Click the `-` button of Exposure, Contrast, and Saturation, then `+` once on Exposure
            let mut probe_x = 55_i32;
            let mut hit_exp = false;
            let mut hit_con = false;
            while probe_x <= 480 {
                let before = handle.update(cx, |v, _, _| v.tabs[0].tab.adjustments).unwrap();
                click_win(cx, win, probe_x as f32, adjust_y);
                draw_win(cx, win);
                let after = handle.update(cx, |v, _, _| v.tabs[0].tab.adjustments).unwrap();
                if !hit_exp && (after.exposure - before.exposure).abs() > 0.05 {
                    hit_exp = true;
                    probe_x += 90; // skip past Exposure '+' button
                    continue;
                }
                if !hit_con && (after.contrast - before.contrast).abs() > 0.05 {
                    hit_con = true;
                    probe_x += 90; // skip past Contrast '+' button
                    continue;
                }
                if (after.saturation - before.saturation).abs() > 0.05 {
                    break;
                }
                probe_x += 8;
            }
            let adj_before_reset = handle
                .update(cx, |view, _, _| {
                    let a = view.tabs[0].tab.adjustments;
                    assert!(
                        a.exposure.abs() > 0.05
                            && a.contrast.abs() > 0.05
                            && a.saturation.abs() > 0.05,
                        "clicking Adjust Color +/- controls must update all 3 channels, got {a:?}"
                    );
                    a
                })
                .unwrap();

            // Click Reset button in Adjust Color strip (right side, just left of "×")
            click_win(cx, win, 1080.0 - 12.0 - 24.0 - 6.0 - 24.0, adjust_y);
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                let a = view.tabs[0].tab.adjustments;
                assert!(
                    a.exposure.abs() < 1e-4 && a.contrast.abs() < 1e-4 && a.saturation.abs() < 1e-4,
                    "clicking Reset must zero exposure/contrast/saturation, got {a:?}"
                );
            });
            // Alt+Z undoes Reset; Shift+Alt+Z redoes Reset
            dispatch_win(cx, win, test_key("z", None, alt));
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.tabs[0].tab.adjustments, adj_before_reset);
            });
            dispatch_win(cx, win, test_key("z", None, shift_alt));
            let _ = handle.update(cx, |view, _, _| {
                assert!(view.tabs[0].tab.adjustments.saturation.abs() < 1e-4);
            });

            // 2. Flip Horizontal / Vertical + Undo / Redo round-trip
            let _ = handle.update(cx, |view, window, cx| {
                view.execute_cmd(PreviewCmd::FlipHorizontal, window, cx);
                view.execute_cmd(PreviewCmd::FlipVertical, window, cx);
                assert!(view.tabs[0].tab.adjustments.flip_h);
                assert!(view.tabs[0].tab.adjustments.flip_v);
            });
            dispatch_win(cx, win, test_key("z", None, alt));
            let _ = handle.update(cx, |view, _, _| {
                assert!(view.tabs[0].tab.adjustments.flip_h);
                assert!(!view.tabs[0].tab.adjustments.flip_v);
            });
            dispatch_win(cx, win, test_key("z", None, alt));
            let _ = handle.update(cx, |view, _, _| {
                assert!(!view.tabs[0].tab.adjustments.flip_h);
            });
            dispatch_win(cx, win, test_key("z", None, shift_alt));
            dispatch_win(cx, win, test_key("z", None, shift_alt));
            let _ = handle.update(cx, |view, _, _| {
                assert!(view.tabs[0].tab.adjustments.flip_h);
                assert!(view.tabs[0].tab.adjustments.flip_v);
            });

            // 3. Multi-page Move Page Down / Up & Delete Page + Undo / Redo
            let _ = handle.update(cx, |view, window, cx| {
                assert_eq!(view.tabs[0].tab.current_page, 0);
                view.execute_cmd(PreviewCmd::MovePageDown, window, cx);
                assert_eq!(view.tabs[0].tab.current_page, 1);
                assert_eq!(view.tabs[0].tab.pages[1].source_index, 0);
                view.execute_cmd(PreviewCmd::MovePageUp, window, cx);
                assert_eq!(view.tabs[0].tab.current_page, 0);
                assert_eq!(view.tabs[0].tab.pages[0].source_index, 0);
            });
            dispatch_win(cx, win, test_key("z", None, alt));
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.tabs[0].tab.current_page, 1);
                assert_eq!(view.tabs[0].tab.pages[1].source_index, 0);
            });
            dispatch_win(cx, win, test_key("z", None, shift_alt));
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.tabs[0].tab.current_page, 0);
                assert_eq!(view.tabs[0].tab.pages[0].source_index, 0);
            });

            let _ = handle.update(cx, |view, window, cx| {
                view.execute_cmd(PreviewCmd::DeletePage, window, cx);
                assert_eq!(view.tabs[0].tab.page_count(), 2);
            });
            dispatch_win(cx, win, test_key("z", None, alt));
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.tabs[0].tab.page_count(), 3);
            });
            dispatch_win(cx, win, test_key("z", None, shift_alt));
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.tabs[0].tab.page_count(), 2);
            });
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hidpi_18pt_scaling_scales_all_bars_sidebar_and_readouts_and_renders_cleanly() {
        let mut theme_12 = HaikuTheme::light();
        theme_12.plain_font_size = 12.0;
        let m12 = PreviewLayoutMetrics::for_theme(&theme_12);
        assert!((m12.ui_scale - 1.0).abs() < 1e-4);

        let mut theme_18 = HaikuTheme::dark();
        theme_18.plain_font_size = 18.0;
        let m18 = PreviewLayoutMetrics::for_theme(&theme_18);
        assert!((m18.ui_scale - 1.5).abs() < 1e-4);
        assert_eq!(m18.tab_bar_h, 48.0);
        assert_eq!(m18.toolbar_h, 54.0);
        assert_eq!(m18.markup_bar_h, 57.0);
        assert_eq!(m18.adjust_bar_h, 57.0);
        assert_eq!(m18.search_bar_h, 54.0);
        assert_eq!(m18.status_bar_h, 39.0);
        assert_eq!(m18.sidebar_w, 315.0);
        assert_eq!(m18.color_value_w, 54.0);
        assert_eq!(m18.search_input_w, 360.0);
        assert!(m18.color_value_w > m12.color_value_w);
        assert!(m18.sidebar_w > m12.sidebar_w);
        assert!(m18.status_bar_h > m12.status_bar_h);

        // Headless GPUI render at 18pt with set_rem_size(16.0 * 1.5) and every bar active
        let dir = std::env::temp_dir().join(format!(
            "renku_preview_18pt_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pdf_a = dir.join("doc_a.pdf");
        let pdf_b = dir.join("doc_b.pdf");
        std::fs::write(&pdf_a, make_pdf_bytes(&["Alpha 1", "Alpha 2"], true)).unwrap();
        std::fs::write(&pdf_b, make_pdf_bytes(&["Beta 1"], false)).unwrap();
        let recent = dir.join("recent.txt");

        let platform = RenkuPlatform::new_headless_software(2);
        let platform_for_app = platform.clone();
        let passed = Rc::new(std::cell::Cell::new(false));
        let passed_app = passed.clone();
        gpui::Application::with_platform(platform).run(move |cx| {
            let bounds = Bounds::centered(None, gpui::size(px(1440.0), px(900.0)), cx);
            let open_task = cx.open_window(
                gpui::WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                    titlebar: None,
                    ..Default::default()
                },
                move |window, cx| {
                    let mut theme = HaikuTheme::dark();
                    theme.plain_font_size = 18.0;
                    theme.bold_font_size = 18.0;
                    let ui_scale = PreviewLayoutMetrics::for_theme(&theme).ui_scale;
                    window.set_rem_size(px(16.0 * ui_scale));
                    let catalog = Catalog::load_with_overlay(Some("de_DE"), None);
                    cx.new(|cx| {
                        PreviewView::new_with_recent_path(
                            platform_for_app,
                            theme,
                            catalog,
                            vec![pdf_a, pdf_b],
                            Some(recent),
                            window,
                            cx,
                        )
                    })
                },
            );
            let passed_win = passed_app.clone();
            cx.spawn(async move |cx| {
                let handle = open_task.await.unwrap();
                let win: AnyWindowHandle = handle.into();
                let _ = handle.update(cx, |view, window, cx| {
                    view.execute_cmd(PreviewCmd::ToggleMarkup, window, cx);
                    view.execute_cmd(PreviewCmd::ToggleAdjust, window, cx);
                    view.execute_cmd(PreviewCmd::ToggleFind, window, cx);
                    assert!(view.markup_open && view.adjust_open && view.search_open);
                    assert_eq!(view.catalog.lang(), "de");
                });
                draw_win(cx, win);
                let _ = handle.update(cx, |view, _, _| {
                    assert_eq!(view.last_window_title, "doc_a.pdf — Vorschau");
                    let sb_bounds = view.sidebar_scroll.bounds();
                    assert!(
                        f32::from(sb_bounds.size.width) > 250.0,
                        "18pt sidebar must scale up from 210px, got {:?}",
                        sb_bounds.size.width
                    );
                });
                passed_win.set(true);
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
        assert!(passed.get(), "18pt headless GPUI test did not complete");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_bar_caret_blink_state_arms_resets_and_disarms_and_toast_arms_timer() {
        let dir = std::env::temp_dir().join(format!(
            "renku_preview_caret_toast_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pdf = dir.join("find.pdf");
        std::fs::write(&pdf, make_pdf_bytes(&["Needle One", "Needle Two"], false)).unwrap();
        let recent = dir.join("recent.txt");

        run_headless_window(vec![pdf], recent, |handle, cx| {
            let win: AnyWindowHandle = handle.into();
            let none_mod = gpui::Modifiers::default();
            let alt = gpui::Modifiers {
                alt: true,
                ..Default::default()
            };

            // Initially Find is closed -> caret timer must NOT be armed (0 Hz idle)
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert!(!view.search_open);
                assert!(!view.search_caret.is_timer_armed());
            });

            // Open Find (Alt+F) -> caret visible & timer armed after render
            dispatch_win(cx, win, test_key("f", None, alt));
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert!(view.search_open);
                assert!(view.search_caret.is_visible());
                assert!(view.search_caret.is_timer_armed());
            });

            // Typing and Backspace keep caret solid visible (reset)
            dispatch_win(cx, win, test_key("n", Some("N"), none_mod));
            dispatch_win(cx, win, test_key("e", Some("e"), none_mod));
            dispatch_win(cx, win, test_key("backspace", None, none_mod));
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.search_query, "N");
                assert!(view.search_caret.is_visible());
                assert!(view.search_caret.is_timer_armed());
            });

            // Paste (Alt+V) appends sanitized clipboard text and resets caret
            let _ = handle.update(cx, |_, _, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string("eedle\n".to_string()));
            });
            dispatch_win(cx, win, test_key("v", None, alt));
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert_eq!(view.search_query, "Needle");
                assert!(view.search_caret.is_visible());
            });

            // Closing Find with Escape disarms caret timer immediately (0 Hz idle)
            dispatch_win(cx, win, test_key("escape", None, none_mod));
            draw_win(cx, win);
            let _ = handle.update(cx, |view, _, _| {
                assert!(!view.search_open);
                assert!(view.search_query.is_empty());
                assert!(!view.search_caret.is_timer_armed());
            });

            // Setting a toast arms a one-shot auto-dismiss timer task
            let _ = handle.update(cx, |view, _, cx| {
                view.set_toast("Saved", cx);
                assert!(view.toast.is_some());
                assert!(view.toast_timer.is_some());
            });
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn document_toolbar_buttons_drive_navigation_zoom_rotate_sidebar_and_markup() {
        let dir = std::env::temp_dir().join(format!(
            "renku_preview_toolbar_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pdf = dir.join("slides.pdf");
        std::fs::write(&pdf, make_pdf_bytes(&["Slide 1", "Slide 2", "Slide 3"], false)).unwrap();
        let recent = dir.join("recent.txt");

        run_headless_window(vec![pdf], recent, |handle, cx| {
            let win: AnyWindowHandle = handle.into();
            draw_win(cx, win);

            let light = HaikuTheme::light();
            let bar_h = renku_menu_bar_height(&light);
            let m = PreviewLayoutMetrics::for_theme(&light);
            let tb_y = bar_h + m.toolbar_h * 0.5;

            // Leftmost button: Sidebar toggle
            let initial_sb = handle.update(cx, |v, _, _| v.sidebar_open).unwrap();
            click_win(cx, win, 36.0, tb_y);
            draw_win(cx, win);
            let _ = handle.update(cx, |v, _, _| {
                assert_ne!(v.sidebar_open, initial_sb, "tb-sidebar click must toggle sidebar");
            });

            // Next page button in left group, then Prev page back to page 1
            for probe_x in (110..210).step_by(8) {
                if handle.update(cx, |v, _, _| v.tabs[0].tab.current_page == 1).unwrap() {
                    break;
                }
                click_win(cx, win, probe_x as f32, tb_y);
                draw_win(cx, win);
            }
            let _ = handle.update(cx, |v, _, _| {
                assert_eq!(v.tabs[0].tab.current_page, 1, "tb-next-page must advance to page 2");
            });

            // Center group: Zoom In (+), Fit (reset to 100%), Zoom Out (−)
            for probe_x in (520..600).step_by(8) {
                if handle.update(cx, |v, _, _| v.tabs[0].tab.zoom > 1.1).unwrap() {
                    break;
                }
                click_win(cx, win, probe_x as f32, tb_y);
                draw_win(cx, win);
            }
            let _ = handle.update(cx, |v, _, _| {
                assert!(v.tabs[0].tab.zoom > 1.1, "tb-zoom-in must increase zoom");
            });
            for probe_x in (560..640).step_by(8) {
                if handle
                    .update(cx, |v, _, _| (v.tabs[0].tab.zoom - 1.0).abs() < 1e-4)
                    .unwrap()
                {
                    break;
                }
                click_win(cx, win, probe_x as f32, tb_y);
                draw_win(cx, win);
            }
            let _ = handle.update(cx, |v, _, _| {
                assert!(
                    (v.tabs[0].tab.zoom - 1.0).abs() < 1e-4,
                    "tb-zoom-fit must reset zoom to 100%"
                );
            });
            for probe_x in (440..520).step_by(8) {
                if handle.update(cx, |v, _, _| v.tabs[0].tab.zoom < 0.9).unwrap() {
                    break;
                }
                click_win(cx, win, probe_x as f32, tb_y);
                draw_win(cx, win);
            }
            let _ = handle.update(cx, |v, _, _| {
                assert!(v.tabs[0].tab.zoom < 0.9, "tb-zoom-out must decrease zoom");
            });

            // Rightmost button: Markup toggle
            click_win(cx, win, 1080.0 - 36.0, tb_y);
            draw_win(cx, win);
            let _ = handle.update(cx, |v, _, _| {
                assert!(v.markup_open, "tb-markup click must open markup bar");
            });

            // Rotate button just left of Markup
            for probe_x in (960..1020).step_by(8) {
                if handle
                    .update(cx, |v, _, _| v.tabs[0].tab.pages[1].rotation_deg == 90)
                    .unwrap()
                {
                    break;
                }
                click_win(cx, win, probe_x as f32, tb_y);
                draw_win(cx, win);
            }
            let _ = handle.update(cx, |v, _, _| {
                assert_eq!(
                    v.tabs[0].tab.pages[1].rotation_deg, 90,
                    "tb-rotate click must rotate current page 90°"
                );
            });
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn incoming_watcher_backs_off_to_low_frequency_when_idle() {
        assert_eq!(next_incoming_poll_delay(0), Duration::from_millis(250));
        assert_eq!(next_incoming_poll_delay(5), Duration::from_millis(500));
        assert!(
            next_incoming_poll_delay(10) >= Duration::from_secs(2),
            "idle incoming watcher must back off to >= 2s (<= 0.5 Hz)"
        );
    }
}
