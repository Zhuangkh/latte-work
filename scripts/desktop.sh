#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mode="${1:-dev}"
case "$mode" in dev|build|package|prepare|prepare-stub) ;; *) echo 'usage: desktop.sh dev|build|package|prepare|prepare-stub' >&2; exit 2;; esac
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
mkdir -p "$CARGO_TARGET_DIR"
CARGO_TARGET_DIR="$(cd "$CARGO_TARGET_DIR" && pwd -P)"
if command -v sccache >/dev/null && [[ -z "${RUSTC_WRAPPER:-}" ]]; then export RUSTC_WRAPPER=sccache; fi
triple="$(rustc -vV | sed -n 's/^host: //p')"
mkdir -p apps/desktop/src-tauri/binaries
sidecar="apps/desktop/src-tauri/binaries/latte-continue-server-$triple"
if [[ "$mode" == prepare-stub ]]; then
  if [[ ! -f "$sidecar" ]]; then
    printf '#!/bin/sh\necho "stub sidecar; run make prepare for real server" >&2\nexit 1\n' > "$sidecar"
    chmod 0755 "$sidecar"
  fi
  exit 0
fi
profile=debug
flags=(--locked)
if [[ "$mode" == package ]]; then profile=release; flags+=(--release); fi
cargo build -p continue-server "${flags[@]}"
cp "$CARGO_TARGET_DIR/$profile/latte-continue-server" "$sidecar"
if [[ "$mode" == prepare ]]; then exit 0; fi
cd apps/desktop
case "$mode" in
 dev) exec ../../node_modules/.bin/tauri dev ;;
 build) ../../node_modules/.bin/tauri build --debug --bundles app ;;
 package) ../../node_modules/.bin/tauri build ;;
esac

if [[ "$(uname -s)" == Darwin ]]; then
  ../../scripts/sign-macos.sh "$CARGO_TARGET_DIR/$profile/bundle/macos/Continue.app"
  if [[ "$mode" == package ]]; then ../../scripts/package-dmg.sh; fi
fi
