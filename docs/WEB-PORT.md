# Web port (WebAssembly / WebGPU), experimental

Status on 2026-12-25. Fork of [arximus88/slicenv](https://github.com/arximus88/slicenv) by Borys Kharchenko (AGPL-3.0-or-later). Branch `web`.

## What works (verified)

`crates/web` + `crates/web/www/index.html`: pick a `.stl` or `.3mf`, see it in 3D, orbit (drag), pan (right drag / shift), zoom (wheel). It reuses the real `viewer::Renderer` (wgpu, WebGPU backend), so the same shaders and camera as the desktop app. Verified in Chrome with a generated STL cylinder (192 triangles) and `crates/project/tests/fixtures/cat_frame_all.3mf` (1772 triangles). Release wasm: 4.0 MB (1.36 MB gzip).

How a frame works: wgpu renders offscreen, `submit_frame`/`poll_frame` (already non-blocking in the desktop app) read it back asynchronously, and the BGRA pixels are copied into a 2D canvas. Not the fastest path (a readback per frame; a direct canvas surface would avoid it) but it needed no renderer changes.

## Compiles to wasm32-unknown-unknown (cargo check, rustc 1.100.0)

| crate | wasm32 | notes |
|---|---|---|
| paths, gcode, project, settings, slicer, cloud, moonraker | yes | compile, but fs/process code fails at runtime (no OS). Slicer's process launching can never work in a browser |
| viewer | yes | needed: wgpu `webgpu` + `fragile-send-sync-non-atomic-wasm` (wgpu types are `!Send`, `Renderer` sits in a `static Mutex`), `web_time::Instant` (std `Instant::now()` panics), async constructor |
| gpui-pre 0.3.10 + gpui-pre-web 0.3.10 + vendored gpui-component | yes (`default-features = false` on gpui-pre-web) | probe crate, empty lib. Default feature `multithreaded` pulls `wasm_thread`, which needs nightly (`E0554 #![feature]`) |
| lan | no | `getrandom 0.2` needs the `js` feature; `mio` has no wasm support (tokio net) |
| mcp | no | tokio `net`/`rt-multi-thread` via mio, axum |
| geometry | no | `manifold-csg-sys` builds C++ (needs a wasm C++ toolchain) |
| app | no | first error `mio` (from mcp/lan/notify); behind it: std::fs, std::process, notify, ring, a C shim for the Bambu plugin |

## Blockers, with evidence

1. **Viewer shader rejected by WebGPU (fixed).** Tint: `'fwidth' must only be called from uniform control flow` in `fs_toolpath`. Native Vulkan accepted it. Fixed by hoisting `fwidth` above the branches. Without this the render pipeline was invalid and every frame came back all zeros, with no console message (wgpu errors only surface via `Device::on_uncaptured_error`, now logged in `crates/web`). `photo/photo.wgsl` also uses `fwidth`/`dpdx` and was not tried (Photo mode is not wired in the web crate).
2. **No WebGL2 fallback.** The toolpath is read from a vertex-stage storage buffer (`DownlevelFlags::VERTEX_STORAGE`), which WebGL2 lacks. WebGPU only (Chrome/Edge, recent Firefox/Safari).
3. **Full app UI.** gpui + gpui_web + gpui-component compile, but `crates/app` (about 80k lines) depends directly on std::fs, std::process, notify, the cloud/lan/mcp crates, and a native Bambu plugin shim. Making it build means putting those behind `cfg(not(wasm32))` or traits throughout, and running gpui as one canvas window. Not attempted past the evidence above: that is weeks of work, not an afternoon.
4. **Slicing.** `slicer` launches OrcaSlicer/Bambu Studio as processes. See Engine below.
5. **G-code preview** not wired: `gcode` compiles and `ToolpathGpuExt` is in `viewer`, but the web page only shows models.

## Engine abstraction (slicing)

`crates/slicer/src/backend.rs`: `SliceBackend` trait (async) with the job format of the cubbyslicer ENGINE-CONTRACT (`cs_slice(job_json, blob)`), and two stubs that return an error:

- `RemoteHttp`: `POST /slice` to a slicing server; schema only, no server.
- `WasmOrca`: [JoshTheDerf/orcaslicer-wasm](https://github.com/JoshTheDerf/orcaslicer-wasm) v0.2.0. Evaluated, not downloaded or connected. Release assets and published sha256: `slicer.wasm` 8,599,860 B `86f8221a...dfa8d`, `profiles.tar.gz` 19,345,219 B `fd55e762...b97c`, `slicer.js`, `slicer.data`. Repo license shows as NOASSERTION (check it is compatible before shipping it, it is an Orca/AGPL derivative). Connecting it needs: a Web Worker hosting the emscripten module, a fully resolved flat config (printer + filament + process; the desktop app's preset resolver in `crates/slicer/src/presets.rs` is the natural source but reads the filesystem), mesh blob packing, and `Module.csProgress`. It is single-threaded by default and needs about 1-4 GB of wasm memory for real models.

## Build and serve

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.129 --locked   # must match Cargo.lock
./build-web.sh                                              # -> crates/web/www/pkg
cd crates/web/www && python3 -m http.server 18765          # open http://localhost:18765/
```

No COOP/COEP headers are needed: the current build is single-threaded and uses no SharedArrayBuffer. They will be needed if the multi-threaded gpui_web or a multi-threaded Orca engine is used (`Cross-Origin-Opener-Policy: same-origin`, `Cross-Origin-Embedder-Policy: require-corp`). It is not published anywhere (no GitHub Pages).

## Next steps

1. Render straight to the canvas through a wgpu surface (drop readback and the pixel copy).
2. Bed model/decals and plate switching; G-code preview via `gcode` + `ToolpathGpuExt`.
3. Preset resolution from in-memory profiles (decouple `slicer::presets` from the filesystem), then wire `WasmOrca` or a real server for `RemoteHttp`.
4. Decide on the UI: a light web page over the wasm viewer (cheap) versus porting `crates/app` (expensive).
