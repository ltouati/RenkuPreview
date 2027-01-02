// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::document::{ExportFormat, ImageAdjustments, OutlineItem};
use crate::markup::{Annotation, burn_redactions_rgba, burn_visible_annotations_rgba};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::content::ops::{
    NextLineAndShowText, ShowText, ShowTextWithParameters, ShowTexts, TypedInstruction,
};
use hayro::hayro_syntax::object::{
    self as pdf_obj, Array, Dict, MaybeRef, Name, Object, ObjectIdentifier,
};
use hayro::hayro_syntax::page::Page;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::peniko::ImageAlphaType;
use hayro::{PixmapSettings, RenderCache, RenderSettings, render};
use image::{ImageBuffer, Rgba};
use renku_kit::fast_image::{
    FastDecodeLimits, FastJpegOutcome, PixelOrder, fit_within_bounds, resize_4ch_bilinear,
    swap_rb_4ch_in_place, try_decode_jpeg_fit,
};
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;

pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_RASTER_DIM: u32 = 2400;
/// Maximum pixel edge uploaded to GPUI's 2048x2048 polychrome atlas (leaving
/// room for sidebar thumbnails and toolbar sprites, matching PDF view cap).
pub const MAX_GPUI_ATLAS_DIM: u32 = 1600;

#[derive(Debug, Clone)]
pub struct RasterPage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl RasterPage {
    pub fn rotated(&self, deg: u16) -> Self {
        let img = match ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(
            self.width,
            self.height,
            self.rgba.clone(),
        ) {
            Some(i) => image::DynamicImage::ImageRgba8(i),
            None => return self.clone(),
        };
        let rotated = match deg % 360 {
            90 => img.rotate90(),
            180 => img.rotate180(),
            270 => img.rotate270(),
            _ => img,
        };
        let rgba = rotated.to_rgba8();
        Self {
            width: rgba.width(),
            height: rgba.height(),
            rgba: rgba.into_raw(),
        }
    }

    /// Returns a fast downscaled copy capped at `max_dim` on its longest edge
    /// for silky 60 FPS interactive rotation animation.
    pub fn downscaled(&self, max_dim: u32) -> Self {
        let cap = max_dim.clamp(64, MAX_RASTER_DIM);
        if self.width <= cap && self.height <= cap {
            return self.clone();
        }
        let img = match ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(
            self.width,
            self.height,
            self.rgba.clone(),
        ) {
            Some(i) => image::DynamicImage::ImageRgba8(i),
            None => return self.clone(),
        };
        let thumb = img.thumbnail(cap, cap).to_rgba8();
        Self {
            width: thumb.width(),
            height: thumb.height(),
            rgba: thumb.into_raw(),
        }
    }

    /// Returns a pre-transformed (adjusted, redacted, flipped, and rotated)
    /// downscaled `RasterPage` suitable for smooth arbitrary-angle animation.
    pub fn animation_proxy(
        &self,
        adjustments: &ImageAdjustments,
        page_source_index: usize,
        annotations: &[Annotation],
        rotation_deg: u16,
        max_dim: u32,
    ) -> Self {
        self.downscaled(max_dim).transformed_rgba(
            adjustments,
            page_source_index,
            annotations,
            rotation_deg,
            false,
        )
    }

    /// Pure-Rust bilinear 2D rotation by `angle_deg` (clockwise positive) into a
    /// tight BGRA8 `RenderImage` whose outer corners blend seamlessly with
    /// `canvas_bg_rgb`.
    pub fn rotated_arbitrary_to_gpui(
        &self,
        angle_deg: f32,
        canvas_bg_rgb: u32,
    ) -> Option<(Arc<gpui::RenderImage>, u32, u32)> {
        if self.width == 0
            || self.height == 0
            || self.width > MAX_RASTER_DIM
            || self.height > MAX_RASTER_DIM
            || !angle_deg.is_finite()
        {
            return None;
        }
        let expected = (self.width as usize)
            .checked_mul(self.height as usize)?
            .checked_mul(4)?;
        if self.rgba.len() < expected {
            return None;
        }
        let sw = self.width as i32;
        let sh = self.height as i32;
        let sw_f = self.width as f32;
        let sh_f = self.height as f32;
        let rad = angle_deg.to_radians();
        let cos_a = rad.cos();
        let sin_a = rad.sin();

        let out_w = ((sw_f * cos_a.abs() + sh_f * sin_a.abs() - 1e-4).ceil() as u32).clamp(1, 1024);
        let out_h = ((sw_f * sin_a.abs() + sh_f * cos_a.abs() - 1e-4).ceil() as u32).clamp(1, 1024);
        let bg_r = ((canvas_bg_rgb >> 16) & 0xFF) as u8;
        let bg_g = ((canvas_bg_rgb >> 8) & 0xFF) as u8;
        let bg_b = (canvas_bg_rgb & 0xFF) as u8;

        let mut bgra = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
        let src_cx = (sw_f - 1.0) * 0.5;
        let src_cy = (sh_f - 1.0) * 0.5;
        let dst_cx = (out_w as f32 - 1.0) * 0.5;
        let dst_cy = (out_h as f32 - 1.0) * 0.5;
        let src = &self.rgba;
        let stride = self.width as usize;

        for dy in 0..out_h {
            let py = dy as f32 - dst_cy;
            let row_base = (dy as usize) * (out_w as usize) * 4;
            for dx in 0..out_w {
                let px = dx as f32 - dst_cx;
                // Inverse clockwise rotation maps destination back into source coordinates
                let sx = px * cos_a + py * sin_a + src_cx;
                let sy = -px * sin_a + py * cos_a + src_cy;
                let out_i = row_base + (dx as usize) * 4;

                if sx < -0.5 || sy < -0.5 || sx > sw_f - 0.5 || sy > sh_f - 0.5 {
                    bgra[out_i] = bg_b;
                    bgra[out_i + 1] = bg_g;
                    bgra[out_i + 2] = bg_r;
                    bgra[out_i + 3] = 255;
                    continue;
                }

                // Soft 1px edge anti-aliasing against canvas background
                let edge_x = (sx + 0.5).min(sw_f - 0.5 - sx).clamp(0.0, 1.0);
                let edge_y = (sy + 0.5).min(sh_f - 0.5 - sy).clamp(0.0, 1.0);
                let cov = edge_x.min(edge_y);

                let sx_c = sx.clamp(0.0, sw_f - 1.0);
                let sy_c = sy.clamp(0.0, sh_f - 1.0);
                let x0 = sx_c.floor() as i32;
                let y0 = sy_c.floor() as i32;
                let x1 = (x0 + 1).min(sw - 1);
                let y1 = (y0 + 1).min(sh - 1);
                let fx = sx_c - x0 as f32;
                let fy = sy_c - y0 as f32;

                let i00 = ((y0 as usize) * stride + (x0 as usize)) * 4;
                let i10 = ((y0 as usize) * stride + (x1 as usize)) * 4;
                let i01 = ((y1 as usize) * stride + (x0 as usize)) * 4;
                let i11 = ((y1 as usize) * stride + (x1 as usize)) * 4;

                let w00 = (1.0 - fx) * (1.0 - fy);
                let w10 = fx * (1.0 - fy);
                let w01 = (1.0 - fx) * fy;
                let w11 = fx * fy;

                let r = src[i00] as f32 * w00
                    + src[i10] as f32 * w10
                    + src[i01] as f32 * w01
                    + src[i11] as f32 * w11;
                let g = src[i00 + 1] as f32 * w00
                    + src[i10 + 1] as f32 * w10
                    + src[i01 + 1] as f32 * w01
                    + src[i11 + 1] as f32 * w11;
                let b = src[i00 + 2] as f32 * w00
                    + src[i10 + 2] as f32 * w10
                    + src[i01 + 2] as f32 * w01
                    + src[i11 + 2] as f32 * w11;

                let a = (src[i00 + 3] as f32 * w00
                    + src[i10 + 3] as f32 * w10
                    + src[i01 + 3] as f32 * w01
                    + src[i11 + 3] as f32 * w11)
                    / 255.0;
                // Composite translucent pixels over white page background before canvas blend
                let pr = r * a + 255.0 * (1.0 - a);
                let pg = g * a + 255.0 * (1.0 - a);
                let pb = b * a + 255.0 * (1.0 - a);

                let inv = 1.0 - cov;
                bgra[out_i] = (pb * cov + bg_b as f32 * inv).round().clamp(0.0, 255.0) as u8;
                bgra[out_i + 1] = (pg * cov + bg_g as f32 * inv).round().clamp(0.0, 255.0) as u8;
                bgra[out_i + 2] = (pr * cov + bg_r as f32 * inv).round().clamp(0.0, 255.0) as u8;
                bgra[out_i + 3] = 255;
            }
        }
        let buf = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(out_w, out_h, bgra)?;
        let frame = image::Frame::new(buf);
        Some((
            Arc::new(gpui::RenderImage::new(smallvec::smallvec![frame])),
            out_w,
            out_h,
        ))
    }

    pub fn flipped(&self, flip_h: bool, flip_v: bool) -> Self {
        if !flip_h && !flip_v {
            return self.clone();
        }
        let img = match ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(
            self.width,
            self.height,
            self.rgba.clone(),
        ) {
            Some(i) => image::DynamicImage::ImageRgba8(i),
            None => return self.clone(),
        };
        let img = if flip_h { img.fliph() } else { img };
        let img = if flip_v { img.flipv() } else { img };
        let rgba = img.to_rgba8();
        Self {
            width: rgba.width(),
            height: rgba.height(),
            rgba: rgba.into_raw(),
        }
    }

    /// Canonical transform pipeline in source-page space:
    /// 1. Color adjustments
    /// 2. Visible annotations (for print/export)
    /// 3. Redactions LAST (opaque black always obliterates both content and markups)
    /// 4. Flip horizontal / vertical
    /// 5. Cardinal rotation (0/90/180/270 deg)
    fn transformed_rgba(
        &self,
        adjustments: &ImageAdjustments,
        page_source_index: usize,
        annotations: &[Annotation],
        rotation_deg: u16,
        include_visible_markups: bool,
    ) -> Self {
        let mut rgba = self.rgba.clone();
        adjustments.apply_rgba(&mut rgba);
        if include_visible_markups {
            burn_visible_annotations_rgba(
                &mut rgba,
                self.width,
                self.height,
                page_source_index,
                annotations,
            );
        }
        burn_redactions_rgba(
            &mut rgba,
            self.width,
            self.height,
            page_source_index,
            annotations,
        );
        let mut page = Self {
            width: self.width,
            height: self.height,
            rgba,
        };
        if adjustments.flip_h || adjustments.flip_v {
            page = page.flipped(adjustments.flip_h, adjustments.flip_v);
        }
        if rotation_deg % 360 != 0 {
            page = page.rotated(rotation_deg);
        }
        page
    }

    /// Produce an RGBA8 raster ready for native `BPrintJob` spooling with all
    /// color adjustments, visible markups, redactions (burned last), flips, and
    /// rotation applied in canonical coordinate space.
    pub fn to_print_rgba(
        &self,
        adjustments: &ImageAdjustments,
        page_source_index: usize,
        annotations: &[Annotation],
        rotation_deg: u16,
    ) -> Self {
        self.transformed_rgba(
            adjustments,
            page_source_index,
            annotations,
            rotation_deg,
            true,
        )
    }

    /// Convert RGBA8 into a GPUI `RenderImage` (BGRA8 frame) after applying
    /// adjustments, burning in redactions, flipping, and rotating.
    pub fn to_gpui_image(
        &self,
        adjustments: &ImageAdjustments,
        page_source_index: usize,
        annotations: &[Annotation],
        rotation_deg: u16,
    ) -> Option<Arc<gpui::RenderImage>> {
        let mut page = self.transformed_rgba(
            adjustments,
            page_source_index,
            annotations,
            rotation_deg,
            false,
        );
        if page.width > MAX_GPUI_ATLAS_DIM || page.height > MAX_GPUI_ATLAS_DIM {
            let (dst_w, dst_h) =
                fit_within_bounds(page.width, page.height, MAX_GPUI_ATLAS_DIM, MAX_GPUI_ATLAS_DIM);
            page.rgba =
                resize_4ch_bilinear(&page.rgba, page.width, page.height, dst_w, dst_h, false)?;
            page.width = dst_w;
            page.height = dst_h;
        }
        // Convert RGBA -> BGRA for GPUI RenderImage using SIMD.
        swap_rb_4ch_in_place(&mut page.rgba);
        let buf = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(page.width, page.height, page.rgba)?;
        let frame = image::Frame::new(buf);
        Some(Arc::new(gpui::RenderImage::new(smallvec::smallvec![frame])))
    }

    pub fn export_to_file(
        &self,
        path: &Path,
        format: ExportFormat,
        adjustments: &ImageAdjustments,
        page_source_index: usize,
        annotations: &[Annotation],
        rotation_deg: u16,
    ) -> Result<(), String> {
        let page = self.transformed_rgba(
            adjustments,
            page_source_index,
            annotations,
            rotation_deg,
            true,
        );
        let img = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(page.width, page.height, page.rgba)
            .ok_or_else(|| "invalid raster dimensions".to_string())?;
        let mut cursor = std::io::Cursor::new(Vec::new());
        let img_fmt = match format {
            ExportFormat::Png => image::ImageFormat::Png,
            ExportFormat::Jpeg => image::ImageFormat::Jpeg,
            ExportFormat::Webp => image::ImageFormat::WebP,
        };
        if matches!(format, ExportFormat::Jpeg) {
            image::DynamicImage::ImageRgba8(img)
                .to_rgb8()
                .write_to(&mut cursor, img_fmt)
                .map_err(|e| e.to_string())?;
        } else {
            image::DynamicImage::ImageRgba8(img)
                .write_to(&mut cursor, img_fmt)
                .map_err(|e| e.to_string())?;
        }
        renku_kit::atomic_write_private(path, &cursor.into_inner()).map_err(|e| e.to_string())
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const fn o_nofollow_nonblock() -> i32 {
    0x20000 | 0x800
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const fn o_nofollow_nonblock() -> i32 {
    0x10000 | 0x800
}

#[cfg(target_os = "haiku")]
const fn o_nofollow_nonblock() -> i32 {
    0x0008_0000 | 0x0000_0080 // O_NOFOLLOW (0x00080000) | O_NONBLOCK (0x00000080)
}

#[cfg(not(any(
    all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")),
    target_os = "haiku"
)))]
const fn o_nofollow_nonblock() -> i32 {
    0
}

pub fn read_regular_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    let mut opts = OpenOptions::new();
    opts.read(true).custom_flags(o_nofollow_nonblock());
    let file = opts
        .open(path)
        .map_err(|e| format!("open failed for {}: {e}", path.display()))?;
    let meta = file.metadata().map_err(|e| format!("stat failed: {e}"))?;
    if !meta.is_file() {
        return Err("refusing non-regular file".to_string());
    }
    if meta.len() > max_bytes {
        return Err(format!("file exceeds {max_bytes} byte safety limit"));
    }
    let mut bytes = Vec::new();
    let reserve_len = usize::try_from(meta.len().min(max_bytes))
        .map_err(|_| "file size exceeds address space".to_string())?;
    bytes
        .try_reserve_exact(reserve_len)
        .map_err(|_| "out of memory reading file".to_string())?;
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| format!("read failed: {e}"))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!("file grew past {max_bytes} byte safety limit"));
    }
    Ok(bytes)
}

/// Parse a PDF once for multi-page batch rendering (e.g. printing).
pub fn parse_pdf(pdf_bytes: Arc<Vec<u8>>) -> Option<Pdf> {
    catch_unwind(AssertUnwindSafe(move || Pdf::new(pdf_bytes).ok()))
        .ok()
        .flatten()
}

/// Render a page from an already-parsed `hayro` `Pdf` with strict dimension bounds.
pub fn render_pdf_page_from_doc(pdf: &Pdf, page_idx: usize, max_dim: u32) -> Option<RasterPage> {
    let capped = max_dim.clamp(64, MAX_RASTER_DIM);
    catch_unwind(AssertUnwindSafe(|| {
        let page = pdf.pages().get(page_idx)?;
        let (pw, ph) = page.render_dimensions();
        if !pw.is_finite() || !ph.is_finite() || pw <= 0.0 || ph <= 0.0 {
            return None;
        }
        let scale = (capped as f32 / pw.max(ph)).min(4.0);
        if !scale.is_finite()
            || scale <= 0.0
            || (pw * scale) < 1.0
            || (ph * scale) < 1.0
            || (pw * scale) > (capped as f32 + 1.0)
            || (ph * scale) > (capped as f32 + 1.0)
        {
            return None;
        }
        let cache = RenderCache::new();
        let pixmap = render(
            page,
            &cache,
            &InterpreterSettings::default(),
            &RenderSettings::default(),
            &PixmapSettings {
                x_scale: scale,
                y_scale: scale,
                bg_color: WHITE,
            },
        );
        let width = u32::from(pixmap.width());
        let height = u32::from(pixmap.height());
        let rgba = pixmap.take_rgba8(ImageAlphaType::Alpha);
        Some(RasterPage { width, height, rgba })
    }))
    .ok()
    .flatten()
}

/// Render a PDF page using pure-Rust `hayro` with strict dimension bounds.
pub fn render_pdf_page(pdf_bytes: Arc<Vec<u8>>, page_idx: usize, max_dim: u32) -> Option<RasterPage> {
    let pdf = parse_pdf(pdf_bytes)?;
    render_pdf_page_from_doc(&pdf, page_idx, max_dim)
}

pub fn pdf_page_count(pdf_bytes: Arc<Vec<u8>>) -> Option<usize> {
    catch_unwind(AssertUnwindSafe(move || {
        let pdf = Pdf::new(pdf_bytes).ok()?;
        Some(pdf.pages().len())
    }))
    .ok()
    .flatten()
}

/// Extracted metadata from a parsed PDF document: bounded page count, per-page
/// extracted text (for Find), and genuine PDF `/Outlines` bookmarks (never fabricated).
#[derive(Debug, Clone)]
pub struct PdfInspection {
    pub page_count: usize,
    pub page_texts: Vec<String>,
    pub outline: Vec<OutlineItem>,
}

const MAX_OUTLINE_ITEMS: usize = 500;
const MAX_OUTLINE_DEPTH: u8 = 8;
const MAX_TEXT_OPS_PER_PAGE: usize = 50_000;
const MAX_TEXT_BYTES_PER_PAGE: usize = 16_384;

fn decode_pdf_string_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) && bytes.len() >= 2 {
        let units = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c));
        let mut out = String::new();
        for ch in char::decode_utf16(units).flatten() {
            if !ch.is_control() || ch == ' ' {
                out.push(ch);
            }
        }
        return out;
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8
            .chars()
            .filter(|c| !c.is_control() || *c == ' ' || *c == '\t')
            .collect();
    }
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if (0x20..=0x7E).contains(&b) || b >= 0xA0 {
            out.push(char::from(b));
        } else if b == b'\t' || b == b'\n' || b == b'\r' {
            out.push(' ');
        }
    }
    out
}

fn push_pdf_text_fragment(out: &mut String, bytes: &[u8]) {
    if out.len() >= MAX_TEXT_BYTES_PER_PAGE {
        return;
    }
    let decoded = decode_pdf_string_bytes(bytes);
    if decoded.is_empty() {
        return;
    }
    for ch in decoded.chars() {
        if out.len() + ch.len_utf8() > MAX_TEXT_BYTES_PER_PAGE {
            break;
        }
        out.push(ch);
    }
}

fn push_space_if_needed(out: &mut String) {
    if !out.is_empty() && !out.ends_with(' ') && out.len() < MAX_TEXT_BYTES_PER_PAGE {
        out.push(' ');
    }
}

fn extract_page_text(page: &Page<'_>) -> String {
    let mut out = String::new();
    let mut ops = page.typed_operations();
    for _ in 0..MAX_TEXT_OPS_PER_PAGE {
        if out.len() >= MAX_TEXT_BYTES_PER_PAGE {
            break;
        }
        let Some(op) = ops.next() else {
            break;
        };
        match op {
            TypedInstruction::ShowText(ShowText(s)) => {
                push_pdf_text_fragment(&mut out, s.as_bytes());
            }
            TypedInstruction::NextLineAndShowText(NextLineAndShowText(s)) => {
                push_space_if_needed(&mut out);
                push_pdf_text_fragment(&mut out, s.as_bytes());
            }
            TypedInstruction::ShowTextWithParameters(ShowTextWithParameters(_, _, s)) => {
                push_space_if_needed(&mut out);
                push_pdf_text_fragment(&mut out, s.as_bytes());
            }
            TypedInstruction::ShowTexts(ShowTexts(arr)) => {
                for item in arr.iter::<Object<'_>>() {
                    if out.len() >= MAX_TEXT_BYTES_PER_PAGE {
                        break;
                    }
                    match item {
                        Object::String(s) => push_pdf_text_fragment(&mut out, s.as_bytes()),
                        Object::Number(n) if n.as_f32() < -180.0 => push_space_if_needed(&mut out),
                        _ => {}
                    }
                }
            }
            TypedInstruction::NextLine(_)
            | TypedInstruction::NextLineAndSetLeading(_)
            | TypedInstruction::NextLineUsingLeading(_)
            | TypedInstruction::EndText(_) => {
                push_space_if_needed(&mut out);
            }
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn resolve_dest_page_index(
    arr: &Array<'_>,
    page_ids: &HashMap<ObjectIdentifier, usize>,
    page_count: usize,
) -> Option<usize> {
    let first = arr.raw_iter().next()?;
    match first {
        MaybeRef::Ref(obj_ref) => page_ids.get(&obj_ref.into()).copied(),
        MaybeRef::NotRef(Object::Number(n)) => {
            let f = n.as_f32();
            if f.is_finite() && f >= 0.0 && f.fract() == 0.0 {
                let idx = f as usize;
                if idx < page_count { Some(idx) } else { None }
            } else {
                None
            }
        }
        MaybeRef::NotRef(_) => None,
    }
}

fn extract_outline_dest_page(
    dict: &Dict<'_>,
    page_ids: &HashMap<ObjectIdentifier, usize>,
    page_count: usize,
) -> Option<usize> {
    if let Some(dest_arr) = dict.get::<Array<'_>>(b"Dest") {
        return resolve_dest_page_index(&dest_arr, page_ids, page_count);
    }
    if let Some(action) = dict.get::<Dict<'_>>(b"A") {
        let is_goto = action
            .get::<Name<'_>>(b"S")
            .is_some_and(|n| n.as_ref() == b"GoTo");
        if is_goto && let Some(dest_arr) = action.get::<Array<'_>>(b"D") {
            return resolve_dest_page_index(&dest_arr, page_ids, page_count);
        }
    }
    None
}

fn extract_pdf_outline(pdf: &Pdf, max_pages: usize) -> Vec<OutlineItem> {
    let pages = pdf.pages();
    let page_count = pages.len().min(max_pages);
    let mut page_ids = HashMap::with_capacity(page_count);
    for (idx, page) in pages.iter().take(page_count).enumerate() {
        if let Some(id) = page.raw().obj_id() {
            page_ids.insert(id, idx);
        }
    }
    let Some(catalog) = pdf.xref().get::<Dict<'_>>(pdf.xref().root_id()) else {
        return Vec::new();
    };
    let Some(outlines_root) = catalog.get::<Dict<'_>>(b"Outlines") else {
        return Vec::new();
    };
    let Some(first_ref) = outlines_root.get_ref(b"First") else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut visited = HashSet::new();
    let mut stack: Vec<(ObjectIdentifier, u8)> = vec![(first_ref.into(), 0)];

    while let Some((obj_id, depth)) = stack.pop() {
        if out.len() >= MAX_OUTLINE_ITEMS || !visited.insert(obj_id) {
            continue;
        }
        let Some(dict) = pdf.xref().get::<Dict<'_>>(obj_id) else {
            continue;
        };
        if let Some(next_ref) = dict.get_ref(b"Next") {
            stack.push((next_ref.into(), depth));
        }
        if depth < MAX_OUTLINE_DEPTH
            && let Some(child_ref) = dict.get_ref(b"First")
        {
            stack.push((child_ref.into(), depth + 1));
        }
        let title = dict
            .get::<pdf_obj::String<'_>>(b"Title")
            .map(|s| decode_pdf_string_bytes(s.as_bytes()).trim().to_string())
            .unwrap_or_default();
        if !title.is_empty()
            && let Some(page_index) = extract_outline_dest_page(&dict, &page_ids, page_count)
        {
            out.push(OutlineItem {
                title,
                page_index,
                level: depth.min(6),
            });
        }
    }
    out
}

/// Inspect a PDF once to obtain its bounded page count, per-page extracted
/// searchable text, and genuine `/Outlines` bookmarks.
pub fn inspect_pdf(pdf_bytes: Arc<Vec<u8>>, max_pages: usize) -> Option<PdfInspection> {
    catch_unwind(AssertUnwindSafe(move || {
        let pdf = Pdf::new(pdf_bytes).ok()?;
        let pages = pdf.pages();
        let page_count = pages.len().min(max_pages);
        let page_texts: Vec<String> = pages
            .iter()
            .take(page_count)
            .map(extract_page_text)
            .collect();
        let outline = extract_pdf_outline(&pdf, max_pages);
        Some(PdfInspection {
            page_count,
            page_texts,
            outline,
        })
    }))
    .ok()
    .flatten()
}

pub fn decode_raster_image(bytes: &[u8]) -> Result<RasterPage, String> {
    const MAX_SOURCE_DIM: u32 = 16_384;
    const MAX_SOURCE_PIXELS: u64 = 33_554_432;
    const MAX_ALLOC_BYTES: u64 = 128 * 1024 * 1024;

    catch_unwind(AssertUnwindSafe(move || -> Result<RasterPage, String> {
        let fast_limits = FastDecodeLimits {
            max_width: MAX_SOURCE_DIM,
            max_height: MAX_SOURCE_DIM,
            max_pixels: MAX_SOURCE_PIXELS,
            max_alloc_bytes: MAX_ALLOC_BYTES,
        };
        match try_decode_jpeg_fit(
            bytes,
            MAX_RASTER_DIM,
            MAX_RASTER_DIM,
            PixelOrder::Rgba,
            fast_limits,
        ) {
            FastJpegOutcome::Decoded(fast) => {
                return Ok(RasterPage {
                    width: fast.width,
                    height: fast.height,
                    rgba: fast.pixels,
                });
            }
            FastJpegOutcome::RejectedLimit => {
                return Err("image exceeds safety decode limits".to_string());
            }
            FastJpegOutcome::NotJpeg
            | FastJpegOutcome::UnsupportedVariant
            | FastJpegOutcome::DecodeError => {}
        }

        let make_limits = || {
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(MAX_SOURCE_DIM);
            limits.max_image_height = Some(MAX_SOURCE_DIM);
            limits.max_alloc = Some(MAX_ALLOC_BYTES);
            limits
        };
        let mut dim_reader = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| format!("image format guess failed: {e}"))?;
        dim_reader.limits(make_limits());
        let (dw, dh) = dim_reader
            .into_dimensions()
            .map_err(|e| format!("image header decode failed: {e}"))?;
        if dw == 0
            || dh == 0
            || dw > MAX_SOURCE_DIM
            || dh > MAX_SOURCE_DIM
            || u64::from(dw).saturating_mul(u64::from(dh)) > MAX_SOURCE_PIXELS
        {
            return Err("image dimensions exceed safety limits".to_string());
        }

        let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| format!("image format guess failed: {e}"))?;
        reader.limits(make_limits());
        let img = reader
            .decode()
            .map_err(|e| format!("image decode failed: {e}"))?;
        let (sw, sh) = (img.width(), img.height());
        if sw == 0 || sh == 0 {
            return Err("empty image".to_string());
        }
        let (dst_w, dst_h) = fit_within_bounds(sw, sh, MAX_RASTER_DIM, MAX_RASTER_DIM);
        let full_rgba_bytes = u64::from(sw)
            .checked_mul(u64::from(sh))
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "image size overflow".to_string())?;
        if !matches!(img, image::DynamicImage::ImageRgba8(_))
            && full_rgba_bytes > MAX_ALLOC_BYTES
            && (dst_w != sw || dst_h != sh)
        {
            let resized = img.thumbnail(MAX_RASTER_DIM, MAX_RASTER_DIM);
            let rgba = resized.into_rgba8();
            return Ok(RasterPage {
                width: rgba.width(),
                height: rgba.height(),
                rgba: rgba.into_raw(),
            });
        }
        let rgba = img.into_rgba8();
        let pixels = if dst_w != sw || dst_h != sh {
            resize_4ch_bilinear(rgba.as_raw(), sw, sh, dst_w, dst_h, false)
                .ok_or_else(|| "image resize failed".to_string())?
        } else {
            rgba.into_raw()
        };
        Ok(RasterPage {
            width: dst_w,
            height: dst_h,
            rgba: pixels,
        })
    }))
    .unwrap_or_else(|_| Err("image decoder panicked".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raster_page_exports_valid_png() {
        let page = RasterPage {
            width: 32,
            height: 24,
            rgba: vec![180u8; 32 * 24 * 4],
        };
        let dir = std::env::temp_dir().join(format!("renku_preview_exp_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("out.png");
        page.export_to_file(
            &out,
            ExportFormat::Png,
            &ImageAdjustments::default(),
            0,
            &[],
            0,
        )
        .unwrap();
        let bytes = std::fs::read(&out).unwrap();
        assert!(bytes.starts_with(b"\x89PNG"));

        let out_jpg = dir.join("out.jpg");
        page.export_to_file(
            &out_jpg,
            ExportFormat::Jpeg,
            &ImageAdjustments::default(),
            0,
            &[],
            0,
        )
        .unwrap();
        let jpg_bytes = std::fs::read(&out_jpg).unwrap();
        assert!(jpg_bytes.starts_with(&[0xFF, 0xD8]));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn raster_page_flips_horizontally_and_vertically() {
        // 2x2 image: TL=red, TR=green, BL=blue, BR=white
        let page = RasterPage {
            width: 2,
            height: 2,
            rgba: vec![
                255, 0, 0, 255, 0, 255, 0, 255,
                0, 0, 255, 255, 255, 255, 255, 255,
            ],
        };
        let fh = page.flipped(true, false);
        assert_eq!(&fh.rgba[0..4], &[0, 255, 0, 255]); // TL is now green
        assert_eq!(&fh.rgba[4..8], &[255, 0, 0, 255]); // TR is now red

        let fv = page.flipped(false, true);
        assert_eq!(&fv.rgba[0..4], &[0, 0, 255, 255]); // TL is now blue
        assert_eq!(&fv.rgba[8..12], &[255, 0, 0, 255]); // BL is now red
    }

    #[test]
    fn raster_page_rotated_arbitrary_expands_diagonal_and_handles_cardinal_angles() {
        let page = RasterPage {
            width: 40,
            height: 20,
            rgba: vec![240u8; 40 * 20 * 4],
        };
        let (_, w0, h0) = page.rotated_arbitrary_to_gpui(0.0, 0x141518).unwrap();
        assert_eq!((w0, h0), (40, 20));

        let (_, w45, h45) = page.rotated_arbitrary_to_gpui(45.0, 0x141518).unwrap();
        assert!(w45 > 40 && h45 > 20);

        let (_, w90, h90) = page.rotated_arbitrary_to_gpui(90.0, 0x141518).unwrap();
        assert_eq!((w90, h90), (20, 40));

        assert!(page.rotated_arbitrary_to_gpui(f32::NAN, 0x141518).is_none());
    }

    #[test]
    fn raster_page_to_print_rgba_applies_rotation_and_markup() {
        use crate::markup::{AnnotationKind, view_to_source_rect};
        let page = RasterPage {
            width: 40,
            height: 20,
            rgba: vec![255u8; 40 * 20 * 4],
        };
        let hl = Annotation {
            id: 1,
            page_source_index: 0,
            kind: AnnotationKind::Highlight,
            x: 0.2,
            y: 0.2,
            w: 0.6,
            h: 0.6,
            color_rgb: 0xFFE066,
            text: "Highlight".into(),
        };
        let printed = page.to_print_rgba(&ImageAdjustments::default(), 0, &[hl], 90);
        assert_eq!((printed.width, printed.height), (20, 40));
        let center = (20 * 20 + 10) * 4;
        assert!(printed.rgba[center + 2] < 210);

        // Exhaustive redaction integrity check across all 16 dihedral orientations:
        for &rot in &[0u16, 90, 180, 270] {
            for &fh in &[false, true] {
                for &fv in &[false, true] {
                    let (sx, sy, sw, sh) =
                        view_to_source_rect(0.10, 0.10, 0.25, 0.25, fh, fv, rot);
                    let red = Annotation {
                        id: 2,
                        page_source_index: 0,
                        kind: AnnotationKind::Redact,
                        x: sx,
                        y: sy,
                        w: sw,
                        h: sh,
                        color_rgb: 0x000000,
                        text: String::new(),
                    };
                    let overlap_hl = Annotation {
                        id: 3,
                        page_source_index: 0,
                        kind: AnnotationKind::Highlight,
                        x: sx,
                        y: sy,
                        w: sw,
                        h: sh,
                        color_rgb: 0xFFE066,
                        text: String::new(),
                    };
                    let adj = ImageAdjustments {
                        flip_h: fh,
                        flip_v: fv,
                        ..ImageAdjustments::default()
                    };
                    let out = page.to_print_rgba(&adj, 0, &[overlap_hl, red], rot);
                    let px_x = (0.22 * out.width as f32) as usize;
                    let px_y = (0.22 * out.height as f32) as usize;
                    let idx = (px_y * out.width as usize + px_x) * 4;
                    assert_eq!(
                        &out.rgba[idx..idx + 4],
                        &[0, 0, 0, 255],
                        "redaction missed target at rot={rot} fh={fh} fv={fv}"
                    );
                }
            }
        }

        // Malformed undersized RasterPage must return None rather than panic
        let bad = RasterPage {
            width: 40,
            height: 20,
            rgba: vec![0u8; 16],
        };
        assert!(bad.rotated_arbitrary_to_gpui(30.0, 0x141518).is_none());
    }

    fn build_test_pdf(page_texts: &[&str], with_outlines: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let mut offsets = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n");

        let push_obj = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, id: usize, body: &str| {
            offsets.push(out.len());
            out.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
        };

        let page_count = page_texts.len();
        let first_page_id = 3usize;
        let first_stream_id = first_page_id + page_count;
        let outlines_id = first_stream_id + page_count;

        let catalog = if with_outlines {
            format!("<< /Type /Catalog /Pages 2 0 R /Outlines {outlines_id} 0 R >>")
        } else {
            "<< /Type /Catalog /Pages 2 0 R >>".to_string()
        };
        push_obj(&mut out, &mut offsets, 1, &catalog);

        let kids: String = (0..page_count)
            .map(|i| format!("{} 0 R", first_page_id + i))
            .collect::<Vec<_>>()
            .join(" ");
        push_obj(
            &mut out,
            &mut offsets,
            2,
            &format!("<< /Type /Pages /Kids [{kids}] /Count {page_count} >>"),
        );

        for i in 0..page_count {
            let pid = first_page_id + i;
            let sid = first_stream_id + i;
            push_obj(
                &mut out,
                &mut offsets,
                pid,
                &format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 240 160] /Contents {sid} 0 R >>"
                ),
            );
        }

        for (i, text) in page_texts.iter().enumerate() {
            let sid = first_stream_id + i;
            let stream = format!("BT /F1 12 Tf 10 100 Td ({text}) Tj ET");
            push_obj(
                &mut out,
                &mut offsets,
                sid,
                &format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
            );
        }

        if with_outlines && page_count >= 2 {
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
                    "<< /Title (Introduction) /Parent {outlines_id} 0 R /Next {item2} 0 R /Dest [{first_page_id} 0 R /Fit] >>"
                ),
            );
            push_obj(
                &mut out,
                &mut offsets,
                item2,
                &format!(
                    "<< /Title (Deep Dive) /Parent {outlines_id} 0 R /Prev {item1} 0 R /A << /S /GoTo /D [{} 0 R /Fit] >> >>",
                    first_page_id + 1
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
    fn decode_raster_image_fast_jpeg_and_transparent_png_downscale_cleanly() {
        let mut img = image::RgbImage::new(2800, 1400);
        for px in img.pixels_mut() {
            *px = image::Rgb([220, 100, 40]);
        }
        let mut jpg = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut jpg), image::ImageFormat::Jpeg)
            .expect("encode large jpeg");

        let page = decode_raster_image(&jpg).expect("decode large jpeg");
        assert_eq!((page.width, page.height), (MAX_RASTER_DIM, 1200));
        assert_eq!(page.rgba.len(), (MAX_RASTER_DIM * 1200 * 4) as usize);
        let px = &page.rgba[0..4];
        assert!((px[0] as i16 - 220).abs() <= 6, "R wrong: {px:?}");
        assert!((px[1] as i16 - 100).abs() <= 6, "G wrong: {px:?}");
        assert!((px[2] as i16 - 40).abs() <= 6, "B wrong: {px:?}");
        assert_eq!(px[3], 255);

        // GPUI atlas upload must fit within MAX_GPUI_ATLAS_DIM (<= 1600px).
        let gpu_img = page
            .to_gpui_image(&ImageAdjustments::default(), 0, &[], 0)
            .expect("atlas-safe RenderImage");
        assert_eq!(gpu_img.size(0).width.0, MAX_GPUI_ATLAS_DIM as i32);
        assert_eq!(gpu_img.size(0).height.0, 800);

        // Transparent PNG retains alpha cleanly without dark fringe halos.
        let mut png_img = image::RgbaImage::new(16, 16);
        for (x, _y, px) in png_img.enumerate_pixels_mut() {
            *px = if x < 8 {
                image::Rgba([255, 255, 255, 255])
            } else {
                image::Rgba([0, 0, 0, 0])
            };
        }
        let mut png_bytes = Vec::new();
        image::DynamicImage::ImageRgba8(png_img)
            .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .expect("encode transparent png");
        let png_page = decode_raster_image(&png_bytes).expect("decode transparent png");
        assert_eq!((png_page.width, png_page.height), (16, 16));
        assert_eq!(&png_page.rgba[0..4], &[255, 255, 255, 255]);
        assert_eq!(&png_page.rgba[15 * 4..16 * 4], &[0, 0, 0, 0]);
    }

    #[test]
    fn retina_2880x1800_image_downscales_within_2048px_gpui_atlas_limit() {
        // Verify a 2880x1800 (Retina MacBook) PNG decodes safely and uploads to
        // GPUI RenderImage well under the 2048px atlas edge cap (<= MAX_GPUI_ATLAS_DIM).
        let img = image::RgbaImage::from_pixel(2880, 1800, image::Rgba([64, 128, 192, 255]));
        let mut png_bytes = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut png_bytes),
                image::ImageFormat::Png,
            )
            .expect("encode 2880x1800 png");

        let page = decode_raster_image(&png_bytes).expect("decode 2880x1800 png");
        assert_eq!((page.width, page.height), (2400, 1500));

        let gpu_img = page
            .to_gpui_image(&ImageAdjustments::default(), 0, &[], 0)
            .expect("downscaled RenderImage");
        let sz = gpu_img.size(0);
        assert!(
            sz.width.0 <= 2048 && sz.height.0 <= 2048,
            "RenderImage must fit within 2048px GPUI atlas limit, got {}x{}",
            sz.width.0,
            sz.height.0
        );
        assert_eq!((sz.width.0, sz.height.0), (MAX_GPUI_ATLAS_DIM as i32, 1000));
    }

    #[test]
    fn extracts_real_pdf_text_and_bookmarks_without_fabricating_outline() {
        let with_bm = Arc::new(build_test_pdf(
            &["Hello RenkuOS Manual", "Chapter Two Quantum Notes"],
            true,
        ));
        let info = inspect_pdf(Arc::clone(&with_bm), 100).expect("valid pdf");
        assert_eq!(info.page_count, 2);
        assert!(
            info.page_texts[0].contains("Hello RenkuOS Manual"),
            "got: {:?}",
            info.page_texts[0]
        );
        assert!(
            info.page_texts[1].contains("Quantum Notes"),
            "got: {:?}",
            info.page_texts[1]
        );
        assert_eq!(info.outline.len(), 2);
        assert_eq!(info.outline[0].title, "Introduction");
        assert_eq!(info.outline[0].page_index, 0);
        assert_eq!(info.outline[1].title, "Deep Dive");
        assert_eq!(info.outline[1].page_index, 1);

        // PDF without /Outlines must return an empty outline (never fake "Section 1..8")
        let no_bm = Arc::new(build_test_pdf(&["Plain Page One", "Plain Page Two"], false));
        let info_no_bm = inspect_pdf(no_bm, 100).expect("valid pdf without outlines");
        assert_eq!(info_no_bm.page_count, 2);
        assert!(info_no_bm.outline.is_empty());
        assert!(info_no_bm.page_texts[0].contains("Plain Page One"));
    }
}
