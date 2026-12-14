//! Каждый сервер имеет свой набор разрешений.
use super::{Access, Action, QueueSettings, ServerBrief, button};
fn time(ui: &mut egui::Ui, label: &str, value: &mut u16) {
    let mut hours = (*value / 60).min(23);
    let mut minutes = *value % 60;
    ui.horizontal(|ui| {
        ui.label(label);
        ui.add(egui::DragValue::new(&mut hours).range(0..=23).suffix(" ч"));
        ui.add(egui::DragValue::new(&mut minutes).range(0..=59).suffix(" мин"));
    });
    *value = hours * 60 + minutes;
}

pub(super) fn edit(
    ui: &mut egui::Ui,
    p: &mut QueueSettings,
    servers: &[ServerBrief],
    access: Access,
) -> Option<Action> {
    ui.label("Одновременно обрабатывается одна запись. Настройки действуют только на этом компьютере.");
    if access == Access::Team {
        ui.small("Для получения звука компьютеры видят сетевые адреса друг друга. Для помощи команде нужны назначение администратора и ваше согласие до начала встречи.");
    } else if access.direct() {
        ui.small(
            "Для получения звука компьютеры видят сетевые адреса друг друга. Помощь команды отключена на сервере.",
        );
    } else {
        ui.small("Прямая передача отключена на сервере. Доступны только записи с этого компьютера.");
    }
    for s in servers {
        ui.separator();
        ui.strong(&s.name);
        let m = p.teams.entry(s.id.clone()).or_default();
        ui.checkbox(&mut m.own, "Мои записи");
        ui.add_enabled_ui(access.direct(), |ui| {
            ui.checkbox(&mut m.participant, "Встречи, в которых я участвовал");
        });
        ui.add_enabled_ui(access == Access::Team, |ui| {
            ui.checkbox(&mut m.helper, "Помогать команде");
        });
    }
    if servers.is_empty() {
        ui.label("Нет доступных серверов.");
    }
    ui.separator();
    ui.strong("Нагрузка и время работы");
    ui.checkbox(&mut p.pause_calls, "Пауза во время звонка");
    ui.checkbox(&mut p.pause_load, "Пауза при высокой нагрузке");
    ui.checkbox(&mut p.idle_only, "Только после пяти минут бездействия");
    let mut active = p.schedule.is_some();
    if ui.checkbox(&mut active, "По расписанию · местное время").changed() {
        p.schedule = active.then_some([1320, 420]);
    }
    if let Some([a, b]) = &mut p.schedule {
        time(ui, "Начало", a);
        time(ui, "Окончание", b);
        if a == b {
            ui.label("Выберите разное время начала и окончания.");
            return None;
        }
        if a > b {
            ui.small("Окончание на следующий день.");
        }
    }
    button(ui, "Сохранить настройки").clicked().then_some(Action::Save)
}
