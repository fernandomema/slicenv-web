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

- Persistence verified: wizard skipped once stays skipped after reload. The start-up toast "Could not
  save engine selection: operation not supported" came from `tempfile::NamedTempFile` (engines.rs,
  engine_manager.rs, preferences.rs) which needs a real OS file system; they now use `paths::write_atomic`.
- Slicing is async (`fetch` from a spawned future, `slice_with_engine_async`); the UI stays responsive
  and Cancel is shown while the server works.
- Prepare tools tried by hand: select, drag-move, numeric X and scale fields, Rotate X 90, orient, arrange.
- Server: `SLICENV_WEB_TOKEN` (Bearer on `/api/slice` and `/api/cloud/*`; required to bind beyond
  127.0.0.1), `--max-upload-mb` (default 200), one slice at a time (429 otherwise), `--timeout-s`
  (default 900, kills the engine). The page takes the token from `#token=...` in the URL.
- wasm size: 43.7 MB (release) -> 34.0 MB (`--profile web`, strip, no name section). `wasm-opt` is not
  installed here; it would shave more.
- Native tests: slicer/project/paths/gcode/settings pass except two tests that need a locally installed
  engine/profile (`engine_slices_like_system_presets_without_slicenv`, `live_a1_roundtrip_when_installed`);
  they fail on this machine's Orca 2.5.4 install ("system" profile dir missing, no "Bambu Lab A1 0.4 nozzle").
  Not compared against upstream HEAD.

## Not working / missing

- Persistence is one IndexedDB blob of the in-memory VFS (saved every 2 s when something changed;
  engine data, /tmp, uploads, downloads and slice caches are excluded). Opened projects are not kept.
- Slice progress is only the elapsed timer (the server answers when done; no percentage).
- `geometry` (manifold C++): boolean operations return "not available in the browser build"
  (plate/object preview of cuts, split by plane).
- LAN printers (MQTT/FTPS/camera/discovery), MCP server, file watchers, library folder picker:
  stubs. Cloud login is off in the web build (`paths::offline`).
- Only the BBL vendor profiles are served by default (`--vendors BBL,...` to add more).
- The slicing server is unauthenticated and runs an engine on uploaded files: localhost only.
- Wasm is 43 MB unoptimised (no wasm-opt/strip yet); needs WebGPU (the viewer uses vertex-stage
  storage buffers, no WebGL2 fallback).
- Not tried: the community WASM engine (JoshTheDerf/orcaslicer-wasm), so no server-less slicing.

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

## Printing from the browser (Bambu Cloud only)

Constraints: cloud only (no LAN mode), the native network plugin cannot run in a browser, the browser
must never see the Bambu token.

Design: `slicenv-web-server` is the cloud gateway (`crates/web-server/src/cloud.rs`). Token and uid are in
`<data-dir>/cloud.json` (0600; default `~/.local/share/slicenv-web`), never sent to the page nor logged.

| Endpoint | What it does |
|---|---|
| `GET /api/cloud/status` | `{logged_in}` |
| `POST /api/cloud/login` `{email}` / `{email, code}` | Bambu e-mails a code / login with it |
| `POST /api/cloud/token` `{token}` | adopt a token the user copied from their own browser session |
| `GET /api/cloud/printers` | account printers (LAN access code is NOT forwarded) |
| `GET /api/cloud/ams?dev=` | AMS trays and external spool from an MQTT `pushall` |
| `POST /api/cloud/print?dev=&opts=` body = `.gcode.3mf` | upload + task + MQTT `project_file`, returns the printer's reply |

The app's "Send to printer" button (web build) opens a native gpui dialog (`crates/app/src/web_cloud.rs`, same look as the desktop
"Send to printer" modal): account/printers, AMS slot per filament (`ams_mapping`, colour swatches),
bed leveling / flow / vibration / timelapse toggles, summary (time, grams, filaments), printer reply or
error inside the dialog. If not signed in it shows the login there. The same `Account` view is shared
(gpui global) by the wizard Connection step and the Devices screen: e-mail -> Send code -> code -> Sign in
(30 s before "Send again"), collapsed "paste a token", connected state with printers, online status, AMS, Sign out.
The old HTML panel was removed. Shortcut: the chosen printer / toggles are not persisted between sessions.
Login 400: the gateway now sends content-type + accept on every call like the working CRM client, trims
e-mail/code and labels the failing step; the exact cause of the user's 400 could not be determined without a real
attempt (likely a wrong/expired code: each "Send code" invalidates the previous one).

Cloud flow implemented (steps as documented by the community; none is official):
1. `POST /v1/iot-service/api/user/project` -> presigned `upload_url`; PUT a config-only 3MF (the package
   minus its G-code; a guess, see below); `PUT .../notification` + poll.
2. `GET .../user/upload?model_id&profile_id&project_id&filename&md5&size` -> presigned URL; PUT the real
   `.gcode.3mf`; `PATCH .../project/{id}` with `profile_print_3mf`.
3. `POST /v1/user-service/my/task` (`mode: cloud_file`, Bambu Connect headers).
4. MQTT `us.mqtt.bambulab.com:8883`, user `u_<uid>`, password = access token, publish
   `device/<dev_id>/request` `{"print": {"command": "project_file", "param": "Metadata/plate_N.gcode", ...}}`
   with the S3 URL converted to the dual-stack virtual-hosted form; read the answer on `.../report`.

Sources: OpenBambuAPI `mqtt.md` and `cloud-http.md` (github.com/Doridian/OpenBambuAPI), the boo-cloud
research notes `docs/cloud-print-research.md` (github.com/estampo/boo-cloud), and how print-crm's
`bambu/cloud.ts` and `monitor.ts` do login, device list and MQTT status (read only).

### Known blocker: signed commands

boo-cloud's notes say cloud `print` commands (`project_file`, pause, resume, stop) must carry an RSA-SHA256
signature header (`sign_ver`, `sign_alg`, `sign_string`, `cert_id`, `payload_len`) on firmware from
January 2025, with a per-installation certificate that only the signed Bambu network plugin holds; their
HTTP steps return 200 but the printer rejects the unsigned MQTT command. The gateway sends it unsigned
and returns the printer's reply, so the first real send shows whether this A1's firmware accepts it
(older firmware or "Authorization control" off does). Reading AMS (`pushall`) is not signed. We do not
fake the plugin's signature. If rejected, the options are:
- Hand-off: the app already exports the `.gcode.3mf`; send it from Bambu Studio / Bambu Connect / Handy.
- Use the cloud task created in step 3 (it lists the file in the account) and start it from Handy.
- Delegate to print-crm, which already has the cloud account and a monitor: the web app POSTs the
  `.gcode.3mf` to a CRM upload endpoint and the CRM queues it. Needs: an authenticated upload endpoint
  that accepts a gcode.3mf plus plate/filament metadata, mapping it to an order/plate, and a print action
  there. Not implemented (print-crm untouched). It does not remove the signing question either.

Cloudflare: Bambu endpoints can answer 403 with an HTML bot page. The gateway reports it and does not
work around it; the fallback is pasting a token copied from the user's own browser session.

### Verified (mock, no real cloud, no real login)

`tools/web-server/mock_bambu.py` mocks the HTTP API and an MQTT broker. With
`SLICENV_BAMBU_API=http://127.0.0.1:P SLICENV_BAMBU_MQTT=127.0.0.1:Q` the whole flow ran from the browser:
panel login by token, printer list, AMS read, send. The mock recorded every request (Bearer token OK,
client headers, bodies, md5, MQTT credentials `u_<uid>`) and the exact `project_file` message, e.g.
`param Metadata/plate_1.gcode`, `ams_mapping [0]`, `use_ams true`, `bed_leveling`/`flow_cali`, `subtask_name`.
Unit tests cover the message shape and the S3 URL conversion.

### First real send (for the user)

1. Start the server with `SLICENV_WEB_TOKEN=<long random>` and open `http://127.0.0.1:18770/#token=<same>`.
2. Slice, press "Send to printer", log in with the e-mailed code (or paste a token), pick the printer,
   Read AMS, map filaments, Send. Watch the "printer reply".
3. Unverified against the real cloud: field names (`bed_leveling` vs `bed_levelling`), the config-only
   3MF, the exact task/ID fields, `x-bbl-client-*` header values and signing acceptance.

## Web build: wizard and devices screens

- Welcome wizard, Connection step, Devices empty state and the dock's "Bambu Cloud" row no longer show
  "Bambu Cloud is not supported on this OS" / LAN discovery / "Go online". They show one note: print
  from the browser with "Send to printer" after slicing, Bambu Cloud only. The Devices screen has a
  native Bambu Cloud account view (same component as the wizard step).
- The wizard completes with no account or printer (printer models can be ticked in its Printer step),
  and stays closed after a reload (verified from a clean IndexedDB: `/?reset` forgets saved state).
- Left as is: the wizard's Network step text still lists LAN/Klipper under "works without the internet",
  and the "+" in the printers dock still opens the desktop add-printer dialog (LAN/Klipper).
- The server sends `Cache-Control: no-cache` for static files, so a rebuilt wasm shows on reload
  (needs the new server binary; an already running older server keeps the old headers).


## Cloud gateway on the official Bambu plugin (default)

`crates/web-server/src/bambu.rs` replaces the unsigned HTTP+MQTT gateway as the default backend; same
`/api/cloud/*` endpoints, so the native UI is unchanged. It uses the `cloud` crate (the same code as the desktop
app): one worker thread owns the plugin `Client` (agent is thread-bound); the browser never sees tokens.

- Plugin: reuses an installed one (`find_plugins`, closed Bambu plugin only; the third-party open plugin is never
  picked). Found before `XDG_DATA_HOME` is redirected to `<data-dir>/xdg`, so the desktop app's own session is
  never shared. On this machine it loads the desktop app's managed 02.08.04.60 (the Bambu Studio one is 02.05, unsupported).
- Login: e-mail code via `cloud::account::Login` (curl transport, Bambu Studio headers; Cloudflare does not block it),
  then `login_with_tokens`; pasted access token also goes through `login_with_tokens` (no refresh token).
  `POST /api/cloud/studio` reuses the Bambu Studio / OrcaSlicer session of this machine, only if the server runs with
  `--allow-studio-session` and the user clicks the button. Wrong/expired code gives Bambu's code 1/2 messages.
- Printers: `client.printers()` (cached 45 s: Bambu rate-limits the list). AMS: `subscribe` + `request_status`, first
  status patch with `print.ams`. Print: `start_print` with the file written to `<scratch>/cloud-print`, AMS mapping in
  the desktop format, bed type read from the 3MF.
- Flags: `--legacy-http-gateway` keeps the old gateway (`legacy_cloud.rs`, also what the mock tests exercise);
  `--allow-studio-session`; `--allow-plugin-download` enables `POST /api/cloud/plugin/install` (downloads the closed
  plugin from Bambu's servers, consent recorded; proprietary Bambu software, to be used with your own account on your own server).
- Status: `GET /api/cloud/status` -> `{logged_in, plugin:{state: loaded|missing|error|unloaded, version, error, can_install}, studio_session_available}`.

Known limits (not verified against real Bambu): the project notes (CLAUDE.md) say the closed plugin answers
`-26` to cloud prints from software not signed by Bambu; the gateway reports that clearly and sends nothing.
Login, printer list and AMS use plugin calls that work for the desktop app; code login and `login_with_tokens` were
never run against a real account here. The plugin runs in-process: a plugin crash takes the server down (the desktop
app probes in a child process; restart the server if that happens).

## Plate thumbnails

The headless engine CLI (flatpak Bambu Studio) writes the `_rels/.rels` references to `Metadata/plate_N.png` /
`plate_N_small.png` but none of the pictures, and no `thumbnail_file` keys in `model_settings.config`: the printer
screen and Bambu Handy showed the job without cover. `crates/web-server/src/thumbs.rs` post-processes every
`/api/slice` result (so also downloaded `.gcode.3mf`): a small CPU rasteriser (no GPU needed on the server) draws
`plate_N.png`, `plate_no_light_N.png` (512 iso), `plate_N_small.png` (128), `top_N.png`, `pick_N.png` (512 top view)
from the job's input 3MF in the first filament colour, and adds the four `thumbnail_file/thumbnail_no_light_file/top_file/pick_file`
keys. The plugin reads the cover from the package like Bambu Studio does (`PrintRequest` has no cover field).
Shortcut: flat-shaded model only (no bed, no supports/paint colours), single filament colour.

## Deployment behind the CRM (print.servitimo.net/slicer)

See `deploy/README.md` (Dockerfile, compose, Traefik labels). Server flags: `--base-path /slicer` (the client derives its prefix
from `location.pathname`, so `/api/*`, `/profiles.tar.gz` and `/assets/*` follow it; root access keeps working),
`--trust-forward-auth` + `SLICENV_PROXY_SECRET` (requests need `X-Proxy-Secret`, compared in constant time; non-loopback bind
requires the secret), `/healthz` is the only open route, plus `nosniff`, `X-Frame-Options`, a CSP on the HTML and no CORS.
Verified in Chrome behind a local prefix-keeping proxy: app, slice and cloud panel work under `/slicer/`.

### Bambu account of the CRM
`--crm-token-url <url>` + env `CRM_INTERNAL_SECRET`: the server asks the CRM (`GET /api/internal/bambu-token`, Bearer secret, internal
Docker network, 404 if the CRM has no secret, 403 through the public proxy) for its Bambu access token and signs the plugin in with
`login_with_tokens` (access token only, empty refresh token). Used automatically when there is no own session (retry at most once a
minute) and by the button "Use the Bambu account of the CRM" (`POST /api/cloud/crm`; `crm_available` in the status). The token never
reaches the browser and is never logged or echoed in errors. Tested against a mock CRM for 404 / 410 / 403 / unreachable only.
Unverified: whether the plugin keeps the session alive with an empty refresh token until the CRM token's own expiry (about 90 days), and
the whole success path with a real token (needs the user to try it once).

## Settings sync (account-bound)

`GET/PUT <base>/api/state` keeps one blob per user in `<data-dir>/state/<user>.bin` (8-byte LE version + payload,
atomic write, max 5 MB, newest `X-State-Version` wins; an older PUT gets 409). The user is `X-CRM-User`, accepted only
when `--trust-forward-auth` is on, a proxy secret is configured and `X-Proxy-Secret` matched; it must be
`[A-Za-z0-9_-]{1,64}` (else 400). Without the header (local token mode) the user is `local`.

Client (`www/index.html`, `slicenv-store`): at start `load()` asks the server (4 s timeout); if its version is newer
than the one in IndexedDB it is applied on top of the local blob, so the welcome wizard does not reappear on a new PC.
If the server has nothing (or an older copy) the local settings are uploaded. After that, changes are pushed 5 s
after they happen, only when the synced subset changed. Network errors only log a console warning.

What syncs (`paths::vfs::snapshot_sync`): every persistent VFS file of at most 1 MB (config: preferences, wizard
state, engines.json, user presets, ...), total at most 4 MB (otherwise nothing is synced). Never synced: `/web-engine`,
`/tmp`, `/download`, `/upload`, `.cache`, bigger files. File deletions are not propagated.

## CRM account and `connect_server` -2 (diagnosis)

Observed in production: signing in with e-mail code works (`connect_server` ok) but "Use the CRM Bambu account" signs in
(`login_with_tokens` ok) and then `connect_server` fails with -2 (CONNECT_FAILED). TLS/TCP to the broker is fine, so the
difference is the session shape: the CRM only stores the access token, so the plugin gets an empty refresh token and
`refresh_expires_in` 0, unlike an e-mail login (real refresh token and both expiries). Most likely the plugin refuses
to open the MQTT connection with such a session. Applied (cheap, unverified without a real token): the real remaining
`expires_in` from the CRM and `refresh_expires_in` = `expires_in` (never 0). If -2 persists the CRM must also store
`refreshToken` and `refreshExpiresIn` at login (`bambu/cloud.ts` drops them today) and return them from
`/api/internal/bambu-token` as `refresh_token` and `refresh_expires_in` (seconds left); the server then passes them to the plugin.

Behaviour now: a connect failure no longer discards the session (the sign-in is kept, the note says
"signed in but could not connect to the Bambu server (connect_server, code -2)", status `connected` is the real
state), `connect_server` is retried 3 times, and `need_login` retries it on the next use.
`SLICENV_DEBUG_CLOUD=1` logs the steps and codes (token received with its expiry, login ok, each connect attempt,
DNS/TCP probe of the broker on failure); never tokens, ids or e-mails.
