#!/bin/sh
# Збирає веб-в'ювер у crates/web/www/pkg. Потрібні: rustup target wasm32-unknown-unknown і
# wasm-bindgen-cli тієї ж версії, що в Cargo.lock (cargo install wasm-bindgen-cli --version 0.2.129).
set -e
cd "$(dirname "$0")"
cargo build -p web --target wasm32-unknown-unknown --release
wasm-bindgen --target web --out-dir crates/web/www/pkg \
  "${CARGO_TARGET_DIR:-target}/wasm32-unknown-unknown/release/web.wasm"
ls -l crates/web/www/pkg/*.wasm
