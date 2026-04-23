#!/usr/bin/env bash
# Build the Windows binary from a Linux host.
# Requires: rustup + cargo-xwin (installed via `cargo install --locked cargo-xwin`)
#           rustup target add x86_64-pc-windows-msvc
# First run will download MSVC headers into ~/.cache/cargo-xwin (~300MB).
set -euo pipefail

cd "$(dirname "$0")"
TARGET=x86_64-pc-windows-msvc

cargo xwin build --release --target "$TARGET" "$@"

OUT="target/$TARGET/release/pinggy-control.exe"
if [[ -f "$OUT" ]]; then
    size=$(stat -c '%s' "$OUT" 2>/dev/null || stat -f '%z' "$OUT")
    echo
    echo "→ $OUT ($((size / 1024 / 1024)) MB)"
fi
