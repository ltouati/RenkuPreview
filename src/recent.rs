// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Maximum number of recent documents tracked and displayed in File -> Open Recent.
pub const MAX_RECENT_DOCS: usize = 10;

/// Maximum settings file size read on startup (64 KiB).
const MAX_RECENT_FILE_BYTES: u64 = 64 * 1024;

/// Maximum UTF-8 characters shown per recent menu item before ellipsis truncation.
const MAX_LABEL_CHARS: usize = 42;

/// Most-recently-used list of up to [`MAX_RECENT_DOCS`] opened document paths,
/// persisted as newline-delimited UTF-8 paths in Haiku/RenkuOS user settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecentDocuments {
    paths: Vec<PathBuf>,
}

impl RecentDocuments {
    pub fn new() -> Self {
        Self { paths: Vec::new() }
    }

    pub fn entries(&self) -> &[PathBuf] {
        &self.paths
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    /// Returns the default platform persistence file path.
    pub fn default_storage_path() -> Option<PathBuf> {
        #[cfg(target_os = "haiku")]
        {
            Some(PathBuf::from(
                "/boot/home/config/settings/RenkuPreview/recent_documents.txt",
            ))
        }
        #[cfg(not(target_os = "haiku"))]
        {
            std::env::var_os("HOME").map(|h| {
                PathBuf::from(h)
                    .join(".config")
                    .join("renku-preview")
                    .join("recent_documents.txt")
            })
        }
    }

    /// Loads recent documents from the default settings path, returning an empty
    /// list if the file does not yet exist or cannot be read.
    pub fn load_default() -> Self {
        Self::default_storage_path()
            .map(|p| Self::load_from_file(&p))
            .unwrap_or_default()
    }

    /// Persists recent documents to the default settings path (best-effort).
    pub fn save_default(&self) {
        if let Some(p) = Self::default_storage_path() {
            let _ = self.save_to_file(&p);
        }
    }

    /// Records a newly opened document at the front (most recent), deduplicating
    /// any prior entry and trimming to [`MAX_RECENT_DOCS`].
    pub fn record(&mut self, path: PathBuf) {
        let normalized = normalize_path(path);
        let Some(s) = normalized.to_str() else {
            return;
        };
        if !is_valid_recent_line(s) {
            return;
        }
        self.paths.retain(|p| p != &normalized);
        self.paths.insert(0, normalized);
        self.paths.truncate(MAX_RECENT_DOCS);
    }

    /// Removes a path (e.g. if the file was deleted on disk).
    pub fn remove(&mut self, path: &Path) -> bool {
        let before = self.paths.len();
        self.paths.retain(|p| p != path);
        self.paths.len() != before
    }

    /// Clears all recent documents.
    pub fn clear(&mut self) {
        self.paths.clear();
    }

    /// Loads up to [`MAX_RECENT_DOCS`] unique valid paths from `file_path`.
    pub fn load_from_file(file_path: &Path) -> Self {
        let Ok(file) = fs::File::open(file_path) else {
            return Self::new();
        };
        let mut raw = String::new();
        if file
            .take(MAX_RECENT_FILE_BYTES)
            .read_to_string(&mut raw)
            .is_err()
        {
            return Self::new();
        }
        let mut out = Self::new();
        for line in raw.lines() {
            let trimmed = line.trim();
            if !is_valid_recent_line(trimmed) {
                continue;
            }
            let p = PathBuf::from(trimmed);
            if !out.paths.contains(&p) {
                out.paths.push(p);
                if out.paths.len() >= MAX_RECENT_DOCS {
                    break;
                }
            }
        }
        out
    }

    /// Atomically writes recent document paths to `file_path`.
    pub fn save_to_file(&self, file_path: &Path) -> Result<(), String> {
        if let Some(parent) = file_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create_dir_all: {e}"))?;
        }
        let mut content = String::new();
        for p in self.paths.iter().take(MAX_RECENT_DOCS) {
            if let Some(s) = p.to_str()
                && is_valid_recent_line(s)
            {
                content.push_str(s);
                content.push('\n');
            }
        }
        let tmp_name = format!(
            ".{}.tmp",
            file_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("recent")
        );
        let tmp_path = file_path.with_file_name(tmp_name);
        {
            let mut f = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&tmp_path)
                .map_err(|e| format!("open temp: {e}"))?;
            f.write_all(content.as_bytes())
                .map_err(|e| format!("write temp: {e}"))?;
            f.sync_all().map_err(|e| format!("sync temp: {e}"))?;
        }
        fs::rename(&tmp_path, file_path).map_err(|e| format!("rename temp: {e}"))
    }

    /// Returns human-friendly menu labels for all recent entries, disambiguating
    /// colliding filenames with their immediate parent directory and safely
    /// truncating overly long labels.
    pub fn display_labels(&self) -> Vec<String> {
        let mut counts = std::collections::HashMap::<String, usize>::new();
        for p in &self.paths {
            let name = file_basename(p);
            *counts.entry(name).or_insert(0) += 1;
        }
        self.paths
            .iter()
            .map(|p| {
                let name = file_basename(p);
                let raw = if counts.get(&name).copied().unwrap_or(0) > 1 {
                    if let Some(parent) = p
                        .parent()
                        .and_then(|par| par.file_name())
                        .and_then(|n| n.to_str())
                        .filter(|s| !s.is_empty())
                    {
                        format!("{parent}/{name}")
                    } else {
                        name
                    }
                } else {
                    name
                };
                truncate_label(&raw, MAX_LABEL_CHARS)
            })
            .collect()
    }
}

fn normalize_path(path: PathBuf) -> PathBuf {
    fs::canonicalize(&path).unwrap_or(path)
}

fn is_valid_recent_line(s: &str) -> bool {
    !s.is_empty() && s.len() <= 4096 && !s.chars().any(|c| c.is_control())
}

fn file_basename(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars || max_chars < 4 {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_deduplicates_mru_and_caps_at_ten_entries() {
        let mut recent = RecentDocuments::new();
        for i in 1..=12 {
            recent.record(PathBuf::from(format!("/docs/file_{i}.pdf")));
        }
        assert_eq!(recent.entries().len(), MAX_RECENT_DOCS);
        assert_eq!(recent.entries()[0], PathBuf::from("/docs/file_12.pdf"));
        assert_eq!(recent.entries()[9], PathBuf::from("/docs/file_3.pdf"));

        // Re-opening an older item promotes it to the front without duplicating
        recent.record(PathBuf::from("/docs/file_5.pdf"));
        assert_eq!(recent.entries().len(), MAX_RECENT_DOCS);
        assert_eq!(recent.entries()[0], PathBuf::from("/docs/file_5.pdf"));
        assert_eq!(
            recent
                .entries()
                .iter()
                .filter(|p| *p == Path::new("/docs/file_5.pdf"))
                .count(),
            1
        );

        assert!(recent.remove(Path::new("/docs/file_5.pdf")));
        assert_eq!(recent.entries().len(), MAX_RECENT_DOCS - 1);
        recent.clear();
        assert!(recent.is_empty());
    }

    #[test]
    fn disambiguates_duplicate_basenames_and_truncates_long_labels() {
        let mut recent = RecentDocuments::new();
        recent.record(PathBuf::from("/work/2025/report.pdf"));
        recent.record(PathBuf::from("/work/2026/report.pdf"));
        recent.record(PathBuf::from(
            "/docs/a_very_long_document_name_that_exceeds_the_forty_two_character_menu_limit.pdf",
        ));

        let labels = recent.display_labels();
        assert_eq!(labels.len(), 3);
        assert_eq!(labels[0].chars().count(), MAX_LABEL_CHARS);
        assert!(labels[0].ends_with('…'));
        assert_eq!(labels[1], "2026/report.pdf");
        assert_eq!(labels[2], "2025/report.pdf");
    }

    #[test]
    fn saves_and_loads_recent_documents_atomically_ignoring_bad_lines() {
        let dir = std::env::temp_dir().join(format!(
            "renku_preview_recent_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let file = dir.join("recent_documents.txt");

        let mut recent = RecentDocuments::new();
        recent.record(PathBuf::from("/a/first.pdf"));
        recent.record(PathBuf::from("/b/second.jpg"));
        recent.record(PathBuf::from("/bad/with\nnewline.pdf")); // rejected
        assert_eq!(recent.entries().len(), 2);

        recent.save_to_file(&file).unwrap();
        let loaded = RecentDocuments::load_from_file(&file);
        assert_eq!(loaded.entries(), recent.entries());

        let _ = fs::remove_dir_all(&dir);
    }
}
