//! wasm32: сервер MCP (HTTP/stdio, tokio) у браузері неможливий; стан порожній.
use gpui::{Context, Window};

use crate::workspace::Workspace;

pub struct Server {
    pub port: u16,
}

#[derive(Default)]
pub struct State {
    pub server: Option<Server>,
    pub task: Option<gpui::Task<()>>,
    pub token: String,
    pub error: Option<String>,
}

impl Workspace {
    pub(crate) fn restart_mcp(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.mcp.error = Some("MCP недоступний у браузері".into());
        cx.notify();
    }
}
