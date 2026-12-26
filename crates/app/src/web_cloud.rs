//! Browser build: Bambu Cloud account and "Send to printer" dialog, native gpui views that talk to
//! the gateway of the slicing server (`/api/cloud/*`). The token never reaches the browser.
use std::time::Duration;

use gpui::{
    Context, Entity, FontWeight, Hsla, IntoElement, Render, SharedString, WeakEntity, Window, div,
    prelude::*, px, rgb,
};
use gpui_component::input::{Input, InputEvent, InputState};
use serde_json::{Value, json};
use web_time::Instant;

use crate::{
    i18n::tr,
    theme::zed,
    ui::{self, IconName, Toggle as _},
    widgets,
    workspace::Workspace,
};

const RESEND_AFTER: Duration = Duration::from_secs(30);

// ---- fetch to the gateway ----

/// `fetch` on the page's own origin. The future is Send (result travels through a channel).
fn request(method: &'static str, path: String, body: Option<Vec<u8>>) -> impl std::future::Future<Output = Result<Value, String>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    wasm_bindgen_futures::spawn_local(async move {
        let _ = tx.send(fetch(method, &path, body).await);
    });
    async move { rx.await.unwrap_or_else(|_| Err("cancelled".into())) }
}

async fn fetch(method: &str, path: &str, body: Option<Vec<u8>>) -> Result<Value, String> {
    use wasm_bindgen::JsCast as _;
    let js = |e: wasm_bindgen::JsValue| format!("{e:?}");
    let init = web_sys::RequestInit::new();
    init.set_method(method);
    let headers = web_sys::Headers::new().map_err(js)?;
    if let Some(token) = paths::env("SLICENV_SLICE_TOKEN").and_then(|t| t.into_string().ok()) {
        headers.set("Authorization", &format!("Bearer {token}")).map_err(js)?;
    }
    if let Some(b) = &body {
        init.set_body(&js_sys::Uint8Array::from(b.as_slice()));
        headers.set("Content-Type", "application/json").map_err(js)?;
    }
    init.set_headers(&headers);
    let window = web_sys::window().ok_or("no window")?;
    let response: web_sys::Response =
        wasm_bindgen_futures::JsFuture::from(window.fetch_with_str_and_init(&format!("{}/api/cloud/{path}", crate::web_download::web_base()), &init))
            .await
            .map_err(|_| tr("Немає зв’язку із сервером"))?
            .dyn_into()
            .map_err(js)?;
    let text = wasm_bindgen_futures::JsFuture::from(response.text().map_err(js)?).await.map_err(js)?;
    let text = text.as_string().unwrap_or_default();
    let json: Value = serde_json::from_str(&text).unwrap_or_default();
    if response.ok() {
        return Ok(json);
    }
    Err(match json["error"].as_str() {
        Some(e) => e.to_owned(),
        None if response.status() == 401 => tr("Сервер не прийняв токен (відкрийте сторінку з #token=…)"),
        None => format!("HTTP {}", response.status()),
    })
}

// ---- small widgets ----

fn muted(text: impl Into<SharedString>) -> gpui::Div {
    div().text_xs().text_color(zed().text_muted).whitespace_normal().child(text.into())
}

fn section(title: &str) -> gpui::Div {
    div().pt(px(6.)).text_xs().font_weight(FontWeight::MEDIUM).text_color(zed().text_muted).child(tr(title))
}

fn field(entity: &Entity<InputState>, window: &Window, cx: &gpui::App) -> gpui::Div {
    widgets::field(entity, Input::new(entity), window, cx).h(px(28.))
}

fn banner(icon: IconName, color: Hsla, text: impl Into<SharedString>) -> gpui::Div {
    div()
        .flex()
        .items_start()
        .gap(px(8.))
        .p(px(10.))
        .rounded(px(6.))
        .bg(color.opacity(0.08))
        .border_1()
        .border_color(color.opacity(0.3))
        .text_sm()
        .child(div().pt(px(2.)).child(ui::icon(icon).text_color(color)))
        .child(div().flex_1().min_w_0().whitespace_normal().text_color(zed().text).child(text.into()))
}

/// `RRGGBBAA` (or `RRGGBB`) from the printer / slice info.
fn parse_color(hex: &str) -> Option<Hsla> {
    parse_rgb(hex).map(|c| rgb(u32::from(c[0]) << 16 | u32::from(c[1]) << 8 | u32::from(c[2])).into())
}

fn parse_rgb(hex: &str) -> Option<[u8; 3]> {
    let h = hex.trim().trim_start_matches('#');
    let v = u32::from_str_radix(h.get(..6)?, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

fn swatch(color: Option<Hsla>) -> gpui::Div {
    let z = zed();
    div().flex_none().size(px(12.)).rounded_full().border_1().border_color(z.border).bg(color.unwrap_or(z.element))
}

// ---- account ----

#[derive(Clone, PartialEq)]
pub struct Printer {
    pub id: String,
    pub name: String,
    pub model: String,
    pub online: bool,
}

#[derive(Clone, PartialEq)]
pub struct Slot {
    /// Global slot as Bambu expects it: ams_id * 4 + tray_id, 254 = external spool.
    pub value: i32,
    pub label: String,
    pub kind: String,
    pub color: Option<Hsla>,
    pub rgb: Option<[u8; 3]>,
    /// Percent left, when the printer reports it.
    pub remain: Option<u8>,
}

#[derive(Clone, PartialEq)]
pub enum Ams {
    Idle,
    Loading,
    Ready(Vec<Slot>),
    Failed(String),
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Loading,
    SignedOut,
    SigningIn,
    SignedIn,
}

pub struct Account {
    stage: Stage,
    email: Entity<InputState>,
    code: Entity<InputState>,
    token: Entity<InputState>,
    /// Some after "Send code": the code field is shown; the time gates "Send again".
    sent_at: Option<Instant>,
    sending: bool,
    show_token: bool,
    error: Option<String>,
    pub printers: Vec<Printer>,
    pub selected: usize,
    pub ams: Ams,
    /// Bumps whenever `ams` changes, so the print dialog knows to recompute its mapping.
    pub ams_rev: u32,
    /// From /api/cloud/status: the server-side Bambu plugin is missing / failed to load.
    plugin_problem: Option<String>,
    studio_session: bool,
    crm_account: bool,
    _subs: Vec<gpui::Subscription>,
}

impl Account {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = |placeholder: &str, masked: bool, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(tr(placeholder)).masked(masked))
        };
        let email = input("E-mail акаунта Bambu", false, window, cx);
        let code = input("Код із листа", false, window, cx);
        let token = input("Токен доступу (з вашого браузера)", true, window, cx);
        let mut subs = Vec::new();
        for (entity, which) in [(&email, 0), (&code, 1), (&token, 2)] {
            subs.push(cx.subscribe_in(entity, window, move |this, _, e: &InputEvent, _, cx| {
                if matches!(e, InputEvent::PressEnter { .. }) {
                    match which {
                        0 => this.send_code(cx),
                        1 => this.login(cx),
                        _ => this.use_token(cx),
                    }
                }
            }));
        }
        let mut this = Self {
            stage: Stage::Loading,
            email,
            code,
            token,
            sent_at: None,
            sending: false,
            show_token: false,
            error: None,
            printers: Vec::new(),
            selected: 0,
            ams: Ams::Idle,
            ams_rev: 0,
            plugin_problem: None,
            studio_session: false,
            crm_account: false,
            _subs: subs,
        };
        this.refresh(cx);
        this
    }

    pub fn signed_in(&self) -> bool {
        self.stage == Stage::SignedIn
    }

    pub fn printer(&self) -> Option<&Printer> {
        self.printers.get(self.selected)
    }

    /// Asks the gateway whether there is a session and loads the printers.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let status = request("GET", "status".into(), None).await;
            let printers = match &status {
                Ok(s) if s["logged_in"] == true => Some(request("GET", "printers".into(), None).await),
                _ => None,
            };
            this.update(cx, |this, cx| {
                if let Ok(s) = &status {
                    let p = &s["plugin"];
                    this.studio_session = s["studio_session_available"] == true;
                    this.crm_account = s["crm_available"] == true;
                    if let Some(n) = s["note"].as_str() {
                        this.error = Some(n.to_owned());
                    }
                    this.plugin_problem = match p["state"].as_str() {
                        Some("missing") => Some(tr("El servidor no encuentra el plugin de red de Bambu Lab: instálalo en el servidor o actívalo con --allow-plugin-download.")),
                        Some("error") => Some(format!("{} {}", tr("El plugin de Bambu no se pudo cargar en el servidor:"), p["error"].as_str().unwrap_or_default())),
                        _ => None,
                    };
                }
                match (status, printers) {
                    (Err(e), _) => {
                        this.stage = Stage::SignedOut;
                        this.error = Some(e);
                    }
                    (Ok(_), None) => this.stage = Stage::SignedOut,
                    (Ok(_), Some(Err(e))) => {
                        this.stage = Stage::SignedOut;
                        this.error = Some(e);
                    }
                    (Ok(_), Some(Ok(list))) => {
                        this.stage = Stage::SignedIn;
                        this.error = None;
                        this.set_printers(&list);
                        this.read_ams(cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn set_printers(&mut self, list: &Value) {
        let s = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        self.printers = list
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| Printer { id: s(&p["id"]), name: s(&p["name"]), model: s(&p["model"]), online: p["online"] == true })
            .collect();
        // Default: the first printer that is online.
        self.selected = self.printers.iter().position(|p| p.online).unwrap_or(0);
    }

    fn send_code(&mut self, cx: &mut Context<Self>) {
        let email = self.email.read(cx).value().trim().to_owned();
        if self.sending || email.is_empty() {
            return;
        }
        self.sending = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let r = request("POST", "login".into(), Some(json!({"email": email}).to_string().into_bytes())).await;
            this.update(cx, |this, cx| {
                this.sending = false;
                match r {
                    Ok(_) => {
                        this.sent_at = Some(Instant::now());
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(RESEND_AFTER).await;
                            this.update(cx, |_, cx| cx.notify()).ok();
                        })
                        .detach();
                    }
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn login(&mut self, cx: &mut Context<Self>) {
        let (email, code) = (self.email.read(cx).value().trim().to_owned(), self.code.read(cx).value().trim().to_owned());
        if self.stage == Stage::SigningIn || code.is_empty() {
            return;
        }
        self.sign_in("login", json!({"email": email, "code": code}), cx);
    }

    fn use_token(&mut self, cx: &mut Context<Self>) {
        let token = self.token.read(cx).value().trim().to_owned();
        if self.stage == Stage::SigningIn || token.is_empty() {
            return;
        }
        self.sign_in("token", json!({"token": token}), cx);
    }

    fn sign_in(&mut self, path: &'static str, body: Value, cx: &mut Context<Self>) {
        self.stage = Stage::SigningIn;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let r = request("POST", path.into(), Some(body.to_string().into_bytes())).await;
            this.update(cx, |this, cx| match r {
                Ok(_) => this.refresh(cx),
                Err(e) => {
                    this.stage = Stage::SignedOut;
                    this.error = Some(e);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn logout(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let _ = request("POST", "logout".into(), Some(b"{}".to_vec())).await;
            this.update(cx, |this, cx| {
                this.stage = Stage::SignedOut;
                this.printers.clear();
                this.ams = Ams::Idle;
                this.sent_at = None;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Reads the AMS of the selected printer through the cloud MQTT (only if it is online).
    pub fn read_ams(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.printer().filter(|p| p.online).cloned() else {
            self.ams = Ams::Idle;
            self.ams_rev += 1;
            return;
        };
        self.ams = Ams::Loading;
        self.ams_rev += 1;
        let id = p.id.clone();
        cx.spawn(async move |this, cx| {
            let r = request("GET", format!("ams?dev={id}"), None).await;
            this.update(cx, |this, cx| {
                // The user may have picked another printer meanwhile.
                if this.printer().map(|p| p.id.as_str()) != Some(id.as_str()) {
                    return;
                }
                this.ams = match r {
                    Ok(v) => Ams::Ready(slots_from(&v)),
                    Err(e) => Ams::Failed(e),
                };
                this.ams_rev += 1;
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }
}

/// `remain` comes as a number or a string; -1 means the printer does not know.
fn remain_of(v: &Value) -> Option<u8> {
    v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).filter(|r| (0..=100).contains(r)).map(|r| r as u8)
}

fn slots_from(v: &Value) -> Vec<Slot> {
    let mut out = Vec::new();
    for unit in v["ams"]["ams"].as_array().into_iter().flatten() {
        let unit_id: i32 = unit["id"].as_str().and_then(|s| s.parse().ok()).or(unit["id"].as_i64().map(|n| n as i32)).unwrap_or(0);
        for tray in unit["tray"].as_array().into_iter().flatten() {
            let tray_id: i32 = tray["id"].as_str().and_then(|s| s.parse().ok()).or(tray["id"].as_i64().map(|n| n as i32)).unwrap_or(0);
            let kind = tray["tray_type"].as_str().unwrap_or_default().to_owned();
            let hex = tray["tray_color"].as_str().filter(|_| !kind.is_empty());
            out.push(Slot {
                value: unit_id * 4 + tray_id,
                label: format!("AMS {}-{}", unit_id + 1, tray_id + 1),
                color: hex.and_then(parse_color),
                rgb: hex.and_then(parse_rgb),
                remain: remain_of(&tray["remain"]),
                kind,
            });
        }
    }
    if v["vt_tray"].is_object() {
        let hex = v["vt_tray"]["tray_color"].as_str().filter(|_| v["vt_tray"]["tray_type"].as_str().is_some_and(|t| !t.is_empty()));
        out.push(Slot {
            value: 254,
            label: tr("Зовнішня котушка"),
            kind: v["vt_tray"]["tray_type"].as_str().unwrap_or_default().to_owned(),
            color: hex.and_then(parse_color),
            rgb: hex.and_then(parse_rgb),
            remain: remain_of(&v["vt_tray"]["remain"]),
        });
    }
    out
}

impl Render for Account {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let z = zed();
        let mut body = div().flex().flex_col().gap(px(8.)).w_full().min_w_0();
        match self.stage {
            Stage::Loading => {
                body = body.child(
                    div().flex().items_center().gap(px(8.)).child(ui::spinner("wc-load")).child(muted(tr("Перевіряю вхід у Bambu Cloud…"))),
                );
            }
            Stage::SigningIn => {
                body = body.child(
                    div().flex().items_center().gap(px(8.)).child(ui::spinner("wc-signing")).child(muted(tr("Входжу…"))),
                );
            }
            Stage::SignedOut => {
                let code_sent = self.sent_at.is_some();
                let studio = self.studio_session;
                let crm = self.crm_account;
                let can_resend = self.sent_at.is_none_or(|t| t.elapsed() >= RESEND_AFTER);
                body = body
                    .children(self.plugin_problem.clone().map(|p| banner(IconName::CircleAlert, z.warning, p)))
                    .child(muted(tr("Увійдіть в акаунт Bambu: на пошту прийде код. Токен лишається на сервері, у браузер не потрапляє.")))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(div().flex_1().min_w_0().child(field(&self.email, window, cx)))
                            .child(
                                ui::accent_button(
                                    "wc-send-code",
                                    IconName::Mail,
                                    tr(if code_sent { "Надіслати ще раз" } else { "Надіслати код" }),
                                    can_resend && !self.sending,
                                )
                                .when(can_resend && !self.sending, |b| b.on_click(cx.listener(|this, _, _, cx| this.send_code(cx)))),
                            ),
                    )
                    .when(self.sending, |d| {
                        d.child(div().flex().items_center().gap(px(8.)).child(ui::spinner("wc-sending")).child(muted(tr("Надсилаю код…"))))
                    })
                    .when(code_sent, |d| {
                        d.child(muted(tr("Код надіслано. Якщо листа немає — перевірте «Спам». Новий код робить попередній недійсним.")))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(div().flex_1().min_w_0().child(field(&self.code, window, cx)))
                                    .child(
                                        ui::accent_button("wc-login", IconName::Check, tr("Увійти"), true)
                                            .on_click(cx.listener(|this, _, _, cx| this.login(cx))),
                                    ),
                            )
                    })
                    .when(crm, |d| {
                        d.child(div().flex().child(
                            ui::accent_button("wc-crm", IconName::User, tr("Використати акаунт Bambu з CRM"), true)
                                .on_click(cx.listener(|this, _, _, cx| this.sign_in("crm", json!({}), cx))),
                        ))
                    })
                    .when(studio, |d| {
                        d.child(div().flex().child(
                            ui::ghost_button("wc-studio", Some(IconName::User), tr("Використати сесію Bambu Studio цього комп’ютера"))
                                .on_click(cx.listener(|this, _, _, cx| this.sign_in("studio", json!({}), cx))),
                        ))
                    })
                    .child(
                        div().flex().child(
                            ui::ghost_button(
                                "wc-token-toggle",
                                Some(IconName::KeyRound),
                                tr(if self.show_token { "Сховати токен" } else { "Вставити токен замість коду" }),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_token = !this.show_token;
                                cx.notify();
                            })),
                        ),
                    )
                    .when(self.show_token, |d| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(div().flex_1().min_w_0().child(field(&self.token, window, cx)))
                                .child(
                                    ui::accent_button("wc-use-token", IconName::Check, tr("Використати"), true)
                                        .on_click(cx.listener(|this, _, _, cx| this.use_token(cx))),
                                ),
                        )
                    });
            }
            Stage::SignedIn => {
                body = body
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(ui::icon(IconName::CircleCheck).text_color(z.success))
                            .child(div().flex_1().text_sm().child(tr("Підключено до Bambu Cloud")))
                            .child(
                                ui::ghost_button("wc-logout", Some(IconName::LogOut), tr("Вийти"))
                                    .on_click(cx.listener(|this, _, _, cx| this.logout(cx))),
                            ),
                    )
                    .child(section("Принтер"));
                if self.printers.is_empty() {
                    body = body.child(muted(tr("У цьому акаунті немає принтерів.")));
                }
                for (i, p) in self.printers.iter().enumerate() {
                    let selected = i == self.selected;
                    let name = if p.name.is_empty() { p.id.clone() } else { p.name.clone() };
                    body = body.child(
                        widgets::radio(("wc-printer", i), selected, false)
                            .w_full()
                            .p(px(8.))
                            .gap(px(8.))
                            .rounded(crate::theme::radius())
                            .border_1()
                            .border_color(if selected { z.accent_border } else { z.border_variant })
                            .child(
                                div()
                                    .flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(div().truncate().child(name))
                                    .child(muted(p.model.clone()))
                                    .child(div().flex_1())
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(if p.online { z.printer_green } else { z.text_placeholder })
                                            .child(tr(if p.online { "У мережі" } else { "Офлайн" })),
                                    ),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.selected != i {
                                    this.selected = i;
                                    this.read_ams(cx);
                                }
                                cx.notify();
                            })),
                    );
                }
                body = body.child(match &self.ams {
                    Ams::Idle => muted(tr(if self.printer().is_some_and(|p| p.online) { "" } else { "Принтер офлайн: AMS не прочитати." })),
                    Ams::Loading => div().flex().items_center().gap(px(8.)).child(ui::spinner("wc-ams")).child(muted(tr("Читаю AMS…"))),
                    Ams::Failed(e) => banner(IconName::CircleAlert, z.warning, format!("{} {e}", tr("AMS не прочитано:"))),
                    Ams::Ready(slots) => div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.))
                        .child(muted(tr("AMS:")))
                        .children(slots.iter().map(|s| {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .text_xs()
                                .child(swatch(s.color))
                                .child(format!("{} {}", s.label, if s.kind.is_empty() { tr("порожньо") } else { s.kind.clone() }))
                        }))
                        .child(
                            ui::ghost_button("wc-ams-refresh", Some(IconName::RefreshCw), tr("Оновити"))
                                .on_click(cx.listener(|this, _, _, cx| this.read_ams(cx))),
                        ),
                });
            }
        }
        if let Some(e) = &self.error {
            body = body.child(banner(IconName::CircleAlert, z.error, e.clone()));
        }
        body
    }
}

// ---- send to printer ----

pub struct Filament {
    pub id: usize,
    pub kind: String,
    pub color: Option<Hsla>,
    pub rgb: Option<[u8; 3]>,
    pub grams: f32,
}

pub struct PrintJob {
    pub bytes: Vec<u8>,
    pub plate: u32,
    pub name: String,
    pub filaments: Vec<Filament>,
    pub minutes: u64,
    pub grams: f32,
}

enum Outcome {
    Idle,
    Sending,
    Done(String),
    Failed(String),
}

#[derive(Clone, Copy, PartialEq)]
struct Options {
    bed_leveling: bool,
    flow_cali: bool,
    vibration_cali: bool,
    timelapse: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { bed_leveling: true, flow_cali: true, vibration_cali: true, timelapse: false }
    }
}

/// Options remembered per printer (`print-options.json` in the config dir, which the account sync carries).
fn options_file() -> std::path::PathBuf {
    paths::config_dir().join("print-options.json")
}

fn load_options(printer: &str) -> Options {
    let all: Value = paths::fs::read(options_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let o = &all[printer];
    let d = Options::default();
    Options {
        bed_leveling: o["bed_leveling"].as_bool().unwrap_or(d.bed_leveling),
        flow_cali: o["flow_cali"].as_bool().unwrap_or(d.flow_cali),
        vibration_cali: o["vibration_cali"].as_bool().unwrap_or(d.vibration_cali),
        timelapse: o["timelapse"].as_bool().unwrap_or(d.timelapse),
    }
}

fn save_options(printer: &str, o: Options) {
    let mut all: Value = paths::fs::read(options_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({}));
    all[printer] = json!({"bed_leveling": o.bed_leveling, "flow_cali": o.flow_cali, "vibration_cali": o.vibration_cali, "timelapse": o.timelapse});
    if let Some(dir) = options_file().parent() {
        let _ = paths::fs::create_dir_all(dir);
    }
    let _ = paths::fs::write(options_file(), all.to_string());
}

pub struct PrintDialog {
    account: Entity<Account>,
    workspace: WeakEntity<Workspace>,
    job: std::rc::Rc<PrintJob>,
    /// Per filament: index into the AMS slots (`None`: nothing usable).
    map: Vec<Option<usize>>,
    /// Slots chosen by hand; kept when the AMS is refreshed.
    manual: Vec<Option<usize>>,
    map_rev: u32,
    /// Filament whose slot picker is open.
    picking: Option<usize>,
    /// The person already accepted the warnings.
    confirmed: bool,
    options: Options,
    options_for: String,
    options_open: bool,
    outcome: Outcome,
}

fn haves(slots: &[Slot]) -> Vec<slicer::ams_match::Have> {
    slots.iter().map(|s| slicer::ams_match::Have { kind: s.kind.clone(), rgb: s.rgb, remain: s.remain, external: s.value == 254 }).collect()
}

fn wants(filaments: &[Filament]) -> Vec<slicer::ams_match::Want> {
    filaments.iter().map(|f| slicer::ams_match::Want { kind: f.kind.clone(), rgb: f.rgb }).collect()
}

impl PrintDialog {
    pub fn new(account: Entity<Account>, workspace: WeakEntity<Workspace>, job: PrintJob) -> Self {
        Self {
            account,
            workspace,
            job: job.into(),
            map: Vec::new(),
            manual: Vec::new(),
            map_rev: u32::MAX,
            picking: None,
            confirmed: false,
            options: Options::default(),
            options_for: String::new(),
            options_open: false,
            outcome: Outcome::Idle,
        }
    }

    /// By real colour and material, as one global assignment; hand-picked slots stay.
    fn auto_map(&mut self, slots: &[Slot]) {
        self.manual.resize(self.job.filaments.len(), None);
        for m in &mut self.manual {
            if m.is_some_and(|s| s >= slots.len()) {
                *m = None;
            }
        }
        self.map = slicer::ams_match::assign(&wants(&self.job.filaments), &haves(slots), &self.manual);
        self.confirmed = false;
    }

    fn fits(&self, slots: &[Slot]) -> Vec<Option<slicer::ams_match::Fit>> {
        let (w, h) = (wants(&self.job.filaments), haves(slots));
        self.map.iter().enumerate().map(|(i, s)| s.and_then(|s| Some(slicer::ams_match::fit(w.get(i)?, h.get(s)?)))).collect()
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        let account = self.account.read(cx);
        let (Some(printer), Ams::Ready(slots)) = (account.printer().cloned(), account.ams.clone()) else {
            return self.send_with(None, Vec::new(), cx);
        };
        let max_id = self.job.filaments.iter().map(|f| f.id).max().unwrap_or(1);
        let mut mapping = vec![-1; max_id];
        for (f, choice) in self.job.filaments.iter().zip(&self.map) {
            if let (Some(slot), Some(m)) = (choice.and_then(|c| slots.get(c)), mapping.get_mut(f.id.saturating_sub(1))) {
                *m = slot.value;
            }
        }
        self.send_with(Some(printer), mapping, cx);
    }

    fn send_with(&mut self, printer: Option<Printer>, mapping: Vec<i32>, cx: &mut Context<Self>) {
        let Some(printer) = printer.or_else(|| self.account.read(cx).printer().cloned()) else { return };
        // Without a readable AMS (offline printer or A1 without AMS) everything goes to the external spool.
        let mapping = if mapping.is_empty() { vec![254; self.job.filaments.len().max(1)] } else { mapping };
        let o = self.options;
        let opts = json!({
            "name": self.job.name,
            "plate": self.job.plate,
            "use_ams": mapping.iter().any(|&v| v >= 0 && v != 254),
            "ams_mapping": mapping,
            "timelapse": o.timelapse,
            "bed_leveling": o.bed_leveling,
            "flow_cali": o.flow_cali,
            "vibration_cali": o.vibration_cali,
        });
        let path = format!("print?dev={}&opts={}", crate::bambu_connect::encode_component(&printer.id), crate::bambu_connect::encode_component(&opts.to_string()));
        let bytes = self.job.bytes.clone();
        self.outcome = Outcome::Sending;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let r = request("POST", path, Some(bytes)).await;
            this.update(cx, |this, cx| {
                this.outcome = match r {
                    Ok(v) => Outcome::Done(match v["printer_reply"].as_str() {
                        Some(s) => s.to_owned(),
                        None if v["printer_reply"].is_null() => tr("Принтер не відповів, але завдання передано в хмару."),
                        None => v["printer_reply"].to_string(),
                    }),
                    Err(e) => Outcome::Failed(e),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.workspace.update(cx, |ws, cx| ws.close_modal(cx)).ok();
    }

    /// One slot as a compact cell: colour, name, material and what is left.
    fn slot_cell(s: &Slot, tint: Hsla) -> gpui::Div {
        let z = zed();
        let empty = s.kind.is_empty() && s.value != 254;
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .min_w_0()
            .child(big_swatch(s.color, 22.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(div().text_sm().truncate().text_color(tint).child(s.label.clone()))
                    .child(div().text_xs().truncate().text_color(z.text_muted).child(if empty {
                        tr("порожньо")
                    } else {
                        match s.remain {
                            Some(r) => format!("{} · {r}%", s.kind),
                            None => s.kind.clone(),
                        }
                    })),
            )
    }

    fn rows(&mut self, slots: &[Slot], fits: &[Option<slicer::ams_match::Fit>], sending: bool, cx: &mut Context<Self>) -> gpui::Div {
        use slicer::ams_match::{Fit, colour_name};
        let z = zed();
        let mut col = div().flex().flex_col().gap(px(4.));
        for (fi, f) in self.job.filaments.iter().enumerate() {
            let chosen = self.map.get(fi).copied().flatten().and_then(|i| slots.get(i));
            let fit = fits.get(fi).copied().flatten();
            let (icon, tone, note) = match (chosen, fit) {
                (None, _) => (IconName::CircleX, z.error, tr("Немає придатного слота")),
                (_, Some(Fit::Good)) | (_, None) => (IconName::CircleCheck, z.success, String::new()),
                (Some(s), Some(Fit::Colour(_))) => (
                    IconName::TriangleAlert,
                    z.warning,
                    crate::tr_format!(
                        "Слот: {slot}, філамент: {want}",
                        slot = tr(colour_name(s.rgb.unwrap_or([0; 3]))),
                        want = tr(colour_name(f.rgb.unwrap_or([0; 3])))
                    ),
                ),
                (_, Some(Fit::Material)) => (IconName::CircleX, z.error, tr("Матеріал не збігається")),
                (_, Some(Fit::Empty)) => (IconName::CircleX, z.error, tr("Слот порожній")),
            };
            let open = self.picking == Some(fi);
            let manual = self.manual.get(fi).copied().flatten().is_some();
            col = col.child(
                div()
                    .id(("wc-row", fi))
                    .flex()
                    .flex_col()
                    .rounded(crate::theme::radius())
                    .border_1()
                    .border_color(if open { z.accent_border } else { z.border_variant })
                    .child(
                        div()
                            .id(("wc-row-head", fi))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .p(px(8.))
                            .cursor_pointer()
                            .hover(|d| d.bg(z.element_hover))
                            .child(big_swatch(f.color, 30.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .w(px(96.))
                                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(format!("{} {}", f.id, f.kind)))
                                    .child(div().text_xs().text_color(z.text_muted).child(format!("{:.1} g", f.grams))),
                            )
                            .child(ui::icon(IconName::ArrowRight).text_color(z.text_placeholder))
                            .child(match chosen {
                                Some(s) => Self::slot_cell(s, z.text).flex_1(),
                                None => div().flex_1().text_sm().text_color(z.error).child(tr("Оберіть слот")),
                            })
                            .child(div().flex().flex_col().items_end().max_w(px(150.)).child(ui::icon(icon).text_color(tone)).when(!note.is_empty(), |d| d.child(div().text_xs().text_color(tone).text_right().child(note.clone()))))
                            .child(ui::icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }).text_color(z.text_placeholder))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.picking = if this.picking == Some(fi) { None } else { Some(fi) };
                                cx.notify();
                            })),
                    )
                    .when(open && !sending, |d| d.child(self.picker(fi, slots, manual, cx))),
            );
        }
        col
    }

    /// Compact grid of the slots: one row per AMS unit (up to four slots), the external spool apart.
    fn picker(&self, fi: usize, slots: &[Slot], _manual: bool, cx: &mut Context<Self>) -> gpui::Div {
        let z = zed();
        let mut grid = div().flex().flex_col().gap(px(4.)).p(px(8.)).border_t_1().border_color(z.border_variant);
        let mut units: Vec<(i32, Vec<usize>)> = Vec::new();
        for (si, s) in slots.iter().enumerate() {
            let unit = if s.value == 254 { -1 } else { s.value / 4 };
            match units.iter_mut().find(|(u, _)| *u == unit) {
                Some((_, v)) => v.push(si),
                None => units.push((unit, vec![si])),
            }
        }
        let chosen = self.map.get(fi).copied().flatten();
        for (unit, members) in units {
            grid = grid.child(div().flex().gap(px(4.)).children(members.into_iter().map(|si| {
                let s = &slots[si];
                let on = chosen == Some(si);
                let empty = s.kind.is_empty() && s.value != 254;
                div()
                    .id(("wc-cell", fi * 100 + si))
                    .w_1_4()
                    .min_w_0()
                    .p(px(6.))
                    .rounded(crate::theme::radius())
                    .border_1()
                    .border_color(if on { z.accent_border } else { z.border_variant })
                    .when(on, |d| d.bg(z.element_selected))
                    .when(!empty, |d| d.cursor_pointer().hover(|d| d.bg(z.element_hover)))
                    .child(Self::slot_cell(s, if empty { z.text_placeholder } else { z.text }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(m) = this.manual.get_mut(fi) {
                            *m = Some(si);
                        }
                        if let Ams::Ready(slots) = this.account.read(cx).ams.clone() {
                            this.auto_map(&slots);
                        }
                        this.picking = None;
                        cx.notify();
                    }))
            })));
            let _ = unit;
        }
        grid
    }
}

fn big_swatch(color: Option<Hsla>, size: f32) -> gpui::Div {
    let z = zed();
    div().flex_none().size(px(size)).rounded(px(5.)).border_1().border_color(z.border).bg(color.unwrap_or(z.element))
}

impl Render for PrintDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use slicer::ams_match::Fit;
        let z = zed();
        let (signed_in, ams, ams_rev, printer) = {
            let a = self.account.read(cx);
            (a.signed_in(), a.ams.clone(), a.ams_rev, a.printer().cloned())
        };
        if let Some(p) = &printer
            && self.options_for != p.id
        {
            self.options = load_options(&p.id);
            self.options_for = p.id.clone();
        }
        if let Ams::Ready(slots) = &ams
            && (self.map_rev != ams_rev || self.map.len() != self.job.filaments.len())
        {
            self.auto_map(slots);
            self.map_rev = ams_rev;
        }
        let job = self.job.clone();
        let facts = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(12.))
            .text_xs()
            .text_color(z.text_muted)
            .child(div().flex().items_center().gap(px(4.)).child(ui::icon(IconName::Clock)).child(duration_text(job.minutes)))
            .child(div().flex().items_center().gap(px(4.)).child(ui::icon(IconName::Disc)).child(format!("{:.1} g", job.grams)));
        let card = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(10.))
            .rounded(crate::theme::radius())
            .bg(z.element)
            .border_1()
            .border_color(z.border_variant)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().truncate().text_sm().font_weight(FontWeight::MEDIUM).child(job.name.clone()))
                    .child(muted(format!("{} {}", tr("Пластина"), job.plate))),
            )
            .child(facts);

        let mut body = div().flex().flex_col().p(px(14.)).gap(px(8.)).child(card).child(self.account.clone());

        let finished = matches!(self.outcome, Outcome::Done(_));
        let sending = matches!(self.outcome, Outcome::Sending);
        // Blocking: a filament without a slot or on an empty tray. Warnings only ask for a confirmation.
        let (mut blocked, mut warnings) = (false, 0usize);
        if signed_in && printer.is_some() {
            if let Ams::Ready(slots) = &ams
                && !slots.is_empty()
                && !job.filaments.is_empty()
            {
                let fits = self.fits(slots);
                let (mut colour, mut material) = (0usize, 0usize);
                for (i, f) in fits.iter().enumerate() {
                    match f {
                        _ if self.map.get(i).copied().flatten().is_none() => blocked = true,
                        Some(Fit::Empty) => blocked = true,
                        Some(Fit::Colour(_)) => colour += 1,
                        Some(Fit::Material) => material += 1,
                        _ => {}
                    }
                }
                warnings = colour + material;
                let summary = if blocked {
                    (IconName::CircleX, z.error, tr("Є філамент без придатного слота"))
                } else if warnings == 0 {
                    (IconName::CircleCheck, z.success, tr("Усе збігається"))
                } else {
                    let mut parts = Vec::new();
                    if colour > 0 {
                        parts.push(crate::tr_format!("{n} філаментів з іншим кольором", n = colour));
                    }
                    if material > 0 {
                        parts.push(crate::tr_format!("{n} з іншим матеріалом", n = material));
                    }
                    (IconName::TriangleAlert, z.warning, parts.join(", "))
                };
                body = body
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(ui::icon(summary.0).text_color(summary.1))
                            .child(div().flex_1().text_sm().text_color(summary.1).child(summary.2))
                            .child(
                                ui::ghost_button("wc-automatch", Some(IconName::Wand), tr("Авто-підбір"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.manual.iter_mut().for_each(|m| *m = None);
                                        if let Ams::Ready(slots) = this.account.read(cx).ams.clone() {
                                            this.auto_map(&slots);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                ui::ghost_button("wc-reset", Some(IconName::RotateCcw), tr("Скинути")).on_click(cx.listener(|this, _, _, cx| {
                                    this.manual.iter_mut().for_each(|m| *m = None);
                                    this.picking = None;
                                    this.options = Options::default();
                                    if !this.options_for.is_empty() {
                                        save_options(&this.options_for, this.options);
                                    }
                                    if let Ams::Ready(slots) = this.account.read(cx).ams.clone() {
                                        this.auto_map(&slots);
                                    }
                                    cx.notify();
                                })),
                            ),
                    )
                    .child(self.rows(slots, &fits, sending, cx));
            }
            // Print options: grouped and collapsed, remembered per printer.
            let o = self.options;
            let on = |b: bool| if b { tr("так") } else { tr("ні") };
            let summary = format!(
                "{} {} · {} {} · {} {} · {} {}",
                tr("Стіл"),
                on(o.bed_leveling),
                tr("потік"),
                on(o.flow_cali),
                tr("вібрації"),
                on(o.vibration_cali),
                tr("таймлапс"),
                on(o.timelapse)
            );
            body = body.child(
                div()
                    .id("wc-opts-head")
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .pt(px(6.))
                    .cursor_pointer()
                    .child(ui::icon(if self.options_open { IconName::ChevronDown } else { IconName::ChevronRight }).text_color(z.text_placeholder))
                    .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(z.text_muted).child(tr("Параметри друку")))
                    .child(div().flex_1().min_w_0().truncate().text_xs().text_color(z.text_placeholder).child(summary))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.options_open = !this.options_open;
                        cx.notify();
                    })),
            );
            if self.options_open {
                let toggle = |id: &'static str, label: &'static str, on: bool, set: fn(&mut Options, bool), cx: &mut Context<Self>| {
                    widgets::checkbox(id, on, sending || finished).h(px(28.)).child(tr(label)).on_click(cx.listener(move |this, _, _, cx| {
                        set(&mut this.options, !on);
                        if !this.options_for.is_empty() {
                            save_options(&this.options_for, this.options);
                        }
                        cx.notify();
                    }))
                };
                body = body.child(div().flex().flex_wrap().children(
                    [
                        toggle("wc-level", "Вирівнювання столу", o.bed_leveling, |t, v| t.bed_leveling = v, cx),
                        toggle("wc-flow", "Калібрування потоку", o.flow_cali, |t, v| t.flow_cali = v, cx),
                        toggle("wc-vib", "Калібрування вібрацій", o.vibration_cali, |t, v| t.vibration_cali = v, cx),
                        toggle("wc-timelapse", "Таймлапс", o.timelapse, |t, v| t.timelapse = v, cx),
                    ]
                    .into_iter()
                    .map(|t| div().w_1_2().min_w_0().child(t)),
                ));
            }
        }
        body = match &self.outcome {
            Outcome::Idle => body,
            Outcome::Sending => body.child(
                div().flex().items_center().gap(px(8.)).child(ui::spinner("wc-upload")).child(muted(tr("Вивантажую в Bambu Cloud і надсилаю на принтер…"))),
            ),
            Outcome::Done(reply) => body.child(banner(IconName::CircleCheck, z.success, format!("{} {reply}", tr("Принтер відповів:")))),
            Outcome::Failed(e) => body.child(banner(IconName::CircleAlert, z.error, e.clone())),
        };

        let ready = signed_in && printer.as_ref().is_some_and(|p| p.online) && !sending && !finished && !blocked;
        let needs_confirm = warnings > 0 && !self.confirmed;
        let label = if needs_confirm { tr("Підтвердити й друкувати") } else { tr("Друкувати") };
        let footer = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                ui::ghost_button("wc-cancel", None, tr(if finished { "Закрити" } else { "Скасувати" }))
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            )
            .when(!finished, |d| {
                d.child(
                    ui::accent_button("wc-print", if needs_confirm { IconName::TriangleAlert } else { IconName::Printer }, label, ready).when(ready, |b| {
                        b.on_click(cx.listener(move |this, _, _, cx| {
                            if needs_confirm {
                                this.confirmed = true;
                                cx.notify();
                            } else {
                                this.send(cx);
                            }
                        }))
                    }),
                )
            })
            .into_any_element();
        widgets::modal("Надіслати на друк", 620., body, Some(footer))
    }
}

fn duration_text(minutes: u64) -> String {
    if minutes >= 60 { format!("{} h {} min", minutes / 60, minutes % 60) } else { format!("{minutes} min") }
}

// ---- hooks used by the rest of the app ----

struct Shared(Entity<Account>);
impl gpui::Global for Shared {}

/// The single account view shared by the wizard, the printers screen and the print dialog.
pub fn shared(window: &mut Window, cx: &mut gpui::App) -> Entity<Account> {
    if let Some(s) = cx.try_global::<Shared>() {
        return s.0.clone();
    }
    let e = cx.new(|cx| Account::new(window, cx));
    cx.set_global(Shared(e.clone()));
    e
}

impl Workspace {
    /// "Send to printer" in the browser: native dialog; the sliced package comes from the virtual file system.
    pub fn open_web_print_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        use std::io::Read as _;
        let crate::workspace::SliceState::Done(out) = &self.slice_state else { return false };
        let Some(plate) = self.plate_to_slice() else { return false };
        let Some(bytes) = paths::vfs::get(&out.gcode_3mf) else { return false };
        let mut filaments = Vec::new();
        if let Ok(mut zip) = zip::ZipArchive::new(std::io::Cursor::new(&bytes))
            && let Ok(mut f) = zip.by_name("Metadata/slice_info.config")
        {
            let mut xml = String::new();
            let _ = f.read_to_string(&mut xml);
            for tag in xml.split("<filament ").skip(1) {
                let tag = tag.split('>').next().unwrap_or("");
                let tag = format!(" {tag}");
                let attr = |k: &str| tag.split(&format!(" {k}=\"")).nth(1).and_then(|r| r.split('"').next()).unwrap_or("").to_owned();
                filaments.push(Filament {
                    id: attr("id").parse().unwrap_or(filaments.len() + 1),
                    kind: attr("type"),
                    color: parse_color(&attr("color")),
                    rgb: parse_rgb(&attr("color")),
                    grams: attr("used_g").parse().unwrap_or(0.0),
                });
            }
        }
        let name = self.model_name.to_string();
        let job = PrintJob {
            bytes,
            plate,
            name: name.trim_end_matches(".3mf").trim_end_matches(".stl").to_owned(),
            filaments,
            minutes: out.print_time.as_secs() / 60,
            grams: out.filament_grams as f32,
        };
        let account = shared(window, cx);
        account.update(cx, |a, cx| a.refresh(cx));
        let me = cx.entity().downgrade();
        let dialog = cx.new(|_| PrintDialog::new(account, me, job));
        self.open_modal(std::rc::Rc::new(move |_, _, _| dialog.clone().into_any_element()), window, cx);
        true
    }
}
