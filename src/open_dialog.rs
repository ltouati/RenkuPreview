// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use renku_kit::user_home_dir;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const FILEPANEL_BIN: &str = "/boot/system/bin/filepanel";
const MAX_OPEN_FILES: usize = 16;
const MAX_DIALOG_OUTPUT_BYTES: usize = 64 * 1024;

/// Supported PDF and raster image extensions for RenkuPreview.
pub fn is_supported_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "pdf" | "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp"
    )
}

/// Parse newline-separated file paths returned by Haiku's `/boot/system/bin/filepanel`.
pub fn parse_filepanel_output(raw: &[u8]) -> Vec<PathBuf> {
    let capped = &raw[..raw.len().min(MAX_DIALOG_OUTPUT_BYTES)];
    let text = String::from_utf8_lossy(capped);
    let mut paths = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_end_matches('\r').trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            continue;
        }
        paths.push(PathBuf::from(trimmed));
        if paths.len() >= MAX_OPEN_FILES {
            break;
        }
    }
    paths
}

/// Open Haiku's native `BFilePanel` so the user can choose one or more PDF or image files.
///
/// Returns `Ok(vec![])` if the user cancelled the dialog.
pub fn show_native_open_dialog() -> Result<Vec<PathBuf>, String> {
    show_native_open_dialog_with_title("Open PDF or Image")
}

/// Open Haiku's native `BFilePanel` with a localized window title.
///
/// Returns `Ok(vec![])` if the user cancelled the dialog.
pub fn show_native_open_dialog_with_title(title: &str) -> Result<Vec<PathBuf>, String> {
    let bin = Path::new(FILEPANEL_BIN);
    if !bin.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err("The system file picker is unavailable".into());
    }
    let safe_title: String = title
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    let trimmed_title = safe_title.trim();
    let panel_title = if trimmed_title.is_empty() || trimmed_title.starts_with('-') {
        "Open PDF or Image"
    } else {
        trimmed_title
    };
    let mut cmd = Command::new(bin);
    cmd.arg("-l")
        .arg("-k")
        .arg("f")
        .arg("-t")
        .arg(panel_title)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let home = user_home_dir("/boot/home");
    if home.is_dir() {
        cmd.arg("-d").arg(&home);
    }

    let mut child = cmd
        .spawn()
        .map_err(|_| "Could not open the file picker".to_string())?;
    let mut buf = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let _ = stdout
            .take((MAX_DIALOG_OUTPUT_BYTES as u64).saturating_add(1))
            .read_to_end(&mut buf);
    }
    let status = child
        .wait()
        .map_err(|_| "Could not complete file selection".to_string())?;
    if !status.success() && status.code() != Some(1) {
        return Err("Could not open the file picker".into());
    }
    Ok(parse_filepanel_output(&buf))
}

/// Open Haiku's native Save `BFilePanel`.
/// Returns `Ok(None)` if cancelled.
pub fn show_native_save_dialog(
    title: &str,
    default_name: &str,
) -> Result<Option<PathBuf>, String> {
    let bin = Path::new(FILEPANEL_BIN);
    if !bin.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err("The system save dialog is unavailable".into());
    }
    let safe_title: String = title
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    let trimmed_title = safe_title.trim();
    let panel_title = if trimmed_title.is_empty() || trimmed_title.starts_with('-') {
        "Export"
    } else {
        trimmed_title
    };
    let safe_name_raw: String = default_name
        .chars()
        .filter(|c| !c.is_control() && *c != '/' && *c != '\\')
        .take(128)
        .collect();
    let trimmed_name = safe_name_raw.trim();
    let panel_name = if trimmed_name.is_empty()
        || trimmed_name.starts_with('-')
        || trimmed_name == "."
        || trimmed_name == ".."
    {
        "export.png"
    } else {
        trimmed_name
    };
    let mut cmd = Command::new(bin);
    cmd.arg("-s")
        .arg("-t")
        .arg(panel_title)
        .arg("-n")
        .arg(panel_name)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let home = user_home_dir("/boot/home");
    let desktop = home.join("Desktop");
    if desktop.is_dir() {
        cmd.arg("-d").arg(&desktop);
    } else if home.is_dir() {
        cmd.arg("-d").arg(&home);
    }

    let mut child = cmd
        .spawn()
        .map_err(|_| "Could not open the save dialog".to_string())?;
    let mut buf = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let _ = stdout
            .take((MAX_DIALOG_OUTPUT_BYTES as u64).saturating_add(1))
            .read_to_end(&mut buf);
    }
    let status = child
        .wait()
        .map_err(|_| "Could not complete saving".to_string())?;
    if !status.success() && status.code() != Some(1) {
        return Err("Could not open the save dialog".into());
    }
    Ok(parse_filepanel_output(&buf).into_iter().next())
}

/// Merge CLI file paths with document paths delivered asynchronously via Haiku
/// `BApplication::RefsReceived` (Tracker double-click / `/bin/open`) or
/// drag-and-drop, preserving order while skipping empty/NUL strings and
/// deduplicating identical paths.
pub fn merge_open_paths(cli_files: Vec<PathBuf>, ref_paths: Vec<String>) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(cli_files.len() + ref_paths.len());
    for path in cli_files {
        if !path.as_os_str().is_empty() && !out.contains(&path) {
            out.push(path);
        }
    }
    for raw in ref_paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            continue;
        }
        let path = PathBuf::from(trimmed);
        if !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

/// Returns `true` only when Preview should automatically present the native
/// Open File dialog after the startup grace period: no document tab is open,
/// no dialog is already open, and no Tracker `B_REFS_RECEIVED` / dropped file
/// path is waiting to be opened.
pub fn should_auto_open_file_dialog(
    open_tab_count: usize,
    dialog_already_open: bool,
    pending_ref_paths: &[String],
) -> bool {
    open_tab_count == 0
        && !dialog_already_open
        && !pending_ref_paths
            .iter()
            .any(|p| !p.trim().is_empty() && !p.contains('\0'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multi_file_and_cancel_output() {
        assert!(parse_filepanel_output(b"").is_empty());
        assert!(parse_filepanel_output(b"\n\r\n").is_empty());

        let out = b"/boot/home/doc.pdf\n/boot/home/photo.PNG\r\n/bad\0path.png\n";
        let paths = parse_filepanel_output(out);
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/boot/home/doc.pdf"),
                PathBuf::from("/boot/home/photo.PNG"),
            ]
        );
    }

    #[test]
    fn caps_selected_file_count() {
        let mut raw = String::new();
        for i in 0..32 {
            raw.push_str(&format!("/boot/home/img_{i}.png\n"));
        }
        let paths = parse_filepanel_output(raw.as_bytes());
        assert_eq!(paths.len(), MAX_OPEN_FILES);
    }

    #[test]
    fn recognizes_supported_pdf_and_image_extensions() {
        assert!(is_supported_extension(Path::new("/tmp/a.pdf")));
        assert!(is_supported_extension(Path::new("/tmp/a.JPG")));
        assert!(is_supported_extension(Path::new("/tmp/a.webp")));
        assert!(!is_supported_extension(Path::new("/tmp/a.txt")));
        assert!(!is_supported_extension(Path::new("/tmp/noext")));
    }

    #[test]
    fn merges_cli_and_tracker_refs_without_duplicates_or_invalid_entries() {
        let merged = merge_open_paths(
            vec![PathBuf::from("/boot/home/a.pdf")],
            vec![
                "".to_string(),
                "/boot/home/a.pdf".to_string(),
                "/boot/home/b.pdf".to_string(),
                "/bad\0path.pdf".to_string(),
                "/boot/home/b.pdf".to_string(),
            ],
        );
        assert_eq!(
            merged,
            vec![
                PathBuf::from("/boot/home/a.pdf"),
                PathBuf::from("/boot/home/b.pdf"),
            ]
        );
    }

    #[test]
    fn suppresses_startup_open_dialog_when_tracker_ref_or_tab_is_present() {
        // Launched from Deskbar with no files and no refs -> show open dialog.
        assert!(should_auto_open_file_dialog(0, false, &[]));
        // Dialog already open -> never spawn a second dialog.
        assert!(!should_auto_open_file_dialog(0, true, &[]));
        // Document already loaded (via CLI or earlier B_REFS_RECEIVED) -> never show dialog.
        assert!(!should_auto_open_file_dialog(1, false, &[]));
        // Tracker B_REFS_RECEIVED arrived during startup grace delay -> suppress dialog!
        assert!(!should_auto_open_file_dialog(
            0,
            false,
            &["/boot/home/Desktop/manual.pdf".to_string()],
        ));
        // Empty/NUL junk refs do not suppress dialog.
        assert!(should_auto_open_file_dialog(
            0,
            false,
            &["".to_string(), "bad\0path".to_string()],
        ));
    }

    #[test]
    fn rdef_does_not_set_b_argv_only_so_tracker_refs_received_is_delivered() {
        let rdef = include_str!("../packaging/RenkuPreview.rdef");
        assert!(
            !rdef.contains("B_ARGV_ONLY"),
            "RenkuPreview.rdef must NOT set B_ARGV_ONLY: Haiku BRoster drops Tracker's B_REFS_RECEIVED when B_ARGV_ONLY is set!"
        );
        assert!(
            rdef.contains("B_SINGLE_LAUNCH"),
            "RenkuPreview.rdef should use B_SINGLE_LAUNCH so double-clicking a second PDF opens a tab in the running Preview"
        );
    }

    #[test]
    fn unavailable_dialog_errors_use_plain_language_without_raw_paths() {
        if !Path::new(FILEPANEL_BIN).exists() {
            let open_err = show_native_open_dialog_with_title("Open PDF or Image").unwrap_err();
            assert!(!open_err.contains("/boot/system/bin/filepanel"), "got: {open_err}");
            assert_eq!(open_err, "The system file picker is unavailable");

            let save_err = show_native_save_dialog("Export", "out.png").unwrap_err();
            assert!(!save_err.contains("/boot/system/bin/filepanel"), "got: {save_err}");
            assert_eq!(save_err, "The system save dialog is unavailable");
        }
    }
}
