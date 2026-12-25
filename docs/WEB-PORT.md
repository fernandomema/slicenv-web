# Web port (WebAssembly / WebGPU), experimental

The full Slicenv UI (gpui + gpui-component) runs in the browser on a canvas via `gpui-pre-web`
and wgpu/WebGPU. Slicing is done by a **server** that runs the real OrcaSlicer / Bambu Studio CLI;
the browser cannot spawn processes.

## What works (verified in Chrome with WebGPU)

- Main window, Library/Prepare/Preview screens, Lucide icons (fetched from `/assets/icons`).
- Open a 3MF/STL (`?open=<url>`, or the file picker through `rfd`), object list, 3D viewport.
- Engine + profiles: the page asks the server for `/api/engine`, `/api/defaults`,
  `/profiles.tar.gz` and installs a virtual engine and the profile tree in the in-memory FS.
  Printer, filament and process presets and the settings editor work.
- Slice (Ctrl+R): the client flattens the presets and rewrites the 3MF exactly like native,
  zips the job and POSTs it to `/api/slice` (`crates/slicer/src/remote.rs`, contract in its header).
  Verified with Bambu Studio 2.9.2 (Flatpak): cylinder on a Bambu Lab A1, 150 layers, 44,742 segments.
  Engine errors come back as text (e.g. code -52 "objects over the boundary of the heated bed").
- Layer / G-code preview with the stats table, as on desktop.
- Export `.gcode.3mf` / `.gcode` and "Save project" are offered as browser downloads
  (`crates/app/src/web_download.rs`; the file is first written to `/download/<name>` in the VFS).

## Not working / missing

- Persistence: the VFS is in memory (preferences, user presets, projects vanish on reload,
  the setup wizard shows again; Esc skips it). Next: OPFS or IndexedDB behind `paths::vfs`.
- Slicing blocks the UI thread (synchronous XHR from the job closure). Next: Web Worker + fetch.
- `geometry` (manifold C++): boolean operations return "not available in the browser build"
  (plate/object preview of cuts, split by plane).
- LAN printers (MQTT/FTPS/camera/discovery), MCP server, file watchers, library folder picker:
  stubs. Cloud login is off in the web build (`paths::offline`).
- Only the BBL vendor profiles are served by default (`--vendors BBL,...` to add more).
- The slicing server is unauthenticated and runs an engine on uploaded files: localhost only.
- Wasm is 43 MB unoptimised (no wasm-opt/strip yet); needs WebGPU (the viewer uses vertex-stage
  storage buffers, no WebGL2 fallback).
- Not tried: the community WASM engine (JoshTheDerf/orcaslicer-wasm), so no server-less slicing.
- Tests of slicer/project were not recompiled after the `std::fs` -> `paths::fs` rename.

## How the port is organised

- `paths::fs` is `std::fs` natively and `paths::vfs` (in-memory FS) on wasm; `PathExt`
  (`vexists/vis_file/vis_dir`) replaces `Path::exists/is_file/is_dir`; `paths::tempdir`, `paths::pid`,
  `paths::set_var/var_os` (env table), `web_time` instead of `std::time`.
- wasm-only code paths are `cfg(target_arch = "wasm32")`; `lan`, `geometry`, `mcp_web`, watchers have
  wasm stubs with the same API. Native build is unchanged and still passes `cargo check -p app`.
- `slicer::cli::slice_with_engine_cancellable` is split into prepare and `execute`; on wasm the second
  half is `remote::run_remote`, on the server `remote::serve_job` calls `execute`.
- `crates/web-server`: `slicenv-web-server`, a `tiny_http` server (static files + API).
- `crates/web`: the earlier viewer-only demo.

## Build and run

```sh
# once: rustup target add wasm32-unknown-unknown; cargo install wasm-bindgen-cli --version 0.2.129
./build-web-app.sh        # -> crates/app/www/pkg (+ Lucide icons into www/assets), CARGO_TARGET_DIR=target-web
cargo build -p web-server  # CARGO_TARGET_DIR=$PWD/target-web
target-web/debug/slicenv-web-server --www crates/app/www \
  --engine tools/web-server/flatpak-bambu.sh --kind bambu \
  --profiles /var/lib/flatpak/app/com.bambulab.BambuStudio/current/active/files/share/BambuStudio/profiles
# open http://127.0.0.1:18770/?open=model.stl   (put model.stl in crates/app/www)
```
`--engine` can be any Bambu Studio/OrcaSlicer binary (`--kind orca`); `--profiles` is its `resources/profiles`.
No COOP/COEP headers are needed (single-threaded wasm).
