# RenkuPreview

[![CI](https://github.com/ltouati/RenkuPreview/actions/workflows/ci.yml/badge.svg)](https://github.com/ltouati/RenkuPreview/actions/workflows/ci.yml)

View, annotate, organize, and print PDFs and images on RenkuOS in a clean, tabbed desktop window.

![RenkuPreview showing a high-resolution JPEG photo in Light mode](docs/screenshots/preview-image-light.png)

| Multi-Tab PDF & Image Viewer (Light) | Dark Mode & French Localization |
| :---: | :---: |
| ![Multi-tab PDF and image viewing with thumbnail sidebar and toolbar](docs/screenshots/preview-multitab-light.png) | ![Dark mode PDF viewer localized in French](docs/screenshots/preview-pdf-dark-fr.png) |

## What it does

- **Multi-tab PDF & fast image viewing:** Opens PDFs alongside PNG, JPEG, WebP, GIF, and BMP files in automatic tabs, with fast JPEG decoding and crisp downscaling for large photos.
- **Everyday document toolbar:** One-click access to the thumbnail/outline sidebar, previous/next PDF page, zoom (`-`, `+`, `Fit`), rotate, and markup tools.
- **Find text inside PDFs:** Press `Alt+F` to search across pages with a live blinking cursor, match counter, and `Enter` / `Shift+Enter` wraparound navigation.
- **Markup & color adjustments:** Add highlights, underlines, sticky notes, freehand ink, shapes, arrows, redactions, and signatures, or tune Exposure, Contrast, and Saturation live with full Undo/Redo.
- **Organize, export & print:** Reorder or delete PDF pages, rotate or flip images, export finished pages to PNG, JPEG, or WebP, and print natively from `File → Print…`.
- **HiDPI-ready in 5 languages:** Scales cleanly up to 18 pt HiDPI fonts, follows live Light/Dark appearance, stays quiet when idle, and supports English, French, German, Spanish, and Japanese.

## Quick Start

1. **Install** the latest `.hpkg` from [GitHub Releases](https://github.com/ltouati/RenkuPreview/releases):
   ```bash
   pkgman install -y renku_preview-<version>-1-x86_64.hpkg
   ```
2. **Open any PDF or image** from Tracker (registered as a preferred viewer on install), launch **Deskbar → Applications → Preview**, or run `renku-preview <file...>` from Terminal.

### Keyboard Shortcuts

All `Alt+` shortcuts also accept `Ctrl` or `Cmd`.

| Shortcut | Action |
| :--- | :--- |
| `Alt+O` | Open file(s)… |
| `Alt+W` | Close current tab |
| `Alt+F` | Find text in PDF (`Enter` / `Shift+Enter` for next / previous match) |
| `Alt+B` | Toggle Thumbnails / Outline sidebar |
| `Left` / `Right` or `PageUp` / `PageDown` | Previous / next page |
| `Alt++` / `Alt+-` / `Alt+0` | Zoom in / zoom out / actual size |
| `Alt+L` / `Alt+R` | Rotate left / rotate right |
| `Alt+Z` / `Shift+Alt+Z` | Undo / redo |
| `Alt+P` | Print… |
| `Alt+Q` | Quit |

<details>
<summary><strong>Command-Line Options</strong></summary>

The package installs `/boot/system/apps/Preview` with CLI symlink `/boot/system/bin/renku-preview`.

```bash
renku-preview [options] [files...]
```

| Option | Description |
| :--- | :--- |
| `--export <out.(png\|jpg\|webp)>` | Headlessly render and export the first input file |
| `--rotate <0\|90\|180\|270>` | Rotation angle for `--export` |
| `--page <N>` | 1-based PDF page index for `--export` (default: `1`) |
| `--dark` / `--light` | Force Dark or Light theme |
| `--locale <locale>` | Override UI locale (e.g. `fr`, `de`, `es`, `ja`) |
| `-h`, `--help` | Show help message |

</details>

<details>
<summary><strong>Building from Source</strong></summary>

```bash
# Host unit tests & Clippy
cargo test --locked --target x86_64-unknown-linux-gnu
cargo clippy --locked --target x86_64-unknown-linux-gnu --all-targets -- -D warnings

# Cross-compile for RenkuOS x86_64
HAIKU_SYSROOT=/path/to/cross-tools-x86_64/sysroot \
  cargo build --locked -Z build-std=std,panic_unwind --release --target x86_64-unknown-haiku

# Package .hpkg archive
VERSION=0.1.0 bash scripts/build-hpkg.sh
```

CI runs [tests/e2e/run-e2e.sh](tests/e2e/run-e2e.sh) inside a live RenkuOS `x86_64` QEMU image before publishing releases.

</details>

<details>
<summary><strong>Architecture & Privacy/Security</strong></summary>

- **Pure Rust UI & rendering:** Written with `#![forbid(unsafe_code)]` on GPUI (`renku-gpui`), `renku-kit` fast JPEG/SIMD image decoding (with atlas dimension capping for Retina/HiDPI images), and `hayro` for pure-Rust PDF rendering.
- **Event-driven idle:** Incoming Tracker/CLI file opens use `Application::on_open_urls` and window-activation drains with low-frequency idle backoff instead of tight polling.
- **Hardened local state:** Recent documents (10-item MRU) are stored privately in `/boot/home/config/settings/RenkuPreview/recent_documents.txt` using `O_NOFOLLOW`, path-traversal rejection, and atomic `0600` writes. No network access or telemetry.
- **Key modules:** `src/main.rs` (CLI & `--export`), `src/ui.rs` (menu bar, toolbar, tabs, sidebar, Find, color adjustments), `src/document.rs` (history & page edits), `src/render.rs` (PDF/raster decode & export), `src/markup.rs` (canonical-coordinate annotations & opaque redaction burn-in), `src/recent.rs`, `src/open_dialog.rs`, and `data/catalogs/*.catkeys`.

</details>

## License

MIT — see [LICENSE](LICENSE).
