# RenkuPreview (`Preview`)

[![CI](https://github.com/ltouati/RenkuPreview/actions/workflows/ci.yml/badge.svg)](https://github.com/ltouati/RenkuPreview/actions/workflows/ci.yml)

Native **Aperçu-class PDF & image viewer** for **RenkuOS** built in pure Rust (`#![forbid(unsafe_code)]`) on **GPUI** (`renku-gpui`) and **hayro**.

Designed with authentic Haiku menu-bar ergonomics, smooth animated rotations, non-destructive markup and page organization, native Haiku printing, and 5-locale `.catkeys` localization.

## Screenshots

| Multi-tab Light (PDF + JPEG + WebP) | Dark Mode + French Locale |
| :---: | :---: |
| [![Multi-tab Light](https://raw.githubusercontent.com/ltouati/RenkuPreview/e2e-screenshots/screenshots/preview_multitab_light.png)](https://github.com/ltouati/RenkuPreview/blob/e2e-screenshots/screenshots/preview_multitab_light.png) | [![Dark French PDF](https://raw.githubusercontent.com/ltouati/RenkuPreview/e2e-screenshots/screenshots/preview_pdf_dark_fr.png)](https://github.com/ltouati/RenkuPreview/blob/e2e-screenshots/screenshots/preview_pdf_dark_fr.png) |

## Features

- **Multi-Format Viewing:** Pure-Rust PDF rendering via `hayro` alongside raster image support for **PNG, JPEG, WebP, GIF, and BMP**, with MIME preferred-app registration on install.
- **Tabbed Multi-Document Workflow & Recent Documents:** Open multiple documents in tabs (tab bar appears automatically for 2+ documents) and reopen the last 10 documents from `File → Open Recent ▸` (persisted privately in `/boot/home/config/settings/RenkuPreview/recent_documents.txt`).
- **Page Navigation & Organization:** Collapsible sidebar with **Thumbnails** and **Outline** views, **Single Page** / **Two Pages** layout modes, zoom controls, page search (`Find…`), and PDF page reordering (`Move Page Up`, `Move Page Down`, `Delete Page`) with full **Undo / Redo**.
- **Animated Transforms & Image Adjustments:** Smooth animated 90° left/right rotation, horizontal/vertical flips, and live **Adjust Color** controls (**Exposure**, **Contrast**, **Saturation**, and **Reset**).
- **Markup & Redaction Toolbar:** Annotate pages in canonical source coordinates with **Highlight**, **Underline**, **Sticky Note**, **Freehand Pen**, **Rectangle**, **Arrow**, **Redact**, and **Signature** tools — burned cleanly into exported images across all orientations.
- **Export & Native Printing:** Export any image or PDF page (with rotation, adjustments, and markup applied) to **PNG, JPEG, or WebP** from the GUI or headless CLI; print directly via Haiku's native `BPrintJob` (`File → Page Setup…` and `File → Print…`).
- **Native Haiku Look & 5 Locales:** Follows live Haiku Light/Dark themes and HiDPI font scaling, with synchronized `.catkeys` catalogs for **English (`en`), French (`fr`), German (`de`), Spanish (`es`), and Japanese (`ja`)**.

## Keyboard Shortcuts

All `Alt+` shortcuts also accept `Ctrl` / `Cmd`.

| Action | Shortcut |
| :--- | :--- |
| Open… | `Alt+O` |
| Close Tab | `Alt+W` |
| Print… | `Alt+P` |
| Quit | `Alt+Q` |
| Undo / Redo | `Alt+Z` / `Shift+Alt+Z` |
| Find… | `Alt+F` |
| Toggle Sidebar | `Alt+B` |
| Zoom In / Out / Actual Size | `Alt++` / `Alt+-` / `Alt+0` |
| Previous / Next Page | `Left` / `Right` |
| Rotate Left / Right | `Alt+L` / `Alt+R` |

## CLI Usage

The package installs `/boot/system/apps/Preview` (with CLI symlink `/boot/system/bin/renku-preview` and Deskbar Applications entry):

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

## Installation (RenkuOS `x86_64`)

Prebuilt `.hpkg` archives and SHA-256 checksums are published on the [GitHub Releases](https://github.com/ltouati/RenkuPreview/releases) page (and automatically updated via `renku-auto-update`):

```bash
pkgman install -y renku_preview-<version>-1-x86_64.hpkg
```

## Building, Testing & Packaging

### Host Unit Tests & Clippy
```bash
cargo test --locked --target x86_64-unknown-linux-gnu
cargo clippy --locked --target x86_64-unknown-linux-gnu --all-targets -- -D warnings
```

### Cross-Compile & Package `.hpkg` for RenkuOS `x86_64`
```bash
HAIKU_SYSROOT=/path/to/cross-tools-x86_64/sysroot \
  cargo build --locked -Z build-std=std,panic_unwind --release --target x86_64-unknown-haiku

VERSION=0.1.0~dev1 bash scripts/build-hpkg.sh
```

### Automated QEMU E2E Testing
GitHub Actions runs [tests/e2e/run-e2e.sh](tests/e2e/run-e2e.sh) inside a live RenkuOS `x86_64` QEMU image built from `renku-reverse-venus`, verifying PNG→JPEG/WebP export magic bytes, multi-page PDF `--page` + `--rotate 90` dimension swap, multi-tab launch + `recent_documents.txt` persistence, corrupt PDF resilience, and Dark/FR rendering before publishing each `.hpkg` release.

## Project Layout

- `src/main.rs` — CLI argument handling, headless `--export`, and GPUI window bootstrap
- `src/ui.rs` — Menu bar, tabbed viewer, thumbnails/outline sidebar, color adjustment popover, and animated transforms
- `src/document.rs` — Document/page state, undo/redo history, reordering, and image adjustments
- `src/render.rs` — PDF (`hayro`) & raster decoding, dihedral transforms, markup compositing, and PNG/JPEG/WebP export
- `src/markup.rs` — Normalized page-coordinate annotations and redactions
- `src/recent.rs` — Hardened 10-item MRU persistence (`O_NOFOLLOW`, atomic `0600` writes)
- `src/open_dialog.rs` — Native Haiku `filepanel` integration
- `src/i18n.rs` & `data/catalogs/*.catkeys` — 5-locale localization catalogs
- `packaging/` & `scripts/` — `.rdef` HVIF resources, MIME registration helper, and `.hpkg` builder

## License

MIT — see [LICENSE](LICENSE).
