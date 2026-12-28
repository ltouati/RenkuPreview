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

/// Open Haiku's native `BFilePanel` via `/boot/system/bin/filepanel` so the user
/// can choose one or more PDF or image files.
///
/// Returns `Ok(vec![])` if the user cancelled the dialog.
pub fn show_native_open_dialog() -> Result<Vec<PathBuf>, String> {
    let bin = Path::new(FILEPANEL_BIN);
    if !bin.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err("Native file panel (/boot/system/bin/filepanel) is unavailable".into());
    }
    let mut cmd = Command::new(bin);
    cmd.arg("-l")
        .arg("-k")
        .arg("f")
        .arg("-t")
        .arg("Open PDF or Image")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let home = user_home_dir("/boot/home");
    if home.is_dir() {
        cmd.arg("-d").arg(&home);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to launch file panel: {e}"))?;
    let mut buf = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let _ = stdout
            .take((MAX_DIALOG_OUTPUT_BYTES as u64).saturating_add(1))
            .read_to_end(&mut buf);
    }
    let status = child
        .wait()
        .map_err(|e| format!("Failed waiting for file panel: {e}"))?;
    if !status.success() && status.code() != Some(1) {
        return Err(format!("File panel exited with status {status}"));
    }
    Ok(parse_filepanel_output(&buf))
}

/// Open Haiku's native Save `BFilePanel` via `/boot/system/bin/filepanel -s`.
/// Returns `Ok(None)` if cancelled.
pub fn show_native_save_dialog(
    title: &str,
    default_name: &str,
) -> Result<Option<PathBuf>, String> {
    let bin = Path::new(FILEPANEL_BIN);
    if !bin.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err("Native file panel (/boot/system/bin/filepanel) is unavailable".into());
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
        .map_err(|e| format!("Failed to launch save panel: {e}"))?;
    let mut buf = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let _ = stdout
            .take((MAX_DIALOG_OUTPUT_BYTES as u64).saturating_add(1))
            .read_to_end(&mut buf);
    }
    let status = child
        .wait()
        .map_err(|e| format!("Failed waiting for save panel: {e}"))?;
    if !status.success() && status.code() != Some(1) {
        return Err(format!("Save panel exited with status {status}"));
    }
    Ok(parse_filepanel_output(&buf).into_iter().next())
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
}
