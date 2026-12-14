//! Каталог сцен «экран × состояние» и общий прогон (спека, разделы 3 и 6).
pub mod lobby;
pub mod login;
#[cfg(windows)]
mod meetings;
pub mod room;
pub mod servers;
pub mod shell;
#[cfg(windows)]
mod transcription;

use crate::accept::{no_overlaps, report, text_boxes, text_fits_container, within_viewport};
use crate::harness::{LOGIN_VIEWPORT, NARROW_VIEWPORT, VIEWPORT, VisualHarness, login_viewport_rect, viewport_rect};

/// Замыкание отрисовки одного кадра сцены.
/// («почему»: без алиаса поле `Scene::ui` ловит pedantic `type_complexity` —
/// гейт неснимаемый; алиас — решение, предложенное самим линтом.)
type DrawScene = Box<dyn FnMut(&mut egui::Ui) + 'static>;

/// Как сцена доходит до устоявшегося кадра (спека, раздел 8).
pub enum Settle {
    /// Прогон до остановки анимаций: харнесс шагает, пока кадр просит немедленную
    /// перерисовку, и останавливается на первом отложенном запросе.
    Run,
    /// Фиксированное число кадров. Для сцен с бесконечной анимацией: спиннер строки
    /// состояния просит перерисовку каждый кадр, и прогон до остановки не кончается
    /// никогда; фиксированное число шагов даёт детерминированный кадр для снапшота.
    Steps(usize),
}

/// Сцена: имя, замыкание отрисовки, доводка кадра, allowlist наложений (спека, разделы 3 и 7).
pub struct Scene {
    pub name: &'static str,
    /// Собирает состояние и возвращает замыкание отрисовки.
    pub ui: fn() -> DrawScene,
    /// Доводка до устоявшегося кадра (см. `Settle`).
    pub settle: Settle,
    /// Пары текстов, которым разрешено пересекаться.
    pub allowed_overlaps: &'static [(&'static str, &'static str)],
}

/// Вьюпорт и его прямоугольник по имени сцены: окна входа («Вход», «Ваши серверы»)
/// рисуются в 760×600 (У5 5.1), остальные экраны — в 1280×800 (спека, раздел 6).
fn viewport_of(name: &str) -> (egui::Vec2, egui::Rect) {
    if name.starts_with("login_") {
        (LOGIN_VIEWPORT, login_viewport_rect())
    } else {
        (VIEWPORT, viewport_rect())
    }
}

/// Полный каталог сцен: тесты и галерея берут отсюда (спека, раздел 6).
pub fn inventory() -> Vec<Scene> {
    let mut scenes = Vec::new();
    scenes.extend(servers::inventory());
    scenes.extend(login::inventory());
    scenes.extend(lobby::inventory());
    scenes.extend(room::inventory());
    scenes.extend(shell::inventory());
    #[cfg(windows)]
    scenes.extend(meetings::inventory());
    #[cfg(windows)]
    scenes.extend(transcription::inventory());
    scenes
}

/// Доводит сцену до устоявшегося кадра по её `settle`.
fn settle_scene(harness: &mut VisualHarness, scene: &Scene) {
    match scene.settle {
        Settle::Run => harness.run(),
        Settle::Steps(steps) => harness.inner().run_steps(steps),
    }
}

/// Прогон сцены: кадры, правила, снапшот (спека, разделы 4, 7, 8).
pub fn run_scene(scene: &Scene) {
    let (size, rect) = viewport_of(scene.name);
    let mut harness = VisualHarness::scene_at(scene.name, (scene.ui)(), size);
    settle_scene(&mut harness, scene);
    let texts = text_boxes(&harness.shapes());
    let mut violations = no_overlaps(&texts, scene.allowed_overlaps);
    violations.extend(text_fits_container(&texts));
    violations.extend(within_viewport(&texts, rect));
    let report = report(&violations);
    assert!(report.is_empty(), "сцена `{}`: нарушения правил:\n{report}", scene.name);
    harness.snapshot();
}

/// Узкий прогон сцены (приёмка v2): те же правила в 800×600, без снапшота —
/// эталоны не растут, вёрстка на маленьком окне держится правилами.
pub fn run_scene_narrow(scene: &Scene) {
    let mut harness = VisualHarness::scene_at(scene.name, (scene.ui)(), NARROW_VIEWPORT);
    settle_scene(&mut harness, scene);
    let texts = text_boxes(&harness.shapes());
    let mut violations = no_overlaps(&texts, scene.allowed_overlaps);
    violations.extend(text_fits_container(&texts));
    violations.extend(within_viewport(&texts, crate::harness::narrow_viewport_rect()));
    let report = report(&violations);
    assert!(
        report.is_empty(),
        "сцена `{}` на 800×600: нарушения правил:\n{report}",
        scene.name
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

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
            let known = [
                "login_",
                "servers_",
                "lobby_",
                "room_",
                "shell_",
                "meetings_",
                "transcription_",
            ];
            assert!(
                known.iter().any(|p| name.starts_with(p)),
                "сцена `{name}` без префикса экрана"
            );
        }
    }

    /// Все сцены окон входа: «Вход» и «Ваши серверы» в 760×600.
    #[test]
    fn visual_login_scenes() {
        run_screen("login_");
    }

    /// Все сцены окон входа на узком вьюпорте (приёмка v2).
    #[test]
    fn visual_login_scenes_narrow() {
        run_screen_narrow("login_");
    }

    /// Все сцены экрана servers.
    #[test]
    fn visual_servers_scenes() {
        run_screen("servers_");
    }

    /// Все сцены экрана servers на узком вьюпорте (приёмка v2).
    #[test]
    fn visual_servers_scenes_narrow() {
        run_screen_narrow("servers_");
    }

    #[cfg(windows)]
    #[test]
    fn visual_transcription() {
        run_screen_narrow("transcription_");
        run_screen("transcription_");
    }

    #[cfg(windows)]
    #[test]
    fn visual_meetings() {
        run_screen_narrow("meetings_");
        run_screen("meetings_");
    }

    /// Все сцены экрана лобби.
    #[test]
    fn visual_lobby_scenes() {
        run_screen("lobby_");
    }

    /// Все сцены экрана лобби на узком вьюпорте (приёмка v2).
    #[test]
    fn visual_lobby_scenes_narrow() {
        run_screen_narrow("lobby_");
    }

    /// Все сцены экрана комнаты.
    #[test]
    fn visual_room_scenes() {
        run_screen("room_");
    }

    /// Все сцены экрана комнаты на узком вьюпорте (приёмка v2).
    #[test]
    fn visual_room_scenes_narrow() {
        run_screen_narrow("room_");
    }

    /// Все сцены сайдбара: список с occupant'ами, меню сервера, popover «Имя».
    #[test]
    fn visual_shell_scenes() {
        run_screen("shell_");
    }

    /// Все сцены сайдбара на узком вьюпорте (приёмка v2).
    #[test]
    fn visual_shell_scenes_narrow() {
        run_screen_narrow("shell_");
    }

    /// Прогоняет все сцены экрана с заданным префиксом.
    fn run_screen(prefix: &str) {
        for scene in inventory().iter().filter(move |s| s.name.starts_with(prefix)) {
            run_scene(scene);
        }
    }

    /// Узкий прогон всех сцен экрана с заданным префиксом (приёмка v2).
    fn run_screen_narrow(prefix: &str) {
        for scene in inventory().iter().filter(move |s| s.name.starts_with(prefix)) {
            run_scene_narrow(scene);
        }
    }

    /// Галерея: PNG всех сцен + index.html в temp (спека, раздел 9). Прогон
    /// без правил и снапшота — тот же устоявшийся кадр, что видят тесты.
    #[test]
    fn visual_gallery_renders_every_scene_to_temp_album() {
        let scenes = inventory();
        let dir = std::env::temp_dir().join("kiotalk-visual").join("gallery");
        let created = std::fs::create_dir_all(&dir);
        assert!(created.is_ok(), "каталог альбома не создан: {created:?}");
        let mut html = String::from(
            "<!doctype html><meta charset=\"utf-8\"><title>kiotalk — галерея сцен</title>\
             <body style=\"background:#111214;color:#F2F0EB;font-family:sans-serif\">",
        );
        for scene in &scenes {
            let (size, _) = viewport_of(scene.name);
            let mut harness = VisualHarness::scene_at(scene.name, (scene.ui)(), size);
            settle_scene(&mut harness, scene);
            let pixels = harness.inner().render();
            assert!(pixels.is_ok(), "сцена `{}` не отрендерилась: {pixels:?}", scene.name);
            let mut path = dir.clone();
            path.push(format!("{}.png", scene.name));
            // `map` оставил бы Result в Result и `is_ok` не заметил бы неудачу
            // записи; `and_then` схлопывает слои, ошибка — текстом.
            let saved = pixels.and_then(|img| img.save(&path).map_err(|error| error.to_string()));
            assert!(saved.is_ok(), "PNG сцены `{}` не записан: {saved:?}", scene.name);
            let size = std::fs::metadata(&path).map(|meta| meta.len());
            assert!(
                matches!(size, Ok(len) if len > 0),
                "PNG сцены `{}` пуст или отсутствует: {size:?}",
                scene.name
            );
            // Запись в String не может не удаться — `let _ =` законно (conventions, §11).
            let _ = write!(
                html,
                "<figure><figcaption>{}</figcaption><img src=\"{}.png\" \
                 style=\"max-width:100%;image-rendering:pixelated;border:1px solid #333\"></figure>",
                scene.name, scene.name
            );
        }
        html.push_str("</body>");
        let mut index = dir.clone();
        index.push("index.html");
        let write = std::fs::write(&index, html);
        assert!(write.is_ok(), "index.html не записан: {write:?}");
        let text = std::fs::read_to_string(&index);
        assert!(text.is_ok(), "index.html не прочитан: {text:?}");
        for scene in &scenes {
            assert!(
                text.as_deref().is_ok_and(|page| page.contains(scene.name)),
                "index.html без сцены `{}`",
                scene.name
            );
            assert!(
                dir.join(format!("{}.png", scene.name)).exists(),
                "PNG сцены `{}` отсутствует",
                scene.name
            );
        }
    }
}
