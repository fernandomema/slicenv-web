// Windows: релізний GUI без консольного вікна. `--version`, `--cloud-probe` і дочірні режими
// пишуть у stdout лише коли він перенаправлений (CI, `slicenv --version | more`).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod support_fins;
mod web_download;
#[cfg(target_arch = "wasm32")]
mod web_cloud;
mod web_library;
mod web_crm;
mod assembly;
mod boolean_cache;
mod assets;
mod bed_look;
mod create_printer;
mod cut_tool;
mod device;
mod bambu_connect;
mod engine_manager;
mod engines;
mod engine_warnings;
mod file_assoc;
mod file_menu;
mod filament_color;
mod geometry_import;
mod guard_rails;
mod history;
mod home;
mod home_panel;
mod jobs;
mod i18n;
mod library;
mod migration;
mod my_filaments;
mod my_printers;
mod navigation;
mod group_drag;
mod objects;
mod open_plugin;
mod orient;
mod plate_controls;
mod plate_strip;
mod packages;
mod panel_cache;
mod pattern_icons;
mod preferences;
#[cfg(not(target_arch = "wasm32"))]
mod mcp;
#[cfg(target_arch = "wasm32")]
#[path = "mcp_web.rs"]
mod mcp;
mod prepare;
mod printer_block;
mod preset_editor;
mod preset_manage;
mod profile_fetch;
mod project_bar;
mod project_values;
mod tabs;
mod preview;
mod photo_mode;
mod setting_help;
mod system_theme;
mod theme;
mod measure_tool;
mod menu;
mod scene_menu;
mod tool_panels;
mod tools;
mod ui;
mod ui_state;
mod viewport;
mod widgets;
mod save_flow;
mod scrub;
mod solidcraft;
mod source_watch;
mod workspace;
mod wizard;

use paths::{FsKindExt as _, PathExt as _};
use std::path::{Path, PathBuf};

use gpui::{
    App, Bounds, TitlebarOptions, WindowBackgroundAppearance, WindowBounds, WindowDecorations,
    WindowOptions, prelude::*, px, size,
};
use gpui_component::Root;
use gpui_platform::application;
use viewer::Renderer;
use workspace::Workspace;

gpui::actions!(
    slicenv,
    [
        OpenPreferences,
        SaveProject,
        SaveProjectAs,
        CloseFile,
        NewProject,
        NextTab,
        PreviousTab,
        UndoProject,
        RedoProject,
        OpenFile,
        DeleteSelected,
        DuplicateSelected,
        SelectAll,
        DeleteAll,
        SliceNow,
        RefreshLibrary,
        AutoOrient,
        ToggleLeftDock,
        ToggleRightDock,
        CloseModal,
        GoHome,
        GoPrepare,
        GoPreview,
        GoProject,
        GoDevices,
        MergeAssembly,
        SplitAssembly,
        QuitApplication,
        WizardNext,
        WizardBack
    ]
);

/// Ідентифікатор застосунку: Wayland app_id, .desktop-файл, Windows AppUserModelID.
const APP_ID: &str = "app.borys.slicenv";

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    // До міграції й будь-якого доступу до XDG-каталогів: smoke-тест пакетів.
    if matches!(std::env::args().nth(1).as_deref(), Some("--version" | "-V")) {
        println!("slicenv {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    paths::migrate_xdg();
    // `slicenv [тека-з-моделями | файл-моделі]`
    let arg = std::env::args_os().nth(1).map(PathBuf::from);
    if arg.as_deref() == Some(Path::new(device::CLOUD_PROBE_ARG)) {
        unsafe { cloud::configure_tls_env() };
        std::process::exit(device::cloud_probe());
    }
    // Майстер: нік знайденої сесії і вхід токенами — плагін вантажиться лише в дочірньому
    // процесі (його SIGSEGV не зачіпає застосунок).
    if let Some(code) = wizard::child_main(arg.as_deref()) {
        std::process::exit(code);
    }
    // Друк по LAN через відкритий плагін (Open Bamboo Networking) — теж в окремому процесі.
    if let Some(code) = open_plugin::child_main(arg.as_deref()) {
        std::process::exit(code);
    }
    // Тека в аргументах — додатковий корінь бібліотеки на цей сеанс; файл просто відкривається.
    let (library_dir, open_file) = match arg {
        Some(p) if p.vis_dir() => (Some(p), None),
        Some(p) => (None, Some(p)),
        None => (None, None),
    };

    // До будь-яких потоків: інакше REST-запити плагіна Bambu не бачать сертифікатів.
    unsafe { cloud::configure_tls_env() };
    // Мова — до потоків хмари й LAN: їхні перші повідомлення вже мають бути перекладені.
    let startup_prefs = preferences::Preferences::load().unwrap_or_default();
    // Режим офлайн — до потоку хмари: інакше він устиг би завантажити плагін.
    paths::offline::set(startup_prefs.offline);
    let language = startup_prefs.language;
    if let Err(e) = i18n::set_language(&language) {
        eprintln!("Language pack: {e:#}");
    }
    let (cloud, cloud_shutdown) = device::spawn_cloud();
    if paths::env("SLICENV_CLOUD_ONLY").is_some() {
        device::debug_drain(cloud);
        return;
    }
    let renderer = match Renderer::new() {
        Ok(r) => r,
        Err(err) => {
            eprintln!("3D-рендерер не стартував: {err:#}");
            drop(cloud_shutdown);
            std::process::exit(1);
        }
    };

    run_app(renderer, library_dir, open_file, cloud, cloud_shutdown);
}


#[cfg(target_arch = "wasm32")]
fn main() {
    gpui_platform::web_init();
    paths::offline::set(true);
    let language = preferences::Preferences::load().unwrap_or_default().language;
    if let Err(e) = i18n::set_language(&language) {
        web_sys::console::warn_1(&format!("Language pack: {e:#}").into());
    }
    let (cloud, cloud_shutdown) = device::spawn_cloud();
    wasm_bindgen_futures::spawn_local(async move {
        web_restore_fs().await;
        if let Some(token) = web_sys::window()
            .and_then(|w| w.location().hash().ok())
            .and_then(|h| h.trim_start_matches('#').split('&').find_map(|kv| kv.strip_prefix("token=").map(str::to_owned)))
        {
            paths::set_var("SLICENV_SLICE_TOKEN", token);
        }
        // Under a reverse proxy prefix (e.g. /slicer) every server URL gets the prefix.
        paths::set_var("SLICENV_SLICE_SERVER", web_download::web_base());
        if web_install_remote_engine().await.is_none() {
            web_sys::console::warn_1(&"no slicing server: running without an engine".into());
        }
        let open_file = web_open_from_url().await;
        match Renderer::new_async().await {
            Ok(renderer) => run_app(renderer, None, open_file, cloud, cloud_shutdown),
            Err(err) => web_sys::console::error_1(
                &format!("3D renderer failed (WebGPU required): {err:#}").into(),
            ),
        }
    });
}

#[cfg(target_arch = "wasm32")]
async fn fetch_bytes(url: &str) -> Option<Vec<u8>> {
    use wasm_bindgen::JsCast as _;
    let window = web_sys::window()?;
    let response = wasm_bindgen_futures::JsFuture::from(window.fetch_with_str(url)).await.ok()?;
    let response: web_sys::Response = response.dyn_into().ok()?;
    if !response.ok() {
        return None;
    }
    let buffer = wasm_bindgen_futures::JsFuture::from(response.array_buffer().ok()?).await.ok()?;
    Some(js_sys::Uint8Array::new(&buffer).to_vec())
}

/// `?open=<url>`: fetches a model into the in-memory file system and opens it at start
/// (links, and the only way to drive the app in automated browser tests).
#[cfg(target_arch = "wasm32")]
async fn web_open_from_url() -> Option<PathBuf> {
    let search = web_sys::window()?.location().search().ok()?;
    let url = search.trim_start_matches('?').split('&').find_map(|kv| kv.strip_prefix("open="))?.to_owned();
    let bytes = fetch_bytes(&url).await?;
    let name = url.rsplit('/').next().unwrap_or("model");
    let path = PathBuf::from("/upload").join(name);
    let _ = slicer::remote::remember_source(&path, &url, &bytes);
    paths::vfs::put(&path, bytes);
    web_crm::remember(&url, &path);
    Some(path)
}

/// Browser persistence: the in-memory FS is loaded from / saved to IndexedDB (`window.slicenvStore`,
/// defined in index.html). Saving runs every 2 s when something was written.
#[cfg(target_arch = "wasm32")]
async fn web_restore_fs() {
    use wasm_bindgen::JsCast as _;
    let Some(store) = web_sys::window().and_then(|w| js_sys::Reflect::get(&w, &"slicenvStore".into()).ok()) else {
        return;
    };
    if store.is_undefined() {
        return;
    }
    let load: js_sys::Function = js_sys::Reflect::get(&store, &"load".into()).unwrap().unchecked_into();
    if let Ok(promise) = load.call0(&store)
        && let Ok(value) = wasm_bindgen_futures::JsFuture::from(js_sys::Promise::from(promise)).await
    {
        // [local blob, newer server blob?]: later ones win.
        for blob in js_sys::Array::from(&value).iter() {
            paths::vfs::restore(&js_sys::Uint8Array::new(&blob).to_vec());
        }
    }
    let start: js_sys::Function = js_sys::Reflect::get(&store, &"start".into()).unwrap().unchecked_into();
    let _ = start.call1(&store, &js_sys::Uint8Array::from(paths::vfs::snapshot_sync().as_slice()));
    wasm_bindgen_futures::spawn_local(async move {
        let save: js_sys::Function = js_sys::Reflect::get(&store, &"save".into()).unwrap().unchecked_into();
        let mut saved = paths::vfs::generation();
        loop {
            gloo_timers_sleep(2000).await;
            let now = paths::vfs::generation();
            if now != saved {
                saved = now;
                let _ = save.call2(
                    &store,
                    &js_sys::Uint8Array::from(paths::vfs::snapshot().as_slice()),
                    &js_sys::Uint8Array::from(paths::vfs::snapshot_sync().as_slice()),
                );
            }
        }
    });
}

#[cfg(target_arch = "wasm32")]
async fn gloo_timers_sleep(ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        web_sys::window().unwrap().set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms).unwrap();
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
}

/// Asks the slicing server (`slicenv-web-server`, same origin) for its engine and profiles and
/// installs them as a virtual engine: `slicer` then runs jobs remotely (`slicer::remote`).
#[cfg(target_arch = "wasm32")]
async fn web_install_remote_engine() -> Option<()> {
    use std::io::Read as _;
    let base = web_download::web_base();
    let reply = fetch_bytes(&format!("{base}/api/engine")).await?;
    let reply: serde_json::Value = serde_json::from_slice(&reply).ok()?;
    let kind = reply["kind"].as_str()?.to_owned();
    paths::vfs::put("/web-engine/engine.json", serde_json::to_vec(&reply["info"]).ok()?);
    paths::vfs::put("/web-engine/defaults.json", fetch_bytes(&format!("{base}/api/defaults")).await?);
    let tgz = fetch_bytes(&format!("{base}/profiles.tar.gz")).await?;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(tgz.as_slice()));
    for entry in archive.entries().ok()? {
        let mut entry = entry.ok()?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let name = entry.path().ok()?.to_string_lossy().into_owned();
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).ok()?;
        paths::vfs::put(format!("/web-engine/profiles/{name}"), bytes);
    }
    let (engine_var, root_var) = match kind.as_str() {
        "orca" => ("ORCA_SLICER", "ORCA_PROFILE_ROOT"),
        _ => ("BAMBU_STUDIO", "SLICENV_PROFILE_ROOT"),
    };
    let binary = format!("/web-engine/bin/{kind}");
    paths::vfs::put(&binary, b"remote".to_vec());
    // The server's engine is the only one: write the selection fresh, whatever an old state said.
    let _ = paths::vfs::put(
        paths::config_dir().join("engines.json"),
        serde_json::to_vec(&serde_json::json!({"active": {"kind": kind, "path": binary}})).ok()?,
    );
    paths::set_var(engine_var, binary);
    paths::set_var(root_var, "/web-engine/profiles");
    Some(())
}

fn run_app(
    renderer: Renderer,
    library_dir: Option<PathBuf>,
    open_file: Option<PathBuf>,
    cloud: device::CloudLink,
    cloud_shutdown: device::CloudShutdown,
) {
    #[cfg(not(target_arch = "wasm32"))]
    let app = application();
    #[cfg(target_arch = "wasm32")]
    let app = gpui_platform::single_threaded_web();
    app
        .with_assets(assets::Assets)
        .run(move |cx: &mut App| {
            // Windows: AppUserModelID процесу — той самий, що в ярлику Inno Setup
            // (packaging/windows/slicenv.iss), інакше закріплений ярлик і вікно на панелі
            // завдань не зливаються в одну кнопку. Іконку вікна gpui бере з ресурсу ID 1 (build.rs).
            #[cfg(target_os = "windows")]
            cx.set_app_identity(APP_ID, "Slicenv");
            gpui_component::init(cx);
            theme::apply(cx);
            let prefs = preferences::Preferences::load().unwrap_or_default();
            theme::refresh(prefs.theme, prefs.omarchy_font, cx);
            // Як у Bambu Studio: Ctrl+R — нарізати, Ctrl+S — зберегти, Del — видалити.
            cx.bind_keys([
                gpui::KeyBinding::new("ctrl-,", OpenPreferences, None),
                gpui::KeyBinding::new("ctrl-s", SaveProject, None),
                gpui::KeyBinding::new("ctrl-shift-s", SaveProjectAs, None),
                gpui::KeyBinding::new("ctrl-z", UndoProject, Some("Workspace && !Input")),
                gpui::KeyBinding::new("ctrl-shift-z", RedoProject, Some("Workspace && !Input")),
                gpui::KeyBinding::new("ctrl-y", RedoProject, Some("Workspace && !Input")),
                gpui::KeyBinding::new("ctrl-o", OpenFile, None),
                gpui::KeyBinding::new("ctrl-n", NewProject, None),
                gpui::KeyBinding::new("ctrl-w", CloseFile, Some("Workspace")),
                gpui::KeyBinding::new("ctrl-tab", NextTab, Some("Workspace")),
                gpui::KeyBinding::new("ctrl-shift-tab", PreviousTab, Some("Workspace")),
                gpui::KeyBinding::new("ctrl-pagedown", NextTab, Some("Workspace")),
                gpui::KeyBinding::new("ctrl-pageup", PreviousTab, Some("Workspace")),
                gpui::KeyBinding::new("ctrl-q", QuitApplication, None),
                gpui::KeyBinding::new("ctrl-1", GoHome, None),
                gpui::KeyBinding::new("ctrl-2", GoPrepare, None),
                gpui::KeyBinding::new("ctrl-3", GoPreview, None),
                gpui::KeyBinding::new("ctrl-4", GoProject, None),
                gpui::KeyBinding::new("ctrl-5", GoDevices, None),
                // Не в текстових полях: Delete там стирає символи, а не вибраний об’єкт.
                gpui::KeyBinding::new("delete", DeleteSelected, Some("Workspace && !Input")),
                gpui::KeyBinding::new("ctrl-d", DuplicateSelected, Some("Workspace && !Input")),
                gpui::KeyBinding::new("ctrl-a", SelectAll, Some("Workspace && !Input")),
                gpui::KeyBinding::new("ctrl-shift-d", DeleteAll, Some("Workspace && !Input")),
                gpui::KeyBinding::new("ctrl-g", MergeAssembly, Some("Workspace")),
                gpui::KeyBinding::new("ctrl-shift-g", SplitAssembly, Some("Workspace")),
                gpui::KeyBinding::new("ctrl-r", SliceNow, None),
                gpui::KeyBinding::new("f5", RefreshLibrary, Some("Workspace")),
                gpui::KeyBinding::new("q", AutoOrient, Some("Workspace && !Input")),
                gpui::KeyBinding::new("ctrl-b", ToggleLeftDock, None),
                gpui::KeyBinding::new("ctrl-alt-b", ToggleRightDock, None),
                gpui::KeyBinding::new("escape", CloseModal, Some("Workspace")),
                gpui::KeyBinding::new("enter", WizardNext, Some("Wizard && !Input")),
                gpui::KeyBinding::new("alt-left", WizardBack, Some("Wizard")),
                gpui::KeyBinding::new("alt-right", WizardNext, Some("Wizard")),
            ]);

            let bounds = Bounds::centered(None, size(px(1560.), px(940.)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Slicenv".into()),
                        // Windows: без системного заголовка, як у Zed. Перетягування, подвійний
                        // клік і кнопки вікна дає TitleBar з gpui-component через
                        // WindowControlArea (HTCAPTION/HTMINBUTTON/… у WM_NCHITTEST). На Linux
                        // рамка клієнтська (WindowDecorations::Client), на macOS лишаємо системну.
                        appears_transparent: cfg!(target_os = "windows"),
                        ..Default::default()
                    }),
                    app_id: Some(APP_ID.into()),
                    window_decorations: Some(WindowDecorations::Client),
                    // Linux: поле під тінь і кути вікна поза заокругленням прозорі — крізь них
                    // видно стільницю. Деінде рамку малює система.
                    window_background: if cfg!(target_os = "linux") {
                        WindowBackgroundAppearance::Transparent
                    } else {
                        WindowBackgroundAppearance::Opaque
                    },
                    window_min_size: Some(size(px(960.), px(600.))),
                    ..Default::default()
                },
                |window, cx| {
                    let workspace = cx.new(|cx| {
                        let mut workspace =
                            Workspace::new(renderer, library_dir, cloud, window, cx);
                        if let Some(path) = open_file {
                            workspace.open(path, window, cx);
                        }
                        workspace
                    });
                    // Фон поверхні малює Workspace (із заокругленими кутами в шкірі GNOME):
                    // квадратний фон Root стирчав би з-під круглої рамки.
                    cx.new(|cx| Root::new(workspace, window, cx).bg(gpui::transparent_black()))
                },
            )
            .expect("не відкрилось вікно");
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            cx.activate(true);
        });
    drop(cloud_shutdown);
}

pub fn shorten_home(path: &Path) -> String {
    // `~` — домовленість Unix; на Windows вийшло б `~/AppData\Roaming\…`.
    if cfg!(windows) {
        return path.display().to_string();
    }
    let home = Some(paths::home_dir()).filter(|h| !h.as_os_str().is_empty());
    match home.and_then(|h| path.strip_prefix(h).ok().map(Path::to_path_buf)) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// 1431825 → «1 431 825».
pub fn group_digits(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push('\u{202f}');
        }
        out.push(c);
    }
    out
}
