// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

mod ui;

use crate::ui::PreviewView;
use gpui::{AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use gpui_renku::RenkuPlatform;
use renku_kit::HaikuTheme;
use renku_preview::document::{ExportFormat, ImageAdjustments};
use renku_preview::i18n::{APP_SIGNATURE, Catalog};
use renku_preview::open_dialog::merge_open_paths;
use renku_preview::render::{decode_raster_image, read_regular_bounded, render_pdf_page};
use std::cell::RefCell;
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;

fn print_help() {
    println!("RenkuPreview — Apercu-class PDF & Image Viewer for RenkuOS");
    println!();
    println!("Usage: renku-preview [options] [files...]");
    println!("  --export <out.(png|jpg|webp)>  Headlessly render/export first input file");
    println!("  --rotate <0|90|180|270>        Rotation angle for --export");
    println!("  --page <N>                     1-based PDF page index for --export (default: 1)");
    println!("  --dark / --light               Force Dark or Light theme");
    println!("  --locale <locale>              Override locale");
    println!("  -h, --help                     Show this help message");
}

fn export_format_from_path(path: &std::path::Path) -> Result<ExportFormat, String> {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => Ok(ExportFormat::Png),
        Some("jpg" | "jpeg") => Ok(ExportFormat::Jpeg),
        Some("webp") => Ok(ExportFormat::Webp),
        other => Err(format!("unsupported export extension {other:?}")),
    }
}

fn main() -> ExitCode {
    let mut files = Vec::new();
    let mut force_dark: Option<bool> = None;
    let mut locale_override: Option<String> = None;
    let mut export_out: Option<PathBuf> = None;
    let mut rotate_deg: u16 = 0;
    let mut page_num: usize = 1;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return ExitCode::SUCCESS;
            }
            "--dark" => force_dark = Some(true),
            "--light" => force_dark = Some(false),
            "--locale" => locale_override = args.next(),
            "--export" => match args.next() {
                Some(p) => export_out = Some(PathBuf::from(p)),
                None => {
                    eprintln!("Error: --export requires an output path");
                    return ExitCode::FAILURE;
                }
            },
            "--rotate" => match args.next().and_then(|v| v.parse::<u16>().ok()) {
                Some(deg @ (0 | 90 | 180 | 270)) => rotate_deg = deg,
                _ => {
                    eprintln!("Error: --rotate must be 0, 90, 180, or 270");
                    return ExitCode::FAILURE;
                }
            },
            "--page" => match args.next().and_then(|v| v.parse::<usize>().ok()) {
                Some(n) if n >= 1 => page_num = n,
                _ => {
                    eprintln!("Error: --page must be >= 1");
                    return ExitCode::FAILURE;
                }
            },
            other if !other.starts_with('-') => files.push(PathBuf::from(other)),
            _ => {}
        }
    }

    if let Some(out_path) = export_out {
        let Some(input) = files.first() else {
            eprintln!("[ERROR] --export requires an input file");
            return ExitCode::FAILURE;
        };
        let fmt = match export_format_from_path(&out_path) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("[ERROR] {e}");
                return ExitCode::FAILURE;
            }
        };
        let raw = match read_regular_bounded(input, 128 * 1024 * 1024) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("[ERROR] read failed: {e}");
                return ExitCode::FAILURE;
            }
        };
        let is_pdf = raw.starts_with(b"%PDF-")
            || input
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
        let page = if is_pdf {
            match render_pdf_page(Arc::new(raw), page_num - 1, 2048) {
                Some(p) => p,
                None => {
                    eprintln!("[ERROR] failed rendering PDF page {page_num}");
                    return ExitCode::FAILURE;
                }
            }
        } else {
            match decode_raster_image(&raw) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("[ERROR] image decode failed: {e}");
                    return ExitCode::FAILURE;
                }
            }
        };
        if let Err(e) = page.export_to_file(
            &out_path,
            fmt,
            &ImageAdjustments::default(),
            page_num - 1,
            &[],
            rotate_deg,
        ) {
            eprintln!("[ERROR] export failed: {e}");
            return ExitCode::FAILURE;
        }
        let (out_w, out_h) = if rotate_deg == 90 || rotate_deg == 270 {
            (page.height, page.width)
        } else {
            (page.width, page.height)
        };
        println!(
            "[OK] exported {} ({}x{}, rot={})",
            out_path.display(),
            out_w,
            out_h,
            rotate_deg
        );
        return ExitCode::SUCCESS;
    }

    let catalog = Catalog::load_for_locale(locale_override.as_deref());
    let platform = match RenkuPlatform::new(APP_SIGNATURE) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Failed to initialize RenkuPlatform: {e}");
            return ExitCode::FAILURE;
        }
    };

    type OpenUrlTarget = Rc<RefCell<Option<(gpui::WeakEntity<PreviewView>, gpui::AsyncApp)>>>;
    let platform_for_app = platform.clone();
    let app = Application::with_platform(platform);
    let pending_open_urls: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let open_target: OpenUrlTarget = Rc::new(RefCell::new(None));
    {
        let pending = Rc::clone(&pending_open_urls);
        let target = Rc::clone(&open_target);
        app.on_open_urls(move |urls| {
            if urls.is_empty() {
                return;
            }
            if let Some((weak_view, async_app)) = target.borrow().as_ref().cloned() {
                async_app
                    .spawn(async move |cx| {
                        let _ = weak_view.update(cx, |view, cx| {
                            view.open_incoming_paths(urls, cx);
                        });
                    })
                    .detach();
            } else {
                pending.borrow_mut().extend(urls);
            }
        });
    }
    app.run(move |cx| {
        // Drain any Tracker B_REFS_RECEIVED paths already delivered to
        // BApplication before the window opens.
        let mut startup_refs = platform_for_app.poll_app_open_paths();
        startup_refs.extend(pending_open_urls.borrow_mut().drain(..));
        let initial_files = merge_open_paths(files, startup_refs);
        let mut theme = HaikuTheme::from_system();
        let sys_plain = theme.plain_font_size;
        let sys_bold = theme.bold_font_size;
        if let Some(dark) = force_dark {
            theme = if dark {
                HaikuTheme::dark()
            } else {
                HaikuTheme::light()
            };
            theme.plain_font_size = sys_plain;
            theme.bold_font_size = sys_bold;
        }
        let ui_scale = (theme.plain_font_size / 12.0).clamp(1.0, 2.0);
        let (max_w, max_h) = cx
            .primary_display()
            .map(|d| {
                let sz = d.bounds().size;
                (
                    (f32::from(sz.width) - 48.0).max(520.0),
                    (f32::from(sz.height) - 96.0).max(400.0),
                )
            })
            .unwrap_or((960.0, 660.0));
        let win_w = (1080.0 * ui_scale).round().min(max_w);
        let win_h = (720.0 * ui_scale).round().min(max_h);
        let bounds = Bounds::centered(None, size(px(win_w), px(win_h)), cx);
        let window_title = catalog.tr("Preview").to_string();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(window_title.into()),
                ..Default::default()
            }),
            focus: true,
            show: true,
            ..Default::default()
        };
        let platform_for_view = platform_for_app.clone();
        let target_for_view = Rc::clone(&open_target);
        let pending_for_view = Rc::clone(&pending_open_urls);
        cx.open_window(options, move |window, cx| {
            window.set_rem_size(px(16.0 * ui_scale));
            let view = cx.new(|cx| {
                PreviewView::new(platform_for_view, theme, catalog, initial_files, window, cx)
            });
            let late_refs: Vec<String> = pending_for_view.borrow_mut().drain(..).collect();
            if !late_refs.is_empty() {
                view.update(cx, |v, cx| {
                    v.open_incoming_paths(late_refs, cx);
                });
            }
            *target_for_view.borrow_mut() = Some((view.downgrade(), cx.to_async()));
            view
        })
        .detach();
    });

    ExitCode::SUCCESS
}
