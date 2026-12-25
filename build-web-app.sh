#!/bin/sh
# Full-app web build -> crates/app/www (pkg/ + assets/). Needs wasm-bindgen-cli 0.2.129 in PATH.
set -e
cd "$(dirname "$0")"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target-web}"
cargo build -p app --bin slicenv --target wasm32-unknown-unknown --profile web
wasm-bindgen --target web --remove-name-section --remove-producers-section --out-dir crates/app/www/pkg "$CARGO_TARGET_DIR/wasm32-unknown-unknown/web/slicenv.wasm"
# Lucide icons (gpui-kit-assets fetches them over HTTP in the browser: /assets/icons/*.svg)
icons=$(ls -d ~/.cargo/registry/src/*/gpui-kit-assets-0.8.1/assets | head -1)
mkdir -p crates/app/www/assets && cp -r "$icons/icons" crates/app/www/assets/
ls -l crates/app/www/pkg/*.wasm
