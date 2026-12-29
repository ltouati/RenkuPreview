// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::markup::Annotation;
use std::path::PathBuf;

pub const MIN_ZOOM: f32 = 0.25;
pub const MAX_ZOOM: f32 = 8.0;
pub const MAX_UNDO_DEPTH: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    SinglePage,
    TwoPage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarMode {
    Thumbnails,
    Outline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Png,
    Jpeg,
    Webp,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::Png => "png",
            ExportFormat::Jpeg => "jpg",
            ExportFormat::Webp => "webp",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ExportFormat::Png => "PNG",
            ExportFormat::Jpeg => "JPEG",
            ExportFormat::Webp => "WebP",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageAdjustments {
    pub exposure: f32,   // -1.0..=1.0
    pub contrast: f32,   // -1.0..=1.0
    pub saturation: f32, // -1.0..=1.0
    pub flip_h: bool,
    pub flip_v: bool,
}

impl Default for ImageAdjustments {
    fn default() -> Self {
        Self {
            exposure: 0.0,
            contrast: 0.0,
            saturation: 0.0,
            flip_h: false,
            flip_v: false,
        }
    }
}

impl ImageAdjustments {
    pub fn is_identity(&self) -> bool {
        self.exposure.abs() < 1e-4
            && self.contrast.abs() < 1e-4
            && self.saturation.abs() < 1e-4
            && !self.flip_h
            && !self.flip_v
    }

    /// Apply exposure, contrast, and saturation adjustments to an RGBA8 pixel buffer in place.
    pub fn apply_rgba(&self, rgba: &mut [u8]) {
        if self.exposure.abs() < 1e-4
            && self.contrast.abs() < 1e-4
            && self.saturation.abs() < 1e-4
        {
            return;
        }
        let exp_mul = 2.0_f32.powf(self.exposure.clamp(-1.0, 1.0));
        let con_mul = 1.0 + self.contrast.clamp(-1.0, 1.0) * 0.8;
        let sat_mul = 1.0 + self.saturation.clamp(-1.0, 1.0);

        for px in rgba.as_chunks_mut::<4>().0 {
            let mut r = (f32::from(px[0]) / 255.0) * exp_mul;
            let mut g = (f32::from(px[1]) / 255.0) * exp_mul;
            let mut b = (f32::from(px[2]) / 255.0) * exp_mul;

            r = (r - 0.5) * con_mul + 0.5;
            g = (g - 0.5) * con_mul + 0.5;
            b = (b - 0.5) * con_mul + 0.5;

            let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            r = luma + (r - luma) * sat_mul;
            g = luma + (g - luma) * sat_mul;
            b = luma + (b - luma) * sat_mul;

            px[0] = (r.clamp(0.0, 1.0) * 255.0).round() as u8;
            px[1] = (g.clamp(0.0, 1.0) * 255.0).round() as u8;
            px[2] = (b.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageSlot {
    /// Original 0-indexed page number in the source document.
    pub source_index: usize,
    /// Quarter-turn rotation (0, 90, 180, 270).
    pub rotation_deg: u16,
    pub label: String,
    pub searchable_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineItem {
    pub title: String,
    pub page_index: usize,
    pub level: u8,
}

#[derive(Debug, Clone)]
pub enum UndoAction {
    AddAnnotation(Annotation),
    RotatePage { slot_idx: usize, prev_deg: u16, new_deg: u16 },
    DeletePage { slot_idx: usize, slot: PageSlot },
    SwapPages { a: usize, b: usize },
    SetAdjustments { prev: ImageAdjustments, next: ImageAdjustments },
}

#[derive(Debug, Clone)]
pub struct DocumentTab {
    pub id: u64,
    pub title: String,
    pub path: Option<PathBuf>,
    pub is_pdf: bool,
    pub pages: Vec<PageSlot>,
    pub outline: Vec<OutlineItem>,
    pub current_page: usize,
    pub zoom: f32,
    pub view_mode: ViewMode,
    pub annotations: Vec<Annotation>,
    pub adjustments: ImageAdjustments,
    pub undo_stack: Vec<UndoAction>,
    pub redo_stack: Vec<UndoAction>,
    next_annot_id: u64,
}

impl DocumentTab {
    pub fn new(id: u64, title: String, path: Option<PathBuf>, is_pdf: bool, pages: Vec<PageSlot>) -> Self {
        Self {
            id,
            title,
            path,
            is_pdf,
            pages,
            outline: Vec::new(),
            current_page: 0,
            zoom: 1.0,
            view_mode: ViewMode::SinglePage,
            annotations: Vec::new(),
            adjustments: ImageAdjustments::default(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            next_annot_id: 1,
        }
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn set_zoom(&mut self, z: f32) {
        if z.is_finite() {
            self.zoom = z.clamp(MIN_ZOOM, MAX_ZOOM);
        }
    }

    pub fn zoom_in(&mut self) {
        self.set_zoom((self.zoom * 1.25 * 100.0).round() / 100.0);
    }

    pub fn zoom_out(&mut self) {
        self.set_zoom((self.zoom / 1.25 * 100.0).round() / 100.0);
    }

    pub fn rotate_current(&mut self, delta_deg: i32) {
        let idx = self.current_page;
        let Some(slot) = self.pages.get_mut(idx) else {
            return;
        };
        let prev = slot.rotation_deg;
        let next = ((i32::from(prev) + delta_deg).rem_euclid(360)) as u16;
        slot.rotation_deg = next;
        self.push_undo(UndoAction::RotatePage {
            slot_idx: idx,
            prev_deg: prev,
            new_deg: next,
        });
    }

    pub fn delete_page(&mut self, idx: usize) -> bool {
        if self.pages.len() <= 1 || idx >= self.pages.len() {
            return false;
        }
        let slot = self.pages.remove(idx);
        if self.current_page >= self.pages.len() {
            self.current_page = self.pages.len().saturating_sub(1);
        }
        self.push_undo(UndoAction::DeletePage { slot_idx: idx, slot });
        true
    }

    pub fn move_page(&mut self, from: usize, to: usize) -> bool {
        if from >= self.pages.len() || to >= self.pages.len() || from == to {
            return false;
        }
        self.pages.swap(from, to);
        self.current_page = to;
        self.push_undo(UndoAction::SwapPages { a: from, b: to });
        true
    }

    pub fn add_annotation(&mut self, mut annot: Annotation) -> u64 {
        let id = self.next_annot_id;
        self.next_annot_id += 1;
        annot.id = id;
        self.annotations.push(annot.clone());
        self.push_undo(UndoAction::AddAnnotation(annot));
        id
    }

    pub fn set_adjustments(&mut self, next: ImageAdjustments) -> bool {
        if self.adjustments == next {
            return false;
        }
        let prev = self.adjustments;
        self.adjustments = next;
        self.push_undo(UndoAction::SetAdjustments { prev, next });
        true
    }

    pub fn toggle_flip_horizontal(&mut self) {
        let mut next = self.adjustments;
        next.flip_h = !next.flip_h;
        self.set_adjustments(next);
    }

    pub fn toggle_flip_vertical(&mut self) {
        let mut next = self.adjustments;
        next.flip_v = !next.flip_v;
        self.set_adjustments(next);
    }

    pub fn adjust_color(&mut self, mutate: impl FnOnce(&mut ImageAdjustments)) -> bool {
        let mut next = self.adjustments;
        mutate(&mut next);
        self.set_adjustments(next)
    }

    pub fn reset_color_adjustments(&mut self) -> bool {
        self.adjust_color(|a| {
            a.exposure = 0.0;
            a.contrast = 0.0;
            a.saturation = 0.0;
        })
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        let Some(action) = self.undo_stack.pop() else {
            return false;
        };
        match &action {
            UndoAction::AddAnnotation(annot) => {
                self.annotations.retain(|a| a.id != annot.id);
            }
            UndoAction::RotatePage { slot_idx, prev_deg, .. } => {
                if let Some(slot) = self.pages.get_mut(*slot_idx) {
                    slot.rotation_deg = *prev_deg;
                }
            }
            UndoAction::DeletePage { slot_idx, slot } => {
                let pos = (*slot_idx).min(self.pages.len());
                self.pages.insert(pos, slot.clone());
                self.current_page = pos;
            }
            UndoAction::SwapPages { a, b } => {
                if *a < self.pages.len() && *b < self.pages.len() {
                    self.pages.swap(*a, *b);
                    self.current_page = *a;
                }
            }
            UndoAction::SetAdjustments { prev, .. } => {
                self.adjustments = *prev;
            }
        }
        self.redo_stack.push(action);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(action) = self.redo_stack.pop() else {
            return false;
        };
        match &action {
            UndoAction::AddAnnotation(annot) => {
                self.annotations.push(annot.clone());
            }
            UndoAction::RotatePage { slot_idx, new_deg, .. } => {
                if let Some(slot) = self.pages.get_mut(*slot_idx) {
                    slot.rotation_deg = *new_deg;
                }
            }
            UndoAction::DeletePage { slot_idx, .. } => {
                if self.pages.len() > 1 && *slot_idx < self.pages.len() {
                    self.pages.remove(*slot_idx);
                    if self.current_page >= self.pages.len() {
                        self.current_page = self.pages.len().saturating_sub(1);
                    }
                }
            }
            UndoAction::SwapPages { a, b } => {
                if *a < self.pages.len() && *b < self.pages.len() {
                    self.pages.swap(*a, *b);
                    self.current_page = *b;
                }
            }
            UndoAction::SetAdjustments { next, .. } => {
                self.adjustments = *next;
            }
        }
        if self.undo_stack.len() >= MAX_UNDO_DEPTH {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(action);
        true
    }

    /// Search across page searchable_text (case-insensitive) and return matching page indices.
    pub fn search_pages(&self, query: &str) -> Vec<usize> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        self.pages
            .iter()
            .enumerate()
            .filter(|(_, p)| p.searchable_text.to_ascii_lowercase().contains(&q))
            .map(|(i, _)| i)
            .collect()
    }

    fn push_undo(&mut self, action: UndoAction) {
        self.redo_stack.clear();
        if self.undo_stack.len() >= MAX_UNDO_DEPTH {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(action);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markup::AnnotationKind;

    fn sample_tab() -> DocumentTab {
        let pages = (0..3)
            .map(|i| PageSlot {
                source_index: i,
                rotation_deg: 0,
                label: format!("Page {}", i + 1),
                searchable_text: format!("RenkuOS manual section {}", i + 1),
            })
            .collect();
        DocumentTab::new(1, "Manual.pdf".into(), None, true, pages)
    }

    #[test]
    fn zoom_rotation_reorder_delete_and_undo_work() {
        let mut tab = sample_tab();
        tab.set_zoom(99.0);
        assert_eq!(tab.zoom, MAX_ZOOM);
        tab.set_zoom(0.01);
        assert_eq!(tab.zoom, MIN_ZOOM);

        tab.rotate_current(90);
        assert_eq!(tab.pages[0].rotation_deg, 90);
        assert!(tab.undo());
        assert_eq!(tab.pages[0].rotation_deg, 0);

        assert!(tab.move_page(0, 2));
        assert_eq!(tab.pages[2].source_index, 0);
        assert!(tab.undo());
        assert_eq!(tab.pages[0].source_index, 0);

        assert!(tab.delete_page(1));
        assert_eq!(tab.page_count(), 2);
        assert!(tab.undo());
        assert_eq!(tab.page_count(), 3);
    }

    #[test]
    fn search_and_annotation_undo_work() {
        let mut tab = sample_tab();
        assert_eq!(tab.search_pages("section 2"), vec![1]);
        let id = tab.add_annotation(Annotation {
            id: 0,
            page_source_index: 0,
            kind: AnnotationKind::Highlight,
            x: 0.1,
            y: 0.2,
            w: 0.4,
            h: 0.05,
            color_rgb: 0xFFE066,
            text: "Important".into(),
        });
        assert_eq!(tab.annotations.len(), 1);
        assert_eq!(tab.annotations[0].id, id);
        assert!(tab.undo());
        assert!(tab.annotations.is_empty());
        assert!(tab.can_redo());
        assert!(tab.redo());
        assert_eq!(tab.annotations.len(), 1);
        assert_eq!(tab.annotations[0].id, id);
        assert!(!tab.can_redo());

        tab.rotate_current(90);
        assert_eq!(tab.pages[0].rotation_deg, 90);
        assert!(tab.undo());
        assert_eq!(tab.pages[0].rotation_deg, 0);
        assert!(tab.redo());
        assert_eq!(tab.pages[0].rotation_deg, 90);

        assert!(tab.delete_page(1));
        assert_eq!(tab.page_count(), 2);
        assert!(tab.undo());
        assert_eq!(tab.page_count(), 3);
        assert!(tab.redo());
        assert_eq!(tab.page_count(), 2);
    }

    #[test]
    fn image_adjustments_modify_pixels_safely() {
        let mut px = [100u8, 120, 140, 255];
        let adj = ImageAdjustments {
            exposure: 0.5,
            contrast: 0.2,
            saturation: 0.3,
            ..Default::default()
        };
        adj.apply_rgba(&mut px);
        assert!(px[0] > 100);
        assert_eq!(px[3], 255);
    }

    #[test]
    fn flip_and_color_adjustments_roundtrip_via_undo_and_redo() {
        let mut tab = sample_tab();
        assert!(!tab.can_undo());

        tab.toggle_flip_horizontal();
        assert!(tab.adjustments.flip_h);
        assert!(tab.can_undo());

        tab.toggle_flip_vertical();
        assert!(tab.adjustments.flip_v);

        assert!(tab.adjust_color(|a| a.exposure = (a.exposure + 0.2).clamp(-1.0, 1.0)));
        assert!((tab.adjustments.exposure - 0.2).abs() < 1e-5);

        assert!(tab.reset_color_adjustments());
        assert!((tab.adjustments.exposure).abs() < 1e-5);
        // Resetting already-zero color values is a no-op and does not pollute undo stack
        assert!(!tab.reset_color_adjustments());

        // Undo Reset -> restores exposure 0.2 (while keeping flips)
        assert!(tab.undo());
        assert!((tab.adjustments.exposure - 0.2).abs() < 1e-5);
        assert!(tab.adjustments.flip_h && tab.adjustments.flip_v);

        // Undo exposure -> restores 0.0
        assert!(tab.undo());
        assert!((tab.adjustments.exposure).abs() < 1e-5);

        // Undo flip_v -> false
        assert!(tab.undo());
        assert!(!tab.adjustments.flip_v);
        assert!(tab.adjustments.flip_h);

        // Undo flip_h -> false
        assert!(tab.undo());
        assert!(!tab.adjustments.flip_h);
        assert!(!tab.can_undo());

        // Redo all four steps
        assert!(tab.redo());
        assert!(tab.adjustments.flip_h);
        assert!(tab.redo());
        assert!(tab.adjustments.flip_v);
        assert!(tab.redo());
        assert!((tab.adjustments.exposure - 0.2).abs() < 1e-5);
        assert!(tab.redo());
        assert!((tab.adjustments.exposure).abs() < 1e-5);
        assert!(!tab.can_redo());
    }
}
