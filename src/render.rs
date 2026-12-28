// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::document::{ExportFormat, ImageAdjustments};
use crate::markup::{Annotation, burn_redactions_rgba, burn_visible_annotations_rgba};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::peniko::ImageAlphaType;
use hayro::{PixmapSettings, RenderCache, RenderSettings, render};
use image::{ImageBuffer, Rgba};
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;

pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_RASTER_DIM: u32 = 2400;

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
        // Convert RGBA -> BGRA for GPUI RenderImage
        for px in page.rgba.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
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
    let mut bytes = Vec::with_capacity((meta.len().min(max_bytes)) as usize);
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

pub fn decode_raster_image(bytes: &[u8]) -> Result<RasterPage, String> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("image format guess failed: {e}"))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let img = reader
        .decode()
        .map_err(|e| format!("image decode failed: {e}"))?;
    let resized = if img.width() > MAX_RASTER_DIM || img.height() > MAX_RASTER_DIM {
        img.thumbnail(MAX_RASTER_DIM, MAX_RASTER_DIM)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    Ok(RasterPage {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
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
}
