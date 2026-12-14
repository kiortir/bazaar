//! Состояния для визуальной приёмки. Экран не получает клиент, ключи и пути.
use super::{Browser, Snapshot, View, access, agents};
use crate::{
    api::ServerBrief,
    recognition::catalog::install::Inventory,
    ui::screens::{queue, recognition},
};

#[derive(Clone, Copy)]
pub enum Screen {
    List,
    Agent,
    Available,
    Mine,
    Options,
    NoModule,
    Legacy,
    Retry,
    Restore,
    Original,
}

impl Screen {
    pub fn draw(self, ui: &mut egui::Ui, data: &Snapshot, teams: &[ServerBrief]) {
        match self {
            Self::Agent => {
                agents::Panel::default().show(ui, data, &[], true);
            }
            Self::Available | Self::Mine | Self::Options => {
                let mut panel = queue::Panel {
                    tab: match self {
                        Self::Mine => queue::Tab::Mine,
                        Self::Options => queue::Tab::Options,
                        _ => queue::Tab::Available,
                    },
                    ..Default::default()
                };
                panel.show(ui, teams, crate::recognition::queue::Access::Team);
            }
            Self::NoModule | Self::Legacy => {
                let mut panel = recognition::Panel::default();
                panel.receive(Ok(Inventory {
                    current: None,
                    rollback: None,
                    choices: Vec::new(),
                    latest: None,
                    free: 4_000_000_000,
                    adapters: Vec::new(),
                    expired: false,
                    blocked: false,
                    cached: false,
                }));
                if matches!(self, Self::Legacy) {
                    panel.local = Some(recognition::local::State::Ready {
                        text: format!(
                            "{}\n\n00:00:01 Анна — Начинаем?\n00:00:02 Борис — Да, я здесь.",
                            recognition::local::APPROXIMATE
                        ),
                        message: None,
                    });
                }
                panel.show(ui, None, true);
            }
            Self::List | Self::Retry | Self::Restore | Self::Original => {
                let mut panel = Browser {
                    queue_enabled: true,
                    agents_enabled: true,
                    ..Default::default()
                };
                if !matches!(self, Self::List) {
                    panel.open(data.rows.keys().next().cloned());
                    let mut controls = access::Panel::default();
                    controls.revision_retry = true;
                    controls.direct = true;
                    if matches!(self, Self::Original) {
                        controls.allowed = Some(std::collections::HashMap::default());
                    }
                    panel.access = Some(controls);
                }
                panel.show(
                    ui,
                    &View {
                        snapshot: data,
                        offline: false,
                        busy: false,
                        error: None,
                    },
                );
            }
        }
    }
}
