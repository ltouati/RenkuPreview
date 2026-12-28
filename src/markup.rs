// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotationKind {
    Highlight,
    Underline,
    Strikethrough,
    StickyNote,
    FreehandPen,
    Rectangle,
    Arrow,
    Callout,
    Redact,
    Signature,
}

impl AnnotationKind {
    pub const TOOLBAR: [AnnotationKind; 8] = [
        AnnotationKind::Highlight,
        AnnotationKind::Underline,
        AnnotationKind::StickyNote,
        AnnotationKind::FreehandPen,
        AnnotationKind::Rectangle,
        AnnotationKind::Arrow,
        AnnotationKind::Redact,
        AnnotationKind::Signature,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AnnotationKind::Highlight => "Highlight",
            AnnotationKind::Underline => "Underline",
            AnnotationKind::Strikethrough => "Strike",
            AnnotationKind::StickyNote => "Note",
            AnnotationKind::FreehandPen => "Pen",
            AnnotationKind::Rectangle => "Box",
            AnnotationKind::Arrow => "Arrow",
            AnnotationKind::Callout => "Callout",
            AnnotationKind::Redact => "Redact",
            AnnotationKind::Signature => "Sign",
        }
    }
}

/// Page annotation stored in normalized page coordinates (`0.0..=1.0`).
#[derive(Debug, Clone, PartialEq)]
pub struct Annotation {
    pub id: u64,
    pub page_source_index: usize,
    pub kind: AnnotationKind,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub color_rgb: u32,
    pub text: String,
}

/// Permanently burn redaction rectangles into an RGBA8 pixel buffer (solid opaque black)
/// so exported/saved documents never leak underlying pixels.
pub fn burn_redactions_rgba(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    page_source_index: usize,
    annotations: &[Annotation],
) {
    if width == 0 || height == 0 {
        return;
    }
    let Some(expected) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return;
    };
    if rgba.len() < expected {
        return;
    }
    for annot in annotations {
        if annot.page_source_index != page_source_index || annot.kind != AnnotationKind::Redact {
            continue;
        }
        if !annot.x.is_finite()
            || !annot.y.is_finite()
            || !annot.w.is_finite()
            || !annot.h.is_finite()
        {
            continue;
        }
        let lx = annot.x.min(annot.x + annot.w).clamp(0.0, 1.0);
        let rx = annot.x.max(annot.x + annot.w).clamp(0.0, 1.0);
        let ty = annot.y.min(annot.y + annot.h).clamp(0.0, 1.0);
        let by = annot.y.max(annot.y + annot.h).clamp(0.0, 1.0);
        let x0 = ((lx * width as f32).floor() as u32).min(width);
        let y0 = ((ty * height as f32).floor() as u32).min(height);
        let x1 = ((rx * width as f32).ceil() as u32).min(width);
        let y1 = ((by * height as f32).ceil() as u32).min(height);
        for y in y0..y1 {
            for x in x0..x1 {
                let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
                rgba[idx] = 0;
                rgba[idx + 1] = 0;
                rgba[idx + 2] = 0;
                rgba[idx + 3] = 255;
            }
        }
    }
}

/// Composite non-redaction markups (highlights, underlines, boxes, notes, etc.)
/// into an RGBA8 pixel buffer for printing so on-screen annotations match paper output.
pub fn burn_visible_annotations_rgba(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    page_source_index: usize,
    annotations: &[Annotation],
) {
    if width == 0 || height == 0 {
        return;
    }
    let Some(expected) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return;
    };
    if rgba.len() < expected {
        return;
    }
    for annot in annotations {
        if annot.page_source_index != page_source_index || annot.kind == AnnotationKind::Redact {
            continue;
        }
        if !annot.x.is_finite()
            || !annot.y.is_finite()
            || !annot.w.is_finite()
            || !annot.h.is_finite()
        {
            continue;
        }
        let lx = annot.x.min(annot.x + annot.w).clamp(0.0, 1.0);
        let rx = annot.x.max(annot.x + annot.w).clamp(0.0, 1.0);
        let ty = annot.y.min(annot.y + annot.h).clamp(0.0, 1.0);
        let by = annot.y.max(annot.y + annot.h).clamp(0.0, 1.0);
        let x0 = ((lx * width as f32).floor() as u32).min(width);
        let y0 = ((ty * height as f32).floor() as u32).min(height);
        let x1 = ((rx * width as f32).ceil() as u32).min(width);
        let y1 = ((by * height as f32).ceil() as u32).min(height);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let cr = ((annot.color_rgb >> 16) & 0xFF) as f32;
        let cg = ((annot.color_rgb >> 8) & 0xFF) as f32;
        let cb = (annot.color_rgb & 0xFF) as f32;
        let border = (width.min(height) / 300).clamp(2, 6);
        let alpha = match annot.kind {
            AnnotationKind::Highlight => 0.36_f32,
            AnnotationKind::Underline | AnnotationKind::Strikethrough => 0.85_f32,
            _ => 0.22_f32,
        };
        let (fy0, fy1) = match annot.kind {
            AnnotationKind::Underline => (y1.saturating_sub(border.max(2)), y1),
            AnnotationKind::Strikethrough => {
                let mid = y0 + (y1 - y0) / 2;
                (mid.saturating_sub(1), (mid + border.max(2)).min(y1))
            }
            _ => (y0, y1),
        };
        for y in fy0..fy1 {
            for x in x0..x1 {
                let on_border = !matches!(
                    annot.kind,
                    AnnotationKind::Highlight
                        | AnnotationKind::Underline
                        | AnnotationKind::Strikethrough
                ) && (x < x0 + border
                    || x + border >= x1
                    || y < y0 + border
                    || y + border >= y1);
                let a = if on_border { 0.90 } else { alpha };
                let inv = 1.0 - a;
                let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
                rgba[idx] = (rgba[idx] as f32 * inv + cr * a).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 1] =
                    (rgba[idx + 1] as f32 * inv + cg * a).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 2] =
                    (rgba[idx + 2] as f32 * inv + cb * a).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 3] = 255;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_burns_opaque_black_pixels() {
        let mut buf = vec![255u8; 10 * 10 * 4];
        let annot = Annotation {
            id: 1,
            page_source_index: 0,
            kind: AnnotationKind::Redact,
            x: 0.2,
            y: 0.2,
            w: 0.4,
            h: 0.4,
            color_rgb: 0x000000,
            text: String::new(),
        };
        burn_redactions_rgba(&mut buf, 10, 10, 0, &[annot]);
        // Pixel (3, 3) is inside redaction -> opaque black
        let inside = (3 * 10 + 3) * 4;
        assert_eq!(&buf[inside..inside + 4], &[0, 0, 0, 255]);
        // Pixel (0, 0) is outside -> untouched white
        assert_eq!(&buf[0..4], &[255, 255, 255, 255]);
    }

    #[test]
    fn visible_annotations_blend_highlight_into_print_rgba() {
        let mut buf = vec![255u8; 20 * 20 * 4];
        let hl = Annotation {
            id: 2,
            page_source_index: 0,
            kind: AnnotationKind::Highlight,
            x: 0.25,
            y: 0.25,
            w: 0.5,
            h: 0.25,
            color_rgb: 0xFFE066,
            text: "Highlight".into(),
        };
        burn_visible_annotations_rgba(&mut buf, 20, 20, 0, &[hl]);
        let inside = (7 * 20 + 7) * 4;
        assert_eq!(buf[inside], 255);
        assert!(buf[inside + 2] < 210); // yellow highlight reduces blue channel
        assert_eq!(&buf[0..4], &[255, 255, 255, 255]); // outside stays white
    }
}
