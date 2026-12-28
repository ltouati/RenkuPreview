#!/bin/sh
# Copyright 2026, RenkuOS Contributors.
# SPDX-License-Identifier: MIT

set -eu
HELPER="/boot/system/bin/renku-preview-register-mime"
if [ -x "$HELPER" ] && [ ! -L "$HELPER" ]; then
  "$HELPER" >/dev/null 2>&1 || true
fi
exit 0
