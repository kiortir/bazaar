//! Слушатель создаётся по явному разрешению. Закрытие профиля уничтожает
//! его вместе с локальными секретами и открытыми страницами.
use super::{App, Duration, Instant};
use crate::{
    meetings::agents::Server,
    ui::screens::meetings::agents::{Action, Panel},
};

#[derive(Default)]
pub(super) struct State {
    panel: Option<Panel>,
    server: Option<Server>,
    check_at: Option<Instant>,
}

impl State {
    pub fn open(&mut self) {
        self.panel = Some(Panel::default());
    }
    pub fn close_panel(&mut self) {
        self.panel = None;
    }
    pub fn prune(&mut self) {
        if self.server.is_none() || self.check_at.is_some_and(|at| at > Instant::now()) {
            return;
        }
        self.check_at = Some(Instant::now() + Duration::from_secs(1));
        let active = self.server.as_ref().map(Server::active).unwrap_or_default();
        if let Some(panel) = &mut self.panel {
            panel.issued = panel
                .issued
                .take()
                .filter(|secret| active.iter().any(|a| a.id == secret.id));
        }
        if active.is_empty() {
            self.server = None;
        }
    }
}

impl App {
    pub(super) fn show_agents(&mut self, ui: &mut egui::Ui) -> bool {
        if self.devices.history.agents.panel.is_none() {
            return false;
        }
        let runtime = self.rt().handle().clone();
        let pump = &mut self.devices.history;
        let state = &mut pump.agents;
        let Some(panel) = &mut state.panel else { return false };
        let active = state.server.as_ref().map(Server::active).unwrap_or_default();
        let verified = !pump.offline && pump.error.is_none() && pump.snapshot.synced_ms > 0;
        match panel.show(ui, &pump.snapshot, &active, verified) {
            Some(Action::Connect) => {
                let config = state.server.as_ref().and_then(|server| {
                    let root = dirs::data_local_dir()?.join(kiotalk_core::APP_NAME);
                    let exe = std::env::current_exe().ok()?;
                    let issued = panel.issued.as_ref()?;
                    server.connect_mcp(&root, issued).ok()?;
                    Some(serde_json::json!({"command":exe.to_str()?,"args":["--mcp",issued.id]}).to_string())
                });
                panel.error = if let Some(config) = config {
                    ui.ctx().copy_text(config);
                    Some("Настройки MCP скопированы.")
                } else {
                    Some("Не удалось сохранить настройки MCP в профиле Windows.")
                };
            }
            Some(Action::Close) => state.close_panel(),
            Some(Action::Revoke(id)) => {
                if let Some(server) = &state.server {
                    server.revoke(&id);
                    if server.active().is_empty() {
                        state.server = None;
                    }
                }
                panel.issued = panel.issued.take().filter(|i| i.id != id);
            }
            Some(Action::Issue(scope)) if verified => {
                let Some(source) = &pump.source else { return true };
                if state.server.is_none() {
                    state.server = Server::start(source.clone(), self.settings.session_token.clone(), &runtime).ok();
                }
                panel.issued = state.server.as_ref().and_then(|s| s.issue(scope).ok());
                panel.error = panel
                    .issued
                    .is_none()
                    .then_some("Не удалось выдать доступ. Проверьте выбранные права и количество активных разрешений.");
            }
            _ => (),
        }
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        true
    }
}
