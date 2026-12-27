// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::document::{ExportFormat, ImageAdjustments};
use crate::markup::{Annotation, burn_redactions_rgba};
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

    /// Convert RGBA8 into a GPUI `RenderImage` (BGRA8 frame) after applying
    /// adjustments, burning in redactions, and applying page rotation.
    pub fn to_gpui_image(
        &self,
        adjustments: &ImageAdjustments,
        page_source_index: usize,
        annotations: &[Annotation],
        rotation_deg: u16,
    ) -> Option<Arc<gpui::RenderImage>> {
        let mut rgba = self.rgba.clone();
        adjustments.apply_rgba(&mut rgba);
        burn_redactions_rgba(&mut rgba, self.width, self.height, page_source_index, annotations);
        let mut page = Self {
            width: self.width,
            height: self.height,
            rgba,
        };
        if rotation_deg % 360 != 0 {
            page = page.rotated(rotation_deg);
        }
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
        let mut rgba = self.rgba.clone();
        adjustments.apply_rgba(&mut rgba);
        burn_redactions_rgba(&mut rgba, self.width, self.height, page_source_index, annotations);
        let mut page = Self {
            width: self.width,
            height: self.height,
            rgba,
        };
        if rotation_deg % 360 != 0 {
            page = page.rotated(rotation_deg);
        }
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

/// Render a PDF page using pure-Rust `hayro` with strict dimension bounds.
pub fn render_pdf_page(pdf_bytes: Arc<Vec<u8>>, page_idx: usize, max_dim: u32) -> Option<RasterPage> {
    let capped = max_dim.clamp(64, MAX_RASTER_DIM);
    catch_unwind(AssertUnwindSafe(move || {
        let pdf = Pdf::new(pdf_bytes).ok()?;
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

/// Generate a crisp high-contrast synthetic document page for `--demo` mode so
/// RenkuPreview showcases multi-page thumbnails, markup, and zoom cleanly.
pub fn generate_demo_page(page_num: usize, width: u32, height: u32) -> RasterPage {
    let width = width.clamp(64, MAX_RASTER_DIM);
    let height = height.clamp(64, MAX_RASTER_DIM);
    let mut rgba = vec![252u8; (width as usize) * (height as usize) * 4];
    let accent = match page_num % 3 {
        0 => [47u8, 124, 246],
        1 => [46, 158, 91],
        _ => [217, 130, 24],
    };

    let fill_rect = |buf: &mut [u8], x0: u32, y0: u32, w: u32, h: u32, col: [u8; 3]| {
        for y in y0..y0.saturating_add(h).min(height) {
            for x in x0..x0.saturating_add(w).min(width) {
                let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
                buf[idx] = col[0];
                buf[idx + 1] = col[1];
                buf[idx + 2] = col[2];
                buf[idx + 3] = 255;
            }
        }
    };

    // Header accent bar
    fill_rect(&mut rgba, 0, 0, width, height / 14, accent);
    // Title block
    fill_rect(&mut rgba, width / 12, height / 9, (width * 2) / 3, height / 36, [34, 38, 46]);
    fill_rect(&mut rgba, width / 12, height / 6, width / 2, height / 52, [110, 118, 130]);

    // Simulated crisp body text lines
    let mut y = height / 4;
    for line in 0..14 {
        let w = if line % 5 == 4 {
            (width * 5) / 10
        } else {
            (width * 10) / 12
        };
        fill_rect(&mut rgba, width / 12, y, w, (height / 85).max(3), [72, 78, 88]);
        y += height / 28;
        if line == 4 {
            // Embedded chart/figure block
            fill_rect(&mut rgba, width / 12, y, (width * 10) / 12, height / 6, [236, 241, 248]);
            for bar in 0..6 {
                let bh = ((height / 8) * (bar + 2)) / 7;
                let bx = width / 8 + bar * (width / 8);
                let by = y + height / 6 - bh - 8;
                fill_rect(&mut rgba, bx, by, width / 14, bh, accent);
            }
            y += height / 6 + height / 24;
        }
    }

    RasterPage { width, height, rgba }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_page_generates_and_exports_png() {
        let page = generate_demo_page(0, 320, 420);
        assert_eq!(page.rgba.len(), 320 * 420 * 4);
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
        let _ = std::fs::remove_dir_all(&dir);
    }
}
