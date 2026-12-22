#!/usr/bin/env bash
# Copy the sources to a Windows folder and build the release exe with the MSVC toolchain.
set -euo pipefail

repo_dir="$(cd "$(dirname "$0")/.." && pwd)"
win_user="${WIN_USER:-vasil}"
win_dir="${1:-/mnt/c/Users/$win_user/projects/openkodo-quota}"

if [ ! -d "/mnt/c/Users/$win_user" ]; then
  echo "Windows profile not found: /mnt/c/Users/$win_user" >&2
  exit 1
fi

mkdir -p "$win_dir"
rsync -a --delete --exclude target "$repo_dir/" "$win_dir/"

win_path="$(wslpath -w "$win_dir")"
"/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe" -NoProfile -ExecutionPolicy Bypass -Command \
  "\$env:PATH = \"\$env:USERPROFILE\\.cargo\\bin;\$env:PATH\"; Set-Location '$win_path'; cargo build --release"
