// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use gpui::{
    Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render,
    RenderImage, SharedString, StatefulInteractiveElement, Styled, Window, div, img, px, rgb, rgba,
};
use renku_kit::HaikuTheme;
use renku_kit::animation::{Edge, Motion, RenkuAnimateExt, Transition, ms};
use renku_preview::document::{
    DocumentTab, ExportFormat, OutlineItem, PageSlot, SidebarMode, ViewMode,
};
use renku_preview::i18n::Catalog;
use renku_preview::markup::{Annotation, AnnotationKind};
use renku_preview::open_dialog::{show_native_open_dialog, show_native_save_dialog};
use renku_preview::render::{
    MAX_FILE_BYTES, RasterPage, decode_raster_image, pdf_page_count, read_regular_bounded,
    render_pdf_page,
};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

const SIDEBAR_WIDTH: f32 = 210.0;
const MAX_MAIN_IMAGE_CACHE: usize = 8;

struct TabRuntime {
    tab: DocumentTab,
    pdf_bytes: Option<Arc<Vec<u8>>>,
    raster_pages: HashMap<usize, RasterPage>,
    thumb_images: HashMap<usize, Arc<RenderImage>>,
    main_images: HashMap<(usize, u32, u16), Arc<RenderImage>>,
    main_image_order: VecDeque<(usize, u32, u16)>,
}

pub struct PreviewView {
    focus_handle: FocusHandle,
    theme: HaikuTheme,
    catalog: Catalog,
    tabs: Vec<TabRuntime>,
    active_tab: usize,
    next_tab_id: u64,
    dialog_open: bool,
    sidebar_open: bool,
    sidebar_mode: SidebarMode,
    markup_open: bool,
    adjust_open: bool,
    search_open: bool,
    search_query: String,
    active_tool: AnnotationKind,
    active_color: u32,
    toast: Option<(String, Instant)>,
}

impl PreviewView {
    pub fn new(
        theme: HaikuTheme,
        catalog: Catalog,
        files: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let mut tabs = Vec::new();
        let mut next_tab_id = 1u64;
        for path in files {
            if let Some(rt) = Self::open_file_tab(next_tab_id, path) {
                tabs.push(rt);
                next_tab_id += 1;
            }
        }

        let mut view = Self {
            focus_handle,
            theme,
            catalog,
            tabs,
            active_tab: 0,
            next_tab_id,
            dialog_open: false,
            sidebar_open: true,
            sidebar_mode: SidebarMode::Thumbnails,
            markup_open: false,
            adjust_open: false,
            search_open: false,
            search_query: String::new(),
            active_tool: AnnotationKind::Highlight,
            active_color: 0xFFE066,
            toast: None,
        };
        if view.tabs.is_empty() {
            // Wait briefly for the main window to activate before presenting
            // the native Open File dialog so the panel appears cleanly in front.
            view.open_file_dialog_delayed(Duration::from_millis(300), cx);
        } else {
            view.ensure_active_rendered();
        }
        view
    }

    fn open_file_dialog(&mut self, cx: &mut Context<Self>) {
        self.open_file_dialog_delayed(Duration::ZERO, cx);
    }

    fn open_file_dialog_delayed(&mut self, delay: Duration, cx: &mut Context<Self>) {
        if self.dialog_open {
            return;
        }
        self.dialog_open = true;
        cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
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
                            let id = view.next_tab_id;
                            if let Some(rt) = Self::open_file_tab(id, path) {
                                view.tabs.push(rt);
                                view.next_tab_id += 1;
                                view.active_tab = view.tabs.len() - 1;
                                opened += 1;
                            } else {
                                failed += 1;
                            }
                        }
                        if opened > 0 {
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

    fn open_file_tab(id: u64, path: PathBuf) -> Option<TabRuntime> {
        let bytes = read_regular_bounded(&path, MAX_FILE_BYTES).ok()?;
        let title = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Document".into());

        if bytes.starts_with(b"%PDF-") {
            let arc = Arc::new(bytes);
            let total = pdf_page_count(Arc::clone(&arc))?;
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
                thumb_images: HashMap::new(),
                main_images: HashMap::new(),
                main_image_order: VecDeque::new(),
            })
        } else {
            let raster = decode_raster_image(&bytes).ok()?;
            let pages = vec![PageSlot {
                source_index: 0,
                rotation_deg: 0,
                label: "Image".into(),
                searchable_text: title.clone(),
            }];
            let tab = DocumentTab::new(id, title, Some(path), false, pages);
            let mut raster_pages = HashMap::new();
            raster_pages.insert(0, raster);
            Some(TabRuntime {
                tab,
                pdf_bytes: None,
                raster_pages,
                thumb_images: HashMap::new(),
                main_images: HashMap::new(),
                main_image_order: VecDeque::new(),
            })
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
                if let Some(rp) = page_raster
                    && let Some(img) =
                        rp.to_gpui_image(&rt.tab.adjustments, src_idx, &rt.tab.annotations, 0)
                {
                    rt.thumb_images.insert(src_idx, img);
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
                if let Some(rp) = raster
                    && let Some(img) =
                        rp.to_gpui_image(&rt.tab.adjustments, src_idx, &rt.tab.annotations, rot)
                {
                    while rt.main_images.len() >= MAX_MAIN_IMAGE_CACHE {
                        if let Some(oldest) = rt.main_image_order.pop_front() {
                            rt.main_images.remove(&oldest);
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

    fn invalidate_active_renders(&mut self) {
        if let Some(rt) = self.tabs.get_mut(self.active_tab) {
            rt.main_images.clear();
            rt.main_image_order.clear();
            rt.thumb_images.clear();
        }
        self.ensure_active_rendered();
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn export_current_page(&mut self, cx: &mut Context<Self>) {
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
        let default_name = format!("preview-page-{}.png", rt.tab.current_page + 1);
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
        cx.spawn(async move |this, cx| {
            let chosen = cx
                .background_executor()
                .spawn(async move { show_native_save_dialog(&default_name) })
                .await;
            let _ = this.update(cx, |view, cx| {
                match chosen {
                    Ok(Some(out)) => match rp.export_to_file(
                        &out,
                        ExportFormat::Png,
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

    fn add_sample_markup_on_current_page(&mut self) {
        let tool = self.active_tool;
        let color = self.active_color;
        if let Some(rt) = self.tabs.get_mut(self.active_tab)
            && let Some(slot) = rt.tab.pages.get(rt.tab.current_page)
        {
            let count = rt.tab.annotations.len() as f32;
            let y = (0.18 + (count * 0.09) % 0.65).clamp(0.1, 0.82);
            let src_idx = slot.source_index;
            rt.tab.add_annotation(Annotation {
                id: 0,
                page_source_index: src_idx,
                kind: tool,
                x: 0.12,
                y,
                w: 0.45,
                h: if tool == AnnotationKind::StickyNote {
                    0.10
                } else {
                    0.045
                },
                color_rgb: color,
                text: format!("{} annotation", tool.label()),
            });
            rt.main_images.clear();
            rt.thumb_images.clear();
        }
        self.ensure_active_rendered();
        self.set_toast(format!("Added {} markup", tool.label()));
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        if key == "escape" {
            self.search_open = false;
            self.search_query.clear();
            cx.notify();
            return;
        }
        if ctrl && key == "o" {
            self.open_file_dialog(cx);
            cx.notify();
            return;
        }
        if ctrl && key == "f" {
            self.search_open = !self.search_open;
            cx.notify();
            return;
        }
        if ctrl && key == "z" {
            if let Some(rt) = self.tabs.get_mut(self.active_tab)
                && rt.tab.undo()
            {
                self.invalidate_active_renders();
                self.set_toast("Undid last action");
            }
            cx.notify();
            return;
        }
        if self.search_open {
            if key == "backspace" {
                self.search_query.pop();
                cx.notify();
            } else if let Some(ch) = event.keystroke.key_char.as_deref()
                && !ch.chars().all(|c| c.is_control())
                && self.search_query.len() < 80
            {
                self.search_query.push_str(ch);
                cx.notify();
            }
            return;
        }
        if let Some(rt) = self.tabs.get_mut(self.active_tab) {
            match key {
                "right" | "pagedown" => {
                    if rt.tab.current_page + 1 < rt.tab.page_count() {
                        rt.tab.current_page += 1;
                        self.ensure_active_rendered();
                        cx.notify();
                    }
                }
                "left" | "pageup" => {
                    if rt.tab.current_page > 0 {
                        rt.tab.current_page -= 1;
                        self.ensure_active_rendered();
                        cx.notify();
                    }
                }
                "=" | "+" => {
                    rt.tab.zoom_in();
                    self.ensure_active_rendered();
                    cx.notify();
                }
                "-" => {
                    rt.tab.zoom_out();
                    self.ensure_active_rendered();
                    cx.notify();
                }
                "0" => {
                    rt.tab.set_zoom(1.0);
                    self.ensure_active_rendered();
                    cx.notify();
                }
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

impl Render for PreviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((_, ts)) = &self.toast
            && ts.elapsed() > Duration::from_secs(4)
        {
            self.toast = None;
        }
        let pal = self.palette();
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
            view_mode,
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
                rt.tab.view_mode,
                rot,
                rt.tab.adjustments.exposure,
                rt.tab.adjustments.contrast,
                rt.tab.adjustments.saturation,
                rt.tab.search_pages(&self.search_query),
            )
        } else {
            (0, 0, 100, ViewMode::SinglePage, 0, 0.0, 0.0, 0.0, Vec::new())
        };

        // Tab Bar
        let tab_bar = div()
            .w_full()
            .h(px(34.0))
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
                    .px(px(12.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(if active { 0xFFFFFF } else { pal.text }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active_tab = i;
                        this.ensure_active_rendered();
                        cx.notify();
                    }))
                    .child(title)
                    .animated(SharedString::from(format!("tab-anim-{i}")), Motion::snappy())
                    .bg(if active { pal.accent } else { pal.surface })
            }));

        let has_doc = !self.tabs.is_empty();
        let doc_summary = self.tabs.get(self.active_tab).map(|rt| {
            if rt.tab.is_pdf {
                format!("PDF • {} page(s)", rt.tab.page_count())
            } else {
                "Image".to_string()
            }
        });

        // Main Toolbar: hide document-only controls when no document is open so
        // the empty-state Open File... button is the single primary action.
        let mut toolbar = div()
            .w_full()
            .h(px(44.0))
            .px(px(12.0))
            .bg(rgb(pal.toolbar))
            .border_b_1()
            .border_color(rgb(pal.border))
            .flex()
            .items_center()
            .justify_between();

        let mut left_group = div().flex().items_center().gap(px(6.0)).child(
            div()
                .id("btn-open")
                .px(px(9.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .cursor_pointer()
                .border_1()
                .border_color(rgb(if has_doc { pal.accent } else { pal.border }))
                .text_xs()
                .text_color(rgb(if has_doc { 0xFFFFFF } else { pal.text }))
                .bg(rgb(if has_doc { pal.accent } else { pal.surface }))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open_file_dialog(cx);
                    cx.notify();
                }))
                .child(self.catalog.tr("Open…").to_string()),
        );
        if has_doc {
            left_group = left_group
                .child(self.toolbar_btn("btn-sidebar", self.catalog.tr("Sidebar"), self.sidebar_open, pal, cx, |this| {
                    this.sidebar_open = !this.sidebar_open;
                }))
                .child(self.toolbar_btn("btn-viewmode", if view_mode == ViewMode::TwoPage { "Two Pages" } else { "Single Page" }, view_mode == ViewMode::TwoPage, pal, cx, |this| {
                    if let Some(rt) = this.tabs.get_mut(this.active_tab) {
                        rt.tab.view_mode = if rt.tab.view_mode == ViewMode::SinglePage {
                            ViewMode::TwoPage
                        } else {
                            ViewMode::SinglePage
                        };
                    }
                    this.ensure_active_rendered();
                }))
                .child(self.toolbar_btn("btn-rot-l", "Rotate Left", false, pal, cx, |this| {
                    if let Some(rt) = this.tabs.get_mut(this.active_tab) {
                        rt.tab.rotate_current(-90);
                    }
                    this.ensure_active_rendered();
                }))
                .child(self.toolbar_btn("btn-rot-r", "Rotate Right", false, pal, cx, |this| {
                    if let Some(rt) = this.tabs.get_mut(this.active_tab) {
                        rt.tab.rotate_current(90);
                    }
                    this.ensure_active_rendered();
                }));
        }
        toolbar = toolbar.child(left_group);

        if has_doc {
            toolbar = toolbar
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(self.toolbar_btn("btn-zout", "−", false, pal, cx, |this| {
                            if let Some(rt) = this.tabs.get_mut(this.active_tab) {
                                rt.tab.zoom_out();
                            }
                            this.ensure_active_rendered();
                        }))
                        .child(
                            div()
                                .px(px(8.0))
                                .text_xs()
                                .text_color(rgb(pal.text))
                                .child(format!("{zoom_pct}%")),
                        )
                        .child(self.toolbar_btn("btn-zin", "+", false, pal, cx, |this| {
                            if let Some(rt) = this.tabs.get_mut(this.active_tab) {
                                rt.tab.zoom_in();
                            }
                            this.ensure_active_rendered();
                        }))
                        .child(self.toolbar_btn("btn-zfit", self.catalog.tr("Fit"), false, pal, cx, |this| {
                            if let Some(rt) = this.tabs.get_mut(this.active_tab) {
                                rt.tab.set_zoom(1.0);
                            }
                            this.ensure_active_rendered();
                        })),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(self.toolbar_btn("btn-markup", self.catalog.tr("Markup"), self.markup_open, pal, cx, |this| {
                            this.markup_open = !this.markup_open;
                        }))
                        .child(self.toolbar_btn("btn-adjust", self.catalog.tr("Adjust"), self.adjust_open, pal, cx, |this| {
                            this.adjust_open = !this.adjust_open;
                        }))
                        .child(self.toolbar_btn("btn-search", self.catalog.tr("Search"), self.search_open, pal, cx, |this| {
                            this.search_open = !this.search_open;
                        }))
                        .child(
                            div()
                                .id("btn-export")
                                .px(px(9.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .border_1()
                                .border_color(rgb(pal.border))
                                .bg(rgb(pal.surface))
                                .text_xs()
                                .text_color(rgb(pal.text))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.export_current_page(cx);
                                    cx.notify();
                                }))
                                .child(self.catalog.tr("Export PNG").to_string()),
                        ),
                );
        }

        // Animated Collapsible Markup Toolbar
        let markup_bar = self.markup_open.then(|| {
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
                        .gap(px(6.0))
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
                        .child(self.toolbar_btn("btn-apply-markup", "+ Stamp", false, pal, cx, |this| {
                            this.add_sample_markup_on_current_page();
                        }))
                        .child(self.toolbar_btn("btn-undo", "Undo", false, pal, cx, |this| {
                            if let Some(rt) = this.tabs.get_mut(this.active_tab)
                                && rt.tab.undo()
                            {
                                this.invalidate_active_renders();
                            }
                        })),
                )
                .animated("markup-bar", Motion::snappy())
                .transition(
                    true,
                    Transition::move_edge(Edge::Top, 10.0).combined(Transition::opacity_from(0.5)),
                )
        });

        // Animated Image Adjustments Strip
        let adjust_bar = self.adjust_open.then(|| {
            div()
                .w_full()
                .h(px(38.0))
                .px(px(12.0))
                .bg(rgb(pal.surface))
                .border_b_1()
                .border_color(rgb(pal.border))
                .flex()
                .items_center()
                .gap(px(14.0))
                .text_xs()
                .child(format!("Exposure: {:+.1}", exposure))
                .child(self.toolbar_btn("btn-exp-p", "+Exp", false, pal, cx, |this| {
                    if let Some(rt) = this.tabs.get_mut(this.active_tab) {
                        rt.tab.adjustments.exposure = (rt.tab.adjustments.exposure + 0.2).clamp(-1.0, 1.0);
                    }
                    this.invalidate_active_renders();
                }))
                .child(format!("Contrast: {:+.1}", contrast))
                .child(self.toolbar_btn("btn-con-p", "+Con", false, pal, cx, |this| {
                    if let Some(rt) = this.tabs.get_mut(this.active_tab) {
                        rt.tab.adjustments.contrast = (rt.tab.adjustments.contrast + 0.2).clamp(-1.0, 1.0);
                    }
                    this.invalidate_active_renders();
                }))
                .child(format!("Saturation: {:+.1}", saturation))
                .child(self.toolbar_btn("btn-adj-rst", "Reset", false, pal, cx, |this| {
                    if let Some(rt) = this.tabs.get_mut(this.active_tab) {
                        rt.tab.adjustments = Default::default();
                    }
                    this.invalidate_active_renders();
                }))
                .animated("adjust-bar", Motion::snappy())
                .transition(true, Transition::opacity_from(0.5))
        });

        // Animated Search Bar
        let search_bar = self.search_open.then(|| {
            div()
                .w_full()
                .h(px(36.0))
                .px(px(12.0))
                .bg(rgb(pal.toolbar))
                .border_b_1()
                .border_color(rgb(pal.border))
                .flex()
                .items_center()
                .gap(px(10.0))
                .text_xs()
                .child("Find:")
                .child(
                    div()
                        .w(px(240.0))
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .bg(rgb(pal.surface))
                        .border_1()
                        .border_color(rgb(pal.accent))
                        .child(if self.search_query.is_empty() {
                            "Type to search pages…".to_string()
                        } else {
                            self.search_query.clone()
                        }),
                )
                .child(
                    div()
                        .text_color(rgb(pal.muted))
                        .child(format!("{} page matches", search_matches.len())),
                )
                .animated("search-bar", Motion::ease_out(ms(150)))
                .transition(true, Transition::opacity_from(0.5))
        });

        // Collapsible Sidebar (Thumbnails / Outline)
        let sidebar = self.sidebar_open.then(|| {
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
                        .child(self.toolbar_btn("sb-thumbs", "Thumbnails", self.sidebar_mode == SidebarMode::Thumbnails, pal, cx, |this| {
                            this.sidebar_mode = SidebarMode::Thumbnails;
                        }))
                        .child(self.toolbar_btn("sb-outline", "Outline", self.sidebar_mode == SidebarMode::Outline, pal, cx, |this| {
                            this.sidebar_mode = SidebarMode::Outline;
                        })),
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
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(rt) = this.tabs.get_mut(this.active_tab) {
                                        rt.tab.current_page = i;
                                    }
                                    this.ensure_active_rendered();
                                    cx.notify();
                                }))
                                .children(thumb.map(|t| {
                                    img(t).w(px(110.0)).h(px(130.0)).rounded(px(3.0))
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
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(rt) = this.tabs.get_mut(this.active_tab) {
                                        rt.tab.current_page = item.page_index.min(rt.tab.page_count().saturating_sub(1));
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

        // Main Document Canvas
        let mut canvas_pages = Vec::new();
        if let Some(rt) = self.tabs.get(self.active_tab) {
            let target_dim = (840.0 * rt.tab.zoom).clamp(320.0, 2200.0) as u32;
            let key_bucket = target_dim / 64;
            let slots: Vec<usize> = match rt.tab.view_mode {
                ViewMode::SinglePage => vec![rt.tab.current_page],
                ViewMode::TwoPage => {
                    if rt.tab.current_page + 1 < rt.tab.pages.len() {
                        vec![rt.tab.current_page, rt.tab.current_page + 1]
                    } else {
                        vec![rt.tab.current_page]
                    }
                }
            };
            let page_w = (460.0 * rt.tab.zoom).clamp(220.0, 960.0);
            let page_h = (590.0 * rt.tab.zoom).clamp(280.0, 1240.0);
            for (view_slot_i, slot_idx) in slots.into_iter().enumerate() {
                if let Some(slot) = rt.tab.pages.get(slot_idx) {
                    let src_idx = slot.source_index;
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

                    let page_frame = div()
                        .relative()
                        .w(px(page_w))
                        .h(px(page_h))
                        .bg(rgb(0xFFFFFF))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(rgb(pal.border))
                        .overflow_hidden()
                        .children(page_img.map(|im| img(im).size_full()))
                        .children(annots.into_iter().map(|a| {
                            let bg = if a.kind == AnnotationKind::Redact {
                                rgba(0x000000FF)
                            } else {
                                rgba((a.color_rgb << 8) | 0x99)
                            };
                            div()
                                .absolute()
                                .left(px(a.x * page_w))
                                .top(px(a.y * page_h))
                                .w(px(a.w * page_w))
                                .h(px(a.h * page_h))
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
                        }))
                        .animated(
                            SharedString::from(format!("page-card-slot-{view_slot_i}")),
                            Motion::ease_out(ms(160)),
                        )
                        .transition(true, Transition::opacity_from(0.55));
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
                    "No document open  •  Press Ctrl+O to open a PDF or image".into()
                }
            });

        let workspace = if has_doc {
            div()
                .flex_1()
                .w_full()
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
                                .child("Open a PDF or Image"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(pal.muted))
                                .child("Supported formats: PDF • PNG • JPEG • WebP • GIF • BMP"),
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
                                .child(self.catalog.tr("Open File…").to_string()),
                        ),
                )
                .into_any_element()
        };

        div()
            .size_full()
            .track_focus(&self.focus_handle)
            .bg(rgb(pal.bg))
            .text_color(rgb(pal.text))
            .flex()
            .flex_col()
            .on_key_down(cx.listener(Self::on_key_down))
            .children(has_doc.then_some(tab_bar))
            .child(toolbar)
            .children(has_doc.then_some(markup_bar).flatten())
            .children(has_doc.then_some(adjust_bar).flatten())
            .children(has_doc.then_some(search_bar).flatten())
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
    }
}

impl PreviewView {
    fn toolbar_btn(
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
            .px(px(9.0))
            .py(px(4.0))
            .rounded(px(6.0))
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
            .animated(SharedString::from(format!("btn-anim-{id}")), Motion::snappy())
            .bg(if active { pal.accent } else { pal.surface })
    }
}
