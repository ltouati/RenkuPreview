// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

mod ui;

use crate::ui::PreviewView;
use gpui::{AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use gpui_renku::RenkuPlatform;
use renku_kit::HaikuTheme;
use renku_preview::i18n::{APP_SIGNATURE, Catalog};
use std::path::PathBuf;
use std::process::ExitCode;

fn print_help() {
    println!("RenkuPreview — Apercu-class PDF & Image Viewer for RenkuOS");
    println!();
    println!("Usage: renku-preview [options] [files...]");
    println!("  --demo                Open built-in multi-page PDF & image demo tabs");
    println!("  --dark / --light      Force Dark or Light theme");
    println!("  --locale <locale>     Override locale");
    println!("  -h, --help            Show this help message");
}

fn main() -> ExitCode {
    let mut files = Vec::new();
    let mut demo_mode = false;
    let mut force_dark: Option<bool> = None;
    let mut locale_override: Option<String> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return ExitCode::SUCCESS;
            }
            "--demo" => demo_mode = true,
            "--dark" => force_dark = Some(true),
            "--light" => force_dark = Some(false),
            "--locale" => locale_override = args.next(),
            other if !other.starts_with('-') => files.push(PathBuf::from(other)),
            _ => {}
        }
    }

    let catalog = Catalog::load_for_locale(locale_override.as_deref());
    let platform = match RenkuPlatform::new(APP_SIGNATURE) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Failed to initialize RenkuPlatform: {e}");
            return ExitCode::FAILURE;
        }
    };

    Application::with_platform(platform).run(move |cx| {
        let mut theme = HaikuTheme::from_system();
        if let Some(dark) = force_dark {
            theme = if dark {
                HaikuTheme::dark()
            } else {
                HaikuTheme::light()
            };
        }
        let bounds = Bounds::centered(None, size(px(1120.0), px(740.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("RenkuPreview".into()),
                ..Default::default()
            }),
            focus: true,
            show: true,
            ..Default::default()
        };
        cx.open_window(options, move |window, cx| {
            cx.new(|cx| PreviewView::new(theme, catalog, files, demo_mode, window, cx))
        })
        .detach();
    });

    ExitCode::SUCCESS
}
