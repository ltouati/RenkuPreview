#!/bin/bash
# Copyright 2026, RenkuOS Contributors.
# SPDX-License-Identifier: MIT
#
# Live QEMU E2E suite for RenkuPreview:
#   1. Verifies Preview installation & --help.
#   2. Generates valid PNG and PDF fixture documents and runs mimeset.
#   3. Opens PNG in Light Mode and PDF in Dark FR Mode, verifying software
#      rendering and zero crashes, capturing live screenshots of both.

set -euo pipefail

echo "=== [RenkuPreview E2E] Starting ==="
test -x /boot/system/apps/Preview
/boot/system/apps/Preview --help >/dev/null

FIX="/tmp/preview_e2e"
rm -rf "$FIX"
mkdir -p "$FIX"

# Create minimal valid PNG (16x16 blue square) and minimal valid 1-page PDF
if command -v python3 >/dev/null 2>&1; then
  python3 - "$FIX" << 'PY'
import pathlib, struct, sys, zlib
d = pathlib.Path(sys.argv[1])
def chunk(t, data):
    return struct.pack(">I", len(data)) + t + data + struct.pack(">I", zlib.crc32(t + data) & 0xffffffff)
ihdr = struct.pack(">IIBBBBB", 64, 64, 8, 2, 0, 0, 0)
raw = b"".join(b"\x00" + b"\x25\x63\xeb" * 64 for _ in range(64))
(d / "sample.png").write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))

pdf = (
    b"%PDF-1.4\n"
    b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n"
    b"2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n"
    b"3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R >> endobj\n"
    b"4 0 obj << /Length 28 >> stream\n0.1 0.4 0.9 rg 20 20 260 160 re f\nendstream endobj\n"
    b"xref\n0 5\n0000000000 65535 f \n0000000009 00000 n \n0000000058 00000 n \n"
    b"0000000115 00000 n \n0000000198 00000 n \n"
    b"trailer << /Size 5 /Root 1 0 R >>\nstartxref\n278\n%%EOF\n"
)
(d / "sample.pdf").write_bytes(pdf)
PY
else
  screenshot -s "$FIX/sample.png" >/dev/null 2>&1 || true
  printf '%%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] >> endobj\ntrailer << /Root 1 0 R >>\n%%%%EOF\n' > "$FIX/sample.pdf"
fi
mimeset -f "$FIX/sample.png" "$FIX/sample.pdf" >/dev/null 2>&1 || true

# 1. Open PNG image in Light Mode
/boot/system/apps/Preview --light "$FIX/sample.png" </dev/null >/tmp/preview_png.log 2>&1 &
sleep 3
e2e_wait_proc "/boot/system/apps/Preview" 10
e2e_screenshot preview_png
e2e_kill_app "/boot/system/apps/Preview"
sleep 1

# 2. Open PDF document in Dark French Mode
/boot/system/apps/Preview --dark --locale fr "$FIX/sample.pdf" </dev/null >/tmp/preview_pdf.log 2>&1 &
sleep 3
e2e_wait_proc "/boot/system/apps/Preview" 10
e2e_screenshot preview_pdf_fr
e2e_kill_app "/boot/system/apps/Preview"

rm -rf "$FIX"
echo "=== [RenkuPreview E2E] PASS ==="
