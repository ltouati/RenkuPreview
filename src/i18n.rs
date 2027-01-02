// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::render::read_regular_bounded;
use renku_kit::{detect_system_locale, format_localized_single_pass};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const APP_SIGNATURE: &str = "application/x-vnd.RenkuOS-Preview";
pub const SUPPORTED_LOCALES: [&str; 5] = ["en", "fr", "de", "es", "ja"];

const EMBEDDED_EN: &str = include_str!("../data/catalogs/en.catkeys");
const EMBEDDED_FR: &str = include_str!("../data/catalogs/fr.catkeys");
const EMBEDDED_DE: &str = include_str!("../data/catalogs/de.catkeys");
const EMBEDDED_ES: &str = include_str!("../data/catalogs/es.catkeys");
const EMBEDDED_JA: &str = include_str!("../data/catalogs/ja.catkeys");

#[derive(Debug, Clone)]
pub struct Catalog {
    lang: String,
    entries: HashMap<String, String>,
}

impl Default for Catalog {
    fn default() -> Self {
        Self::embedded("en")
    }
}

impl Catalog {
    /// Loads the embedded `.catkeys` catalog for the detected system locale
    /// (resolved via `renku_kit::detect_system_locale`) and overlays any
    /// installed on-disk catalog entries from `/boot/system/data/locale/catalogs`.
    pub fn load_for_locale(locale: Option<&str>) -> Self {
        let system_dir = PathBuf::from(format!("/boot/system/data/locale/catalogs/{APP_SIGNATURE}"));
        Self::load_with_overlay(locale, Some(&system_dir))
    }

    /// Loads the embedded catalog for `locale` and overlays `{overlay_dir}/{lang}.catkeys`
    /// if present on disk.
    pub fn load_with_overlay(locale: Option<&str>, overlay_dir: Option<&Path>) -> Self {
        let detected = detect_system_locale(locale);
        let lang = supported_lang(&detected);
        let mut catalog = Self::embedded(lang);
        if let Some(dir) = overlay_dir {
            let path = dir.join(format!("{lang}.catkeys"));
            if let Ok(raw) = read_regular_bounded(&path, 256 * 1024) {
                catalog.merge_from_str(&String::from_utf8_lossy(&raw));
            }
        }
        catalog
    }

    /// Returns the embedded catalog for a supported locale code (`en`, `fr`, `de`, `es`, `ja`),
    /// falling back to `en`.
    pub fn embedded(lang: &str) -> Self {
        let normalized = supported_lang(lang);
        let mut catalog = Self::parse(embedded_catkeys(normalized));
        catalog.lang = normalized.to_string();
        catalog
    }

    pub fn parse(content: &str) -> Self {
        let mut catalog = Self {
            lang: "en".to_string(),
            entries: HashMap::new(),
        };
        catalog.merge_from_str(content);
        catalog
    }

    fn merge_from_str(&mut self, content: &str) {
        for line in content.lines().skip(1) {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() == 4 {
                self.entries
                    .insert(parts[0].to_string(), parts[3].to_string());
            }
        }
    }

    pub fn lang(&self) -> &str {
        &self.lang
    }

    pub fn tr<'a>(&'a self, key: &'a str) -> &'a str {
        self.entries.get(key).map(String::as_str).unwrap_or(key)
    }

    /// Translates `key` and performs single-pass placeholder substitution via
    /// `renku_kit::format_localized_single_pass` so substituted values are never
    /// re-scanned for later placeholder tokens.
    pub fn tr_fmt(&self, key: &str, pairs: &[(&str, &str)]) -> String {
        format_localized_single_pass(self.tr(key), pairs)
    }
}

fn supported_lang(raw: &str) -> &'static str {
    match raw {
        "fr" => "fr",
        "de" => "de",
        "es" => "es",
        "ja" => "ja",
        _ => "en",
    }
}

fn embedded_catkeys(lang: &str) -> &'static str {
    match lang {
        "fr" => EMBEDDED_FR,
        "de" => EMBEDDED_DE,
        "es" => EMBEDDED_ES,
        "ja" => EMBEDDED_JA,
        _ => EMBEDDED_EN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markup::AnnotationKind;
    use std::collections::BTreeSet;

    #[test]
    fn all_five_embedded_catalogs_share_identical_keys_and_cover_annotations() {
        let en = Catalog::embedded("en");
        let en_keys: BTreeSet<&String> = en.entries.keys().collect();
        assert!(
            en_keys.len() >= 90,
            "expected comprehensive catalog, got {} keys",
            en_keys.len()
        );

        for lang in SUPPORTED_LOCALES {
            let cat = Catalog::embedded(lang);
            assert_eq!(cat.lang(), lang);
            let keys: BTreeSet<&String> = cat.entries.keys().collect();
            assert_eq!(
                keys, en_keys,
                "locale {lang}.catkeys keys drifted from en.catkeys"
            );
            for (k, v) in &cat.entries {
                assert!(
                    !v.trim().is_empty(),
                    "locale {lang}.catkeys has empty translation for {k:?}"
                );
            }
            for kind in [
                AnnotationKind::Highlight,
                AnnotationKind::Underline,
                AnnotationKind::Strikethrough,
                AnnotationKind::StickyNote,
                AnnotationKind::FreehandPen,
                AnnotationKind::Rectangle,
                AnnotationKind::Arrow,
                AnnotationKind::Callout,
                AnnotationKind::Redact,
                AnnotationKind::Signature,
            ] {
                assert!(
                    cat.entries.contains_key(kind.label()),
                    "locale {lang} missing AnnotationKind label {:?}",
                    kind.label()
                );
            }
        }
    }

    #[test]
    fn detect_system_locale_and_single_pass_formatting_work_across_all_five_locales() {
        let cases = [
            ("en_US.UTF-8", "en", "Preview", "0 matches"),
            ("fr_FR.UTF-8", "fr", "Aperçu", "0 résultat"),
            ("de-DE", "de", "Vorschau", "0 Treffer"),
            ("es_ES@euro", "es", "Vista previa", "0 coincidencias"),
            ("ja_JP.UTF-8", "ja", "プレビュー", "一致なし"),
            ("../../etc/passwd", "en", "Preview", "0 matches"),
            ("zz_ZZ", "en", "Preview", "0 matches"),
        ];
        for (input, expected_lang, expected_title, expected_zero) in cases {
            let cat = Catalog::load_with_overlay(Some(input), None);
            assert_eq!(cat.lang(), expected_lang, "input={input}");
            assert_eq!(cat.tr("Preview"), expected_title, "input={input}");
            assert_eq!(cat.tr("0 matches"), expected_zero, "input={input}");
        }

        // Single-pass formatting must never re-expand placeholders inside values
        let fr = Catalog::load_with_overlay(Some("fr_FR"), None);
        let status = fr.tr_fmt(
            "Page {page} of {total}  •  Zoom {zoom}%  •  Rotation {rotation}°",
            &[
                ("{page}", "2"),
                ("{total}", "10"),
                ("{zoom}", "125"),
                ("{rotation}", "90"),
            ],
        );
        assert_eq!(status, "Page 2 sur 10  •  Zoom 125%  •  Rotation 90°");

        let safe_title = fr.tr_fmt(
            "{title} — Preview",
            &[("{title}", "Draft {total}.pdf"), ("{total}", "INJECTED")],
        );
        assert_eq!(safe_title, "Draft {total}.pdf — Aperçu");
    }

    #[test]
    fn disk_overlay_overrides_embedded_keys_without_dropping_other_entries() {
        let dir = std::env::temp_dir().join(format!(
            "renku_preview_i18n_overlay_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let overlay = dir.join("fr.catkeys");
        std::fs::write(
            &overlay,
            "1\tfr\tapplication/x-vnd.RenkuOS-Preview\t0\nPreview\tPreview\t\tAperçu personnalisé\n",
        )
        .unwrap();

        let cat = Catalog::load_with_overlay(Some("fr_FR.UTF-8"), Some(&dir));
        assert_eq!(cat.lang(), "fr");
        assert_eq!(cat.tr("Preview"), "Aperçu personnalisé");
        assert_eq!(cat.tr("Sidebar"), "Barre latérale");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
