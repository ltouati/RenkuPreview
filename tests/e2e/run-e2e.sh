#!/bin/bash
# Copyright 2026, RenkuOS Contributors.
# SPDX-License-Identifier: MIT
#
# Deep QEMU E2E test suite for RenkuPreview with per-case ✓/✗ reporting.

set -euo pipefail

FIX="/boot/system/cache/tmp/preview_e2e"
RECENT="/boot/home/config/settings/RenkuPreview/recent_documents.txt"
SIG="application/x-vnd.RenkuOS-Preview"
rm -rf "$FIX" && mkdir -p "$FIX"

case_cli_and_fixtures() {
  test -x /boot/system/apps/Preview
  /boot/system/apps/Preview --help
  screenshot -s "$FIX/sample.png" >/dev/null 2>&1 || true
  test -s "$FIX/sample.png"
  cat > "$FIX/multi.pdf" <<'EOF'
%PDF-1.4
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >> endobj
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 240 160] >> endobj
4 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 180 260] >> endobj
5 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >> endobj
xref
0 6
0000000000 65535 f 
0000000009 00000 n 
0000000058 00000 n 
0000000127 00000 n 
0000000197 00000 n 
0000000267 00000 n 
trailer << /Size 6 /Root 1 0 R >>
startxref
337
%%EOF
EOF
  printf '%%PDF-1.4\ntruncated-corrupt-body' > "$FIX/corrupt.pdf"
  mimeset -f "$FIX"/* >/dev/null 2>&1 || true
}

case_export_jpeg_webp() {
  /boot/system/apps/Preview --export "$FIX/out.jpg" "$FIX/sample.png"
  test -s "$FIX/out.jpg"
  od -An -tx1 -N3 "$FIX/out.jpg" | tr -d ' \n' | grep -qi "^ffd8ff"
  /boot/system/apps/Preview --export "$FIX/out.webp" "$FIX/sample.png"
  test -s "$FIX/out.webp"
  od -An -tx1 -N12 "$FIX/out.webp" | tr -d ' \n' | grep -qiE "^52494646.{8}57454250"
}

case_pdf_multipage_and_rotate() {
  /boot/system/apps/Preview --export "$FIX/pdf_p1.png" --page 1 "$FIX/multi.pdf"
  /boot/system/apps/Preview --export "$FIX/pdf_p1_rot90.png" --page 1 --rotate 90 "$FIX/multi.pdf"
  /boot/system/apps/Preview --export "$FIX/pdf_p2.png" --page 2 "$FIX/multi.pdf"
  test -s "$FIX/pdf_p1.png" && test -s "$FIX/pdf_p1_rot90.png" && test -s "$FIX/pdf_p2.png"
  DIM_0="$(od -An -tx1 -j16 -N8 "$FIX/pdf_p1.png" | tr -d ' \n')"
  DIM_90="$(od -An -tx1 -j16 -N8 "$FIX/pdf_p1_rot90.png" | tr -d ' \n')"
  test "$DIM_0" != "$DIM_90"
}

case_multitab_and_recent_docs() {
  e2e_kill_app "apps/Preview" || true
  rm -f "$RECENT"
  /boot/system/apps/Preview --light "$FIX/multi.pdf" "$FIX/out.jpg" "$FIX/out.webp" \
    < /dev/null > /tmp/preview_multitab.log 2>&1 &
  PID=$!
  e2e_wait_proc "apps/Preview" 15
  # Wait for PreviewView::new to load all 3 tabs and persist recent_documents.txt.
  # Preview uses B_SINGLE_LAUNCH (no B_ARGV_ONLY), so hey scripting and B_REFS_RECEIVED work.
  for _ in $(seq 1 20); do
    if [ -f "$RECENT" ] && grep -q "multi.pdf" "$RECENT" && grep -q "out.jpg" "$RECENT" && grep -q "out.webp" "$RECENT"; then
      break
    fi
    sleep 1
  done
  sleep 1
  TITLE="$(hey -o "$SIG" get Title of Window 0 2>/dev/null || true)"
  echo "Multi-tab active window title: $TITLE"
  echo "$TITLE" | grep -q "multi.pdf"
  e2e_screenshot preview_multitab_light
  kill -0 "$PID"
  hey "$SIG" quit >/dev/null 2>&1 || e2e_kill_app "apps/Preview"
  for _ in $(seq 1 10); do
    kill -0 "$PID" 2>/dev/null || break
    sleep 0.5
  done
  e2e_kill_app "apps/Preview" || true
  wait "$PID" 2>/dev/null || true
  test -f "$RECENT"
  cat "$RECENT"
  grep -q "multi.pdf" "$RECENT"
  grep -q "out.jpg" "$RECENT"
  grep -q "out.webp" "$RECENT"
}

case_corrupt_pdf_resilience() {
  e2e_kill_app "apps/Preview" || true
  e2e_kill_app "filepanel" || true
  /boot/system/apps/Preview --light "$FIX/corrupt.pdf" < /dev/null > /tmp/preview_corrupt.log 2>&1 &
  PID=$!
  e2e_wait_proc "apps/Preview" 15
  # Wait well past the 350ms startup grace window to ensure filepanel is NOT spawned.
  sleep 2
  kill -0 "$PID"
  if ps | grep -v grep | grep -q "filepanel"; then
    echo "FAIL: native file open dialog (filepanel) unexpectedly opened on corrupt CLI file!" >&2
    e2e_kill_app "filepanel" || true
    e2e_kill_app "apps/Preview" || true
    return 1
  fi
  TITLE="$(hey -o "$SIG" get Title of Window 0 2>/dev/null || true)"
  echo "Corrupt PDF window title: $TITLE"
  echo "$TITLE" | grep -q "Preview"
  hey "$SIG" quit >/dev/null 2>&1 || e2e_kill_app "apps/Preview"
  for _ in $(seq 1 10); do
    kill -0 "$PID" 2>/dev/null || break
    sleep 0.5
  done
  e2e_kill_app "apps/Preview" || true
  wait "$PID" 2>/dev/null || true
}

case_dark_fr_pdf_view() {
  e2e_kill_app "apps/Preview" || true
  /boot/system/apps/Preview --dark --locale fr "$FIX/multi.pdf" < /dev/null > /tmp/preview_pdf_fr.log 2>&1 &
  PID=$!
  e2e_wait_proc "apps/Preview" 15
  sleep 3
  TITLE="$(hey -o "$SIG" get Title of Window 0 2>/dev/null || true)"
  echo "Dark FR PDF window title: $TITLE"
  echo "$TITLE" | grep -q "multi.pdf"
  e2e_screenshot preview_pdf_dark_fr
  kill -0 "$PID"
  hey "$SIG" quit >/dev/null 2>&1 || e2e_kill_app "apps/Preview"
  for _ in $(seq 1 10); do
    kill -0 "$PID" 2>/dev/null || break
    sleep 0.5
  done
  e2e_kill_app "apps/Preview" || true
  wait "$PID" 2>/dev/null || true
}

case_tracker_open_pdf_via_refs_received() {
  e2e_kill_app "apps/Preview" || true
  e2e_kill_app "filepanel" || true
  rm -f "$RECENT"

  # Ensure Preview is registered as preferred app for PDF/JPEG and lacks B_ARGV_ONLY.
  /boot/system/bin/renku-preview-register-mime || true
  mimeset -f "$FIX/multi.pdf" "$FIX/out.jpg" >/dev/null 2>&1 || true

  # Launch PDF exactly as Haiku Tracker double-click does (B_REFS_RECEIVED, no CLI argv).
  open "$FIX/multi.pdf"
  e2e_wait_proc "apps/Preview" 15

  # Wait for Preview to open multi.pdf via RefsReceived and record it in recent_documents.txt.
  OPENED_PDF=0
  for _ in $(seq 1 25); do
    if [ -f "$RECENT" ] && grep -q "multi.pdf" "$RECENT"; then
      OPENED_PDF=1
      break
    fi
    sleep 0.5
  done
  test "$OPENED_PDF" -eq 1

  # Give the 350ms startup grace window extra time to verify filepanel is NEVER spawned.
  sleep 1.5
  if ps | grep -v grep | grep -q "filepanel"; then
    echo "FAIL: native file open dialog (filepanel) unexpectedly opened on Tracker PDF launch!" >&2
    return 1
  fi
  TITLE_FIRST="$(hey -o "$SIG" get Title of Window 0 2>/dev/null || true)"
  echo "Tracker 1st doc window title: $TITLE_FIRST"
  echo "$TITLE_FIRST" | grep -q "multi.pdf"
  e2e_screenshot preview_tracker_open_pdf

  # Double-clicking a second document in Tracker must open a new tab in the same Preview instance.
  open "$FIX/out.jpg"
  OPENED_SECOND=0
  for _ in $(seq 1 25); do
    if [ -f "$RECENT" ] && grep -q "out.jpg" "$RECENT"; then
      OPENED_SECOND=1
      break
    fi
    sleep 0.5
  done
  test "$OPENED_SECOND" -eq 1
  sleep 0.5
  TITLE_SECOND="$(hey -o "$SIG" get Title of Window 0 2>/dev/null || true)"
  echo "Tracker 2nd doc window title: $TITLE_SECOND"
  echo "$TITLE_SECOND" | grep -q "out.jpg"
  PROC_COUNT="$(ps | grep -v grep | grep -c "apps/Preview" || true)"
  echo "Preview process count after second Tracker open: $PROC_COUNT"
  test "$PROC_COUNT" -eq 1
  if ps | grep -v grep | grep -q "filepanel"; then
    echo "FAIL: filepanel unexpectedly opened on second Tracker launch!" >&2
    return 1
  fi

  hey "$SIG" quit >/dev/null 2>&1 || e2e_kill_app "apps/Preview"
  sleep 1
  e2e_kill_app "apps/Preview" || true
}

e2e_run "CLI --help and multi-format fixture setup" case_cli_and_fixtures
e2e_run "Export PNG to JPEG and WebP with magic verification" case_export_jpeg_webp
e2e_run "Multi-page PDF rendering (--page 1/2) and --rotate 90 dimension swap" case_pdf_multipage_and_rotate
e2e_run "Multi-tab launch (PDF+JPEG+WebP), window title, and recent_documents.txt" case_multitab_and_recent_docs
e2e_run "Tracker double-click PDF & 2nd doc via B_REFS_RECEIVED (no file open dialog)" case_tracker_open_pdf_via_refs_received
e2e_run "Corrupt/truncated PDF graceful resilience" case_corrupt_pdf_resilience
e2e_run "Dark mode + French locale multi-page PDF GUI" case_dark_fr_pdf_view
