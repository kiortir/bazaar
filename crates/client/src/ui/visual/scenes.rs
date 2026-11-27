//! Каталог сцен «экран × состояние» и общий прогон (спека, разделы 3 и 6).
pub(crate) mod connect;
pub(crate) mod lobby;
pub(crate) mod room;
pub(crate) mod servers;
pub(crate) mod shell;

use crate::ui::visual::accept::{no_overlaps, report, text_boxes, text_fits_container, within_viewport};
use crate::ui::visual::harness::{VisualHarness, viewport_rect};

/// Замыкание отрисовки одного кадра сцены.
/// («почему»: без алиаса поле `Scene::ui` ловит pedantic `type_complexity` —
/// гейт неснимаемый; алиас — решение, предложенное самим линтом.)
type DrawScene = Box<dyn FnMut(&mut egui::Ui) + 'static>;

/// Сцена: имя, замыкание отрисовки, allowlist наложений (спека, разделы 3 и 7).
pub(crate) struct Scene {
    pub name: &'static str,
    /// Собирает состояние и возвращает замыкание отрисовки.
    pub ui: fn() -> DrawScene,
    /// Пары текстов, которым разрешено пересекаться.
    pub allowed_overlaps: &'static [(&'static str, &'static str)],
}

/// Полный каталог сцен: тесты и галерея берут отсюда (спека, раздел 6).
pub(crate) fn inventory() -> Vec<Scene> {
    let mut scenes = Vec::new();
    scenes.extend(servers::inventory());
    scenes.extend(connect::inventory());
    scenes.extend(lobby::inventory());
    scenes.extend(room::inventory());
    scenes.extend(shell::inventory());
    scenes
}

/// Прогон сцены: кадры, правила, снапшот (спека, разделы 4, 7, 8).
pub(crate) fn run_scene(scene: &Scene) {
    let mut harness = VisualHarness::scene(scene.name, (scene.ui)());
    harness.run();
    let texts = text_boxes(&harness.shapes());
    let mut violations = no_overlaps(&texts, scene.allowed_overlaps);
    violations.extend(text_fits_container(&texts));
    violations.extend(within_viewport(&texts, viewport_rect()));
    let report = report(&violations);
    assert!(report.is_empty(), "сцена `{}`: нарушения правил:\n{report}", scene.name);
    harness.snapshot();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Имена сцен уникальны и с нужным префиксом (спека, раздел 12).
    #[test]
    fn scene_names_are_unique_and_prefixed_by_screen() {
        let names: Vec<&str> = inventory().iter().map(|s| s.name).collect();
        assert!(!names.is_empty(), "реестр пуст");
        let mut sorted = names.clone();
        sorted.sort_unstable();
        let before = names.len();
        sorted.dedup();
        assert_eq!(before, sorted.len(), "дубликаты имён сцен");
        for name in &names {
            let known = ["servers_", "connect_", "lobby_", "room_", "shell_"];
            assert!(
                known.iter().any(|p| name.starts_with(p)),
                "сцена `{name}` без префикса экрана"
            );
        }
    }

    /// Все сцены экрана servers.
    #[test]
    fn visual_servers_scenes() {
        for scene in inventory().iter().filter(|s| s.name.starts_with("servers_")) {
            run_scene(scene);
        }
    }

    /// Все сцены экрана connect («Добавить сервер» и проверка ссылки).
    #[test]
    fn visual_connect_scenes() {
        for scene in inventory().iter().filter(|s| s.name.starts_with("connect_")) {
            run_scene(scene);
        }
    }

    /// Все сцены экрана лобби.
    #[test]
    fn visual_lobby_scenes() {
        for scene in inventory().iter().filter(|s| s.name.starts_with("lobby_")) {
            run_scene(scene);
        }
    }

    /// Все сцены экрана комнаты.
    #[test]
    fn visual_room_scenes() {
        for scene in inventory().iter().filter(|s| s.name.starts_with("room_")) {
            run_scene(scene);
        }
    }

    /// Все сцены сайдбара: список с occupant'ами, меню сервера, popover «Имя».
    #[test]
    fn visual_shell_scenes() {
        for scene in inventory().iter().filter(|s| s.name.starts_with("shell_")) {
            run_scene(scene);
        }
    }
}
