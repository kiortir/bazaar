//! Тесты комнаты: раскладка плиток и панелей, шапка, текстуры и прямоугольник показа.
use std::time::{Duration, Instant};

use super::texture::{ARROW_OUTLINE, screen_rect};
use super::*;
use crate::share::cursor;
const WINDOW: egui::Vec2 = egui::vec2(1280.0, 800.0);

fn row(identity: &str, name: &str) -> ParticipantRow {
    ParticipantRow {
        identity: identity.to_string(),
        name: name.to_string(),
        is_self: false,
        speaking: false,
        microphone_on: true,
        screen_on: false,
        screen_codec: String::new(),
    }
}

fn me() -> ParticipantRow {
    ParticipantRow {
        identity: "me".into(),
        name: "Дима".into(),
        is_self: true,
        ..row("", "")
    }
}

/// Анна показывает экран.
fn anna() -> ParticipantRow {
    ParticipantRow {
        screen_on: true,
        screen_codec: "VP9".into(),
        ..row("a", "Анна")
    }
}

fn room() -> Room {
    let info = RoomInfo {
        id: "default".into(),
        name: "Default".into(),
    };
    Room::new(RoomMedia::default(), info, "Штаб".into(), "Дима".into(), false, false)
}

/// Учётная запись пользователя: как в тестах окна (`testkit::account`). Сайдбар
/// рисует по ней строку пользователя (Р14).
fn account() -> Account {
    Account {
        id: "me-id".into(),
        username: "dima".into(),
        display_name: "Дима".into(),
        is_admin: false,
    }
}

/// Нарисованный текст кадра: текст и прямоугольник.
#[derive(Clone)]
struct Drawn {
    text: String,
    rect: egui::Rect,
}

/// Один кадр окна заданного размера с событиями: действия, тексты и фигуры.
fn draw_frame(
    ctx: &egui::Context,
    state: &mut Room,
    size: egui::Vec2,
    events: Vec<egui::Event>,
) -> (Vec<RoomAction>, Vec<Drawn>, Vec<egui::epaint::ClippedShape>) {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
        events,
        ..Default::default()
    };
    let mut actions = Vec::new();
    let mut output = ctx.run_ui(input, |ui| actions = show(ui, ctx, state, &account()));
    let shapes = std::mem::take(&mut output.shapes);
    output.drop_without_applying_deltas();
    let drawn = shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) => Some(Drawn {
                text: text.galley.text().to_string(),
                rect: egui::Rect::from_min_size(text.pos, text.galley.size()),
            }),
            _ => None,
        })
        .collect();
    (actions, drawn, shapes)
}

/// Рисует комнату без ввода; первый кадр раскладывает панели, смотрим второй.
fn show_offscreen(
    ctx: &egui::Context,
    state: &mut Room,
) -> (Vec<RoomAction>, Vec<Drawn>, Vec<egui::epaint::ClippedShape>) {
    show_offscreen_at(ctx, state, WINDOW)
}

fn show_offscreen_at(
    ctx: &egui::Context,
    state: &mut Room,
    size: egui::Vec2,
) -> (Vec<RoomAction>, Vec<Drawn>, Vec<egui::epaint::ClippedShape>) {
    let _ = draw_frame(ctx, state, size, Vec::new());
    draw_frame(ctx, state, size, Vec::new())
}

/// Рисует комнату и возвращает действия и тексты второго кадра.
fn look(ctx: &egui::Context, state: &mut Room) -> (Vec<RoomAction>, Vec<Drawn>) {
    let (actions, drawn, _) = show_offscreen(ctx, state);
    (actions, drawn)
}

fn text(drawn: &[Drawn], s: &str) -> bool {
    drawn.iter().any(|d| d.text == s)
}

fn count(drawn: &[Drawn], s: &str) -> usize {
    drawn.iter().filter(|d| d.text == s).count()
}

/// Прямоугольник кадра среди фигур: фигура с текстурой.
fn image_rect(shapes: &[egui::epaint::ClippedShape]) -> Option<egui::Rect> {
    shapes.iter().find_map(|clipped| match &clipped.shape {
        egui::Shape::Rect(rect) if rect.fill_texture_id() != egui::TextureId::default() => Some(rect.rect),
        _ => None,
    })
}

fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::default(),
    }
}

/// «Нажимает» на текст `label` и возвращает действия кадра с отпусканием.
fn click(ctx: &egui::Context, state: &mut Room, label: &str) -> Vec<RoomAction> {
    let (_, drawn, _) = show_offscreen(ctx, state);
    let target = drawn
        .iter()
        .find(|d| d.text == label)
        .map_or_else(|| panic!("«{label}» не нарисован"), |d| d.rect.center());
    let _ = draw_frame(ctx, state, WINDOW, vec![press(target, true)]);
    draw_frame(ctx, state, WINDOW, vec![press(target, false)]).0
}

/// Кладёт в очередь чужой экран белый кадр: исходный 1920×1080, текстура 64×36.
fn load_screen(ctx: &egui::Context, state: &mut Room) {
    let generation = state.media.frames.generation();
    state.media.frames.replace(
        generation,
        (1920, 1080),
        egui::ColorImage::filled([64, 36], egui::Color32::WHITE),
    );
    state.refresh_textures(ctx);
}

/// То же для своего превью.
fn load_preview(ctx: &egui::Context, state: &mut Room) {
    let generation = state.media.preview.generation();
    state.media.preview.replace(
        generation,
        (1920, 1080),
        egui::ColorImage::filled([64, 36], egui::Color32::WHITE),
    );
    state.refresh_textures(ctx);
}

// ---- чистые функции ----

#[test]
fn content_follows_the_table_of_states() {
    use Content::*;
    let input = |watching, has_frame, failed, sharing, has_preview| ContentInput {
        watching,
        has_frame,
        failed,
        sharing,
        has_preview,
    };
    // Смотрю чужой показ — его экран, даже при своём показе.
    assert_eq!(content(&input(true, true, false, true, true)), Screen);
    assert_eq!(
        content(&input(true, true, true, false, false)),
        Screen,
        "кадр есть — показываем его, отказ не мешает"
    );
    // Кадр ещё не пришёл — плитки (решение 22); экран не принимается — сообщение.
    assert_eq!(content(&input(true, false, false, false, false)), Tiles);
    assert_eq!(content(&input(true, false, true, false, false)), ScreenFailed);
    // Своё превью — только когда чужой экран не смотрится; без своего кадра — плитки.
    assert_eq!(content(&input(false, false, false, true, true)), OwnPreview);
    assert_eq!(content(&input(false, false, false, true, false)), Tiles);
    assert_eq!(
        content(&input(false, true, false, false, false)),
        Tiles,
        "кадр без выбора не показывается"
    );
}

#[test]
fn tile_status_keeps_its_priority() {
    // Приоритет: показывает экран, затем ведёт запись, затем микрофон выключен.
    assert_eq!(tile_status(true, true, false), TileStatus::Showing);
    assert_eq!(tile_status(false, true, false), TileStatus::Recording);
    assert_eq!(tile_status(false, false, false), TileStatus::MicrophoneOff);
    assert_eq!(tile_status(false, false, true), TileStatus::None);
    let texts =
        |showing, recording, microphone_on, is_self| tile_status(showing, recording, microphone_on).text(is_self);
    assert_eq!(texts(true, false, true, false), Some("показывает экран"));
    assert_eq!(texts(true, false, true, true), Some("вы показываете экран"));
    assert_eq!(texts(false, true, true, false), Some("ведёт запись"));
    assert_eq!(texts(false, true, true, true), Some("вы ведёте запись"));
    assert_eq!(texts(false, false, false, false), Some("микрофон выключен"));
    assert_eq!(texts(false, false, true, false), None);
}

#[test]
fn tiles_put_the_user_last_and_count_own_showing() {
    let mut boris = row("b", "Борис");
    boris.microphone_on = false;
    let participants = vec![me(), anna(), boris, row("v", "Вера")];
    // Имя своей плитки — `display_name` комнаты (Р15), не имя из списка участников:
    // в фикстуре они разные, иначе тест не отличил бы источники.
    let names = |sharing: &Sharing, recording: bool| {
        tiles(&participants, sharing, recording, &["Вера".to_string()], "Дима Петров")
            .into_iter()
            .map(|tile| (tile.name, tile.status))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(&Sharing::Idle, false),
        vec![
            ("Анна".to_string(), TileStatus::Showing),
            ("Борис".to_string(), TileStatus::MicrophoneOff),
            ("Вера".to_string(), TileStatus::Recording),
            ("Дима Петров".to_string(), TileStatus::None),
        ],
        "остальные в порядке списка, пользователь последним и по display_name"
    );
    assert_eq!(
        names(&Sharing::Active("Монитор 1".to_string()), true)[3],
        ("Дима Петров".to_string(), TileStatus::Showing),
        "свой показ важнее своей записи"
    );
    assert_eq!(
        names(&Sharing::Starting, true)[3].1,
        TileStatus::Recording,
        "запускающийся показ ещё не показ"
    );
}

/// `apply_name` из профиля (Р15) меняет имя своей плитки, не дожидаясь следующего входа.
#[test]
fn apply_name_renames_the_own_tile() {
    let mut state = room();
    state.apply_name("Дима Петров".into());
    let tiles = tiles(&[me()], &Sharing::Idle, false, &[], &state.display_name);
    assert_eq!(
        tiles[0].name, "Дима Петров",
        "своя плитка — по display_name комнаты, не по имени из сессии"
    );
}

#[test]
fn tile_rows_are_centred() {
    // Основная область 1280 − сайдбар 232 − панель 288 = 760 в ширину.
    let area = egui::Rect::from_min_size(egui::pos2(232.0, 64.0), egui::vec2(760.0, 654.0));
    let four = tile_rects(area, 4);
    assert_eq!(four.len(), 4);
    assert_eq!((four[0].width(), four[0].height()), (136.0, 156.0));
    let row = egui::Rect::from_min_max(four[0].min, four[3].max);
    assert!((row.center().x - area.center().x).abs() < 0.5, "ряд по центру: {row:?}");
    // Стопка центрируется между отступами: 24 сверху и 4 снизу.
    let middle = area.top() + 24.0 + (area.height() - 28.0) * 0.5;
    assert!((row.center().y - middle).abs() < 2.0, "стопка по центру: {row:?}");
    assert!((four[1].left() - four[0].right() - 16.0).abs() < 0.5, "промежуток 16");
    // Шесть плиток: ряд из четырёх и ряд из двух; второй ряд ниже первого и тоже по центру.
    let six = tile_rects(area, 6);
    assert!((six[4].top() - six[0].bottom() - 28.0).abs() < 0.5, "между рядами 28");
    let last = egui::Rect::from_min_max(six[4].min, six[5].max);
    assert!(
        (last.center().x - area.center().x).abs() < 0.5,
        "неполный ряд по центру: {last:?}"
    );
    // Узкая область: по одной в ряду.
    let narrow = tile_rects(
        egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(320.0, 600.0)),
        3,
    );
    assert!(narrow[2].top() > narrow[0].top(), "третья плитка переносится");
}

#[test]
fn header_counts_people_and_names_recorders() {
    assert_eq!(count_line(1), "1 человек в комнате");
    assert_eq!(count_line(2), "2 человека в комнате");
    assert_eq!(count_line(5), "5 человек в комнате");
    assert_eq!(recorders_line(&[]), None, "чужой записи нет — метки нет");
    let names = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(recorders_line(&names(&["Вера"])).as_deref(), Some("Запись ведёт Вера"));
    assert_eq!(
        recorders_line(&names(&["Анна", "Вера"])).as_deref(),
        Some("Запись ведут Анна и Вера")
    );
    assert_eq!(
        screen_hint(Some((1920, 1080)), "VP9").as_deref(),
        Some("1920×1080 · VP9")
    );
    assert_eq!(screen_hint(Some((1920, 1080)), "").as_deref(), Some("1920×1080"));
    assert_eq!(screen_hint(None, "VP9"), None);
}

#[test]
fn record_toast_is_shown_once_per_recording() {
    let names = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
    let mut toasts = RecordToasts::default();
    assert_eq!(
        toasts.update(&names(&["Вера"]), true),
        vec!["Вера".to_string()],
        "пишущий появился"
    );
    // Сообщение повторяется раз в 5 секунд — тост не повторяется.
    for _ in 0..5 {
        assert!(
            toasts.update(&names(&["Вера"]), true).is_empty(),
            "повтор сообщения не даёт тоста"
        );
    }
    assert!(
        toasts
            .update(&names(&["Вера", "Анна"]), true)
            .contains(&"Анна".to_string()),
        "новый пишущий — новый тост"
    );
    // Собственное переподключение: список пустеет и возвращается — молча.
    assert_eq!(toasts.update(&[], false), Vec::<String>::new());
    assert!(
        toasts.update(&names(&["Вера"]), true).is_empty(),
        "после переподключения о прежнем не говорят"
    );
    // Запись закончилась при живой связи и началась снова — тост снова.
    assert_eq!(toasts.update(&[], true), Vec::<String>::new());
    assert_eq!(toasts.update(&names(&["Вера"]), true), vec!["Вера".to_string()]);
}

#[test]
fn share_toast_names_who_stopped_and_skips_reconnects() {
    let mut toasts = ShareToasts::default();
    assert!(
        toasts.update(&[me(), anna()], true).is_empty(),
        "вход в комнату с идущим показом — без тоста"
    );
    assert_eq!(toasts.update(&[me(), anna()], true), Vec::<String>::new());
    // Анна закончила показ.
    assert_eq!(toasts.update(&[me(), row("a", "Анна")], true), vec!["Анна".to_string()]);
    // Анна снова показывает и выходит из комнаты — показ кончился.
    assert_eq!(toasts.update(&[me(), anna()], true), Vec::<String>::new());
    assert_eq!(
        toasts.update(&[me()], true),
        vec!["Анна".to_string()],
        "уход показывающего — конец показа"
    );
    // Собственное переподключение: строки исчезают и возвращаются — тоста нет.
    toasts.update(&[me(), anna()], true);
    assert!(toasts.update(&[], false).is_empty(), "во время переподключения — молча");
    assert!(toasts.update(&[me(), anna()], true).is_empty(), "показывающий вернулся");
}

#[test]
fn people_panel_is_hidden_on_narrow_windows_by_default() {
    assert!(people_default(1280.0), "1280 — открыта");
    assert!(!people_default(1120.0), "до 1120 включительно — скрыта");
    assert!(!people_default(960.0));
}

#[test]
fn own_preview_starts_without_a_frame_and_resumes_after_watching_another_screen() {
    use crate::share::view::PreviewSink;
    use livekit::webrtc::video_frame::I420Buffer;

    let ctx = egui::Context::default();
    let mut state = room();
    state.participants = vec![me(), anna()];
    for (name, width) in [("Монитор 1", 320), ("Окно", 160)] {
        let sink = PreviewSink::new(
            state.media.preview.clone(),
            state.media.preview_target.clone(),
            ctx.clone(),
        );
        let mut buffer = I420Buffer::new_black(width, 90);
        state.sharing = Sharing::Active(name.into());
        let (_, _, shapes) = show_offscreen(&ctx, &mut state);
        assert!(image_rect(&shapes).is_none(), "до первого кадра видны плитки");
        assert!(
            state.media.preview_target.get().is_some(),
            "захват уже знает размер области"
        );
        sink.publish(&mut buffer);
        let (_, _, shapes) = show_offscreen(&ctx, &mut state);
        assert!(image_rect(&shapes).is_some());
        assert_eq!(state.preview.size(), Some((width as usize, 90)));
        let first = state.media.preview.newer(None).expect("первый кадр").serial;

        state.watching = Some("a".into());
        show_offscreen(&ctx, &mut state);
        sink.publish(&mut buffer);
        assert!(state.media.preview.newer(Some(first)).is_none());
        state.watching = None;
        show_offscreen(&ctx, &mut state);
        sink.publish(&mut buffer);
        assert!(state.media.preview.newer(Some(first)).is_some());

        state.sharing = Sharing::Idle;
        state.media.preview.clear();
        show_offscreen(&ctx, &mut state);
        assert_eq!(state.preview.size(), None);
        assert_eq!(state.media.preview_target.get(), None);
    }
}

#[test]
fn preview_is_fed_only_while_it_is_shown() {
    let ctx = egui::Context::default();
    let mut state = room();
    state.media.preview_target.set(Some((320, 180)));
    state.refresh_textures(&ctx);
    assert_eq!(
        state.media.preview_target.get(),
        None,
        "показа нет — цель снята, захват не переводит кадры"
    );
    state.sharing = Sharing::Active("Монитор 1".to_string());
    load_preview(&ctx, &mut state);
    state.media.preview_target.set(Some((320, 180)));
    state.refresh_textures(&ctx);
    assert_eq!(
        state.media.preview_target.get(),
        Some((320, 180)),
        "превью показывается — цель живёт"
    );
    state.watching = Some("a".into());
    state.refresh_textures(&ctx);
    assert_eq!(
        state.media.preview_target.get(),
        None,
        "смотрим чужой экран — своё превью не переводится"
    );
    assert_eq!(state.preview.size(), None, "и его текстура сброшена");
}

#[test]
fn new_choice_resets_the_screen_and_keeps_the_name() {
    let mut state = room();
    state.participants = vec![me(), anna()];
    state.screen_error = Some(("Анна".to_string(), "тик".to_string()));
    state.watching_changed(Some("a".into()));
    assert_eq!(
        state.watched_name.as_deref(),
        Some("Анна"),
        "имя показывающего — для шапки"
    );
    assert_eq!(state.screen_error, None, "новый выбор снимает отказ приёма");
    state.watching_changed(None);
    assert_eq!(
        state.watched_name.as_deref(),
        Some("Анна"),
        "имя прошлого выбора не мешает"
    );
}

// ---- состояния 5.5 без окна ----

#[test]
fn recording_policy_is_visible_before_start_and_to_a_late_participant() {
    let ctx = egui::Context::default();
    let mut state = room();
    let (_, drawn, _) = show_offscreen(&ctx, &mut state);
    assert!(!text(&drawn, SHARED_RECORDING));
    state.shared_recording = true;
    state.recognition_paused = true;
    let (_, drawn, _) = show_offscreen(&ctx, &mut state);
    assert!(text(&drawn, REGISTRATION_ONLY));
    assert!(!text(&drawn, SHARED_RECORDING));
    state.recognition_paused = false;
    let (_, drawn, _) = show_offscreen(&ctx, &mut state);
    assert!(text(&drawn, SHARED_RECORDING));
    state.recorders = vec!["Анна".to_string()];
    let (_, drawn, _) = show_offscreen(&ctx, &mut state);
    assert!(text(&drawn, SHARED_RECORDING));
    assert!(text(&drawn, "Запись ведёт Анна"));
    state.policy_unknown = true;
    let (_, drawn, _) = show_offscreen(&ctx, &mut state);
    assert!(text(&drawn, UNKNOWN_POLICY));
    state.policy_unknown = false;
    state.helpers.push("Вера · 123456789abc".into());
    let (_, drawn, _) = show_offscreen(&ctx, &mut state);
    assert!(text(&drawn, EXTERNAL_RECORDING));
    assert!(text(&drawn, &format!("{HELPERS} (1)")));
    assert!(!text(&drawn, SHARED_RECORDING));
}

/// `#room`: комната без показа.
#[test]
fn room_shows_tiles_header_dock_and_the_people_panel() {
    let ctx = egui::Context::default();
    let mut state = room();
    state.participants = vec![me(), row("a", "Анна"), row("b", "Борис"), row("c", "Вера")];
    let (actions, drawn, shapes) = show_offscreen(&ctx, &mut state);
    assert!(actions.is_empty(), "без кликов действий нет");
    assert!(
        text(&drawn, "Default") && text(&drawn, "4 человека в комнате"),
        "шапка: комната и счёт"
    );
    for label in ["Микрофон", "Показать экран", "Запись", "Выйти"] {
        assert!(text(&drawn, label), "кнопка «{label}» на месте");
    }
    assert!(
        text(&drawn, "Участники") && text(&drawn, "4"),
        "панель участников открыта и считает всех"
    );
    for label in ["Анна", "Борис", "Вера", "Дима", "(вы)", "Дима · @dima"] {
        assert!(text(&drawn, label), "«{label}» не нарисован");
    }
    assert!(
        !text(&drawn, "Закончить показ") && !text(&drawn, "Остановить запись") && !text(&drawn, "Перестать смотреть")
    );
    assert!(!text(&drawn, "показывает экран"), "никто не показывает");
    assert!(image_rect(&shapes).is_none(), "кадра нет");
    // На плитках остальные в порядке списка, пользователь — последним.
    let tile = |name: &str| {
        drawn
            .iter()
            .rev()
            .find(|d| d.text == name && d.rect.top() > 300.0)
            .unwrap_or_else(|| panic!("плитка «{name}»"))
            .rect
            .left()
    };
    assert!(
        tile("Анна") < tile("Борис") && tile("Борис") < tile("Вера") && tile("Вера") < tile("Дима"),
        "пользователь на плитках последний"
    );
}

/// `#room,anna`: смотрю чужой экран.
#[test]
fn watching_shows_the_screen_and_its_caption() {
    let ctx = egui::Context::default();
    let mut state = room();
    state.participants = vec![me(), anna(), row("b", "Борис")];
    state.watching = Some("a".into());
    state.watched_name = Some("Анна".into());
    load_screen(&ctx, &mut state);
    let (_, drawn, shapes) = show_offscreen(&ctx, &mut state);
    assert!(
        text(&drawn, "Экран Анна") && text(&drawn, "1920×1080"),
        "шапка называет экран и размер"
    );
    assert!(!text(&drawn, "последний кадр"), "показ идёт");
    assert!(text(&drawn, "Перестать смотреть"));
    assert!(text(&drawn, "Смотрю"), "кнопка Анны активна");
    assert!(!text(&drawn, "показывает экран"), "плиток нет — в области экран");
    let image = image_rect(&shapes).expect("кадр нарисован");
    assert!(
        image.left() >= 232.0 && image.right() <= 992.0 && image.top() >= 48.0,
        "кадр в основной области: {image:?}"
    );
    // Показывающий закончил показ: последний кадр остаётся с пометкой (6.2).
    state.participants = vec![me(), row("a", "Анна"), row("b", "Борис")];
    let (_, drawn, shapes) = show_offscreen(&ctx, &mut state);
    assert!(
        text(&drawn, "последний кадр") && text(&drawn, "Экран Анна"),
        "шапка помечает последний кадр"
    );
    assert!(image_rect(&shapes).is_some(), "последний кадр стоит в области");
    // Показывающий вышел: кадр стоит, имя помним.
    state.participants = vec![me(), row("b", "Борис")];
    let (_, drawn, shapes) = show_offscreen(&ctx, &mut state);
    assert!(text(&drawn, "Экран Анна") && text(&drawn, "последний кадр"));
    assert!(image_rect(&shapes).is_some());
}

/// Решение 22: пока кадр выбранного экрана не пришёл — плитки.
#[test]
fn tiles_wait_for_the_first_frame() {
    let ctx = egui::Context::default();
    let mut state = room();
    state.participants = vec![me(), anna()];
    state.watching = Some("a".into());
    state.watched_name = Some("Анна".into());
    let (_, drawn, shapes) = show_offscreen(&ctx, &mut state);
    assert!(
        text(&drawn, "Экран Анна") && text(&drawn, "Перестать смотреть"),
        "шапка уже называет экран"
    );
    assert!(text(&drawn, "показывает экран"), "кадра нет — плитки");
    assert!(image_rect(&shapes).is_none());
    assert!(
        !drawn.iter().any(|d| d.text.starts_with("Ждём экран")),
        "заглушек ожидания нет"
    );
}

#[test]
fn screen_failure_lands_in_the_main_area() {
    let ctx = egui::Context::default();
    let mut state = room();
    state.participants = vec![me(), anna()];
    state.watching = Some("a".into());
    state.watched_name = Some("Анна".into());
    state.screen_error = Some(("Анна".to_string(), "тик".to_string()));
    let (_, drawn, shapes) = show_offscreen(&ctx, &mut state);
    assert!(
        text(&drawn, "Не удалось показать экран Анна: тик"),
        "сообщение в основной области"
    );
    assert!(!text(&drawn, "показывает экран"), "плиток нет — только сообщение");
    assert!(text(&drawn, "Перестать смотреть"), "выбор держится");
    assert!(image_rect(&shapes).is_none());
}

/// `#room,meShare,meRec`: сам показываю и пишу.
#[test]
fn own_share_shows_the_preview_and_recording_shows_the_timer() {
    let ctx = egui::Context::default();
    let mut state = room();
    state.participants = vec![me(), row("a", "Анна")];
    state.sharing = Sharing::Active("Монитор 1".to_string());
    state.recording = RecordingState::Active {
        folder: std::path::PathBuf::from("C:/Записи/встреча"),
        started_at: Instant::now()
            .checked_sub(Duration::from_secs(754))
            .expect("монотонные часы тикают дольше 754 секунд к моменту теста"),
    };
    load_preview(&ctx, &mut state);
    let (_, drawn, shapes) = show_offscreen(&ctx, &mut state);
    assert!(text(&drawn, "Вы показываете «Монитор 1»"), "шапка называет источник");
    assert_eq!(count(&drawn, "Закончить показ"), 2, "в шапке и в панели управления");
    assert!(
        text(&drawn, "Остановить запись") && text(&drawn, "12:34"),
        "таймер идёт от старта записи"
    );
    assert!(!text(&drawn, "Запись"), "кнопки «Запись» нет, пока идёт запись");
    assert!(image_rect(&shapes).is_some(), "своё превью в основной области");
    assert!(!text(&drawn, "показывает экран"), "плиток нет");
    // Смотрим чужой экран при своём показе: в области чужой экран, синяя кнопка на месте (5.4).
    state.participants = vec![me(), anna()];
    state.watching = Some("a".into());
    state.watched_name = Some("Анна".into());
    load_screen(&ctx, &mut state);
    let (_, drawn, _) = show_offscreen(&ctx, &mut state);
    assert!(
        text(&drawn, "Экран Анна") && text(&drawn, "Перестать смотреть"),
        "в шапке — просмотр (5.4)"
    );
    assert_eq!(
        count(&drawn, "Закончить показ"),
        1,
        "своя кнопка показа — в панели управления"
    );
}

#[test]
fn starting_share_keeps_the_button_silent() {
    let ctx = egui::Context::default();
    let mut state = room();
    state.participants = vec![me()];
    state.sharing = Sharing::Starting;
    let (_, drawn) = look(&ctx, &mut state);
    assert!(
        text(&drawn, "Показать экран"),
        "пока показ запускается, кнопка на месте"
    );
    assert!(!text(&drawn, "Закончить показ"));
    // Кнопка недоступна: клик не открывает диалог и второй показ не запускает.
    assert!(
        !click(&ctx, &mut state, "Показать экран")
            .iter()
            .any(|a| matches!(a, RoomAction::PickScreenSource))
    );
}

/// `#room,veraRec`: другой участник пишет.
#[test]
fn another_recorder_is_marked_in_the_header_and_on_the_tile() {
    let ctx = egui::Context::default();
    let mut state = room();
    state.participants = vec![me(), anna(), row("v", "Вера")];
    state.recorders = vec!["Вера".to_string()];
    let (_, drawn) = look(&ctx, &mut state);
    assert!(text(&drawn, "Запись ведёт Вера"), "метка в шапке");
    assert!(text(&drawn, "ведёт запись"), "строка на плитке Веры");
    assert!(!text(&drawn, "вы ведёте запись"), "своей записи нет");
    state.recorders = vec!["Анна".to_string(), "Вера".to_string()];
    let (_, drawn) = look(&ctx, &mut state);
    assert!(
        text(&drawn, "Запись ведут Анна и Вера"),
        "несколько пишущих — «Запись ведут … и …»"
    );
}

/// `#room,anna,micOff,reconnect`: микрофон выключен, идёт переподключение.
#[test]
fn off_microphone_and_reconnecting_are_named() {
    let ctx = egui::Context::default();
    let mut state = room();
    let mut user = me();
    user.microphone_on = false;
    state.participants = vec![user, anna()];
    state.connection = "Переподключение…".to_string();
    let (_, drawn) = look(&ctx, &mut state);
    assert!(text(&drawn, "микрофон выключен"), "строка состояния на своей плитке");
    // Строка статуса сайдбара (У5 5.4, ревью У6 I5): выключенный микрофон важнее всего — «Микрофон выключен» (решение P2).
    assert!(text(&drawn, "Дима · @dima"), "низ сайдбара — «Имя · @логин» (Р14)");
    assert!(
        text(&drawn, "Микрофон выключен"),
        "строка статуса сайдбара под именем — «Микрофон выключен»"
    );
    assert!(
        !text(&drawn, "В комнате Default"),
        "выключенный микрофон важнее строки «В комнате <комната>»"
    );
    assert!(
        text(&drawn, "Связь с комнатой потеряна. Переподключение…"),
        "плашка переподключения"
    );
    // Показ при переподключении всё равно можно выбрать — правила MVP 8 без изменений.
    assert!(text(&drawn, "показывает экран"));
}

/// Строка статуса сайдбара при включённом микрофоне (У5 5.4, ревью У6 I5): «В комнате
/// <комната>» — пользователь в комнате открытого сервера.
#[test]
fn sidebar_status_names_the_room_while_the_microphone_is_on() {
    let ctx = egui::Context::default();
    let mut state = room();
    state.participants = vec![me(), anna()];
    // Состояние кнопки — не список участников: его показывает и строка статуса.
    state.mic_on = true;
    let (_, drawn) = look(&ctx, &mut state);
    assert!(text(&drawn, "Дима · @dima"), "низ сайдбара — «Имя · @логин» (Р14)");
    assert!(
        text(&drawn, "В комнате Default"),
        "строка статуса сайдбара — «В комнате <комната>»"
    );
    assert!(!text(&drawn, "Микрофон выключен"), "микрофон включён — тревоги нет");
    assert!(!text(&drawn, "Вы не в комнате"), "в комнате пользователь, а не в лобби");
}

/// Приёмка 11 №17: окно 960×600.
#[test]
fn narrow_window_hides_the_people_panel_and_keeps_the_dock_whole() {
    let ctx = egui::Context::default();
    let mut state = room();
    state.participants = vec![me(), anna()];
    let small = egui::vec2(960.0, 600.0);
    let (_, drawn) = {
        let (actions, drawn, _) = show_offscreen_at(&ctx, &mut state, small);
        (actions, drawn)
    };
    assert!(
        !text(&drawn, "Участники"),
        "до 1120 px панель участников по умолчанию скрыта"
    );
    for label in ["Микрофон", "Показать экран", "Запись", "Выйти"] {
        let rect = drawn
            .iter()
            .find(|d| d.text == label)
            .unwrap_or_else(|| panic!("«{label}»"))
            .rect;
        assert!(
            rect.bottom() <= 600.0 && rect.left() >= 0.0 && rect.right() <= 960.0,
            "{label} обрезан: {rect:?}"
        );
    }
    state.people = Some(true);
    let (_, drawn) = {
        let (actions, drawn, _) = show_offscreen_at(&ctx, &mut state, small);
        (actions, drawn)
    };
    assert!(
        text(&drawn, "Участники"),
        "выбор переключателя открывает панель и в узком окне"
    );
}

#[test]
fn clicks_report_the_users_intention() {
    let ctx = egui::Context::default();
    let mut state = room();
    state.participants = vec![me(), anna()];
    // Строка «показывает экран» на плитке — кнопка (решение P4).
    assert!(click(&ctx, &mut state, "показывает экран").contains(&RoomAction::Watch(Some("a".into()))));
    assert!(
        click(&ctx, &mut state, "Смотреть").contains(&RoomAction::Watch(Some("a".into()))),
        "«Смотреть» в панели участников"
    );
    state.watching = Some("a".into());
    state.watched_name = Some("Анна".into());
    assert!(click(&ctx, &mut state, "Перестать смотреть").contains(&RoomAction::Watch(None)));
    assert!(click(&ctx, &mut state, "Микрофон").contains(&RoomAction::ToggleMicrophone));
    assert!(click(&ctx, &mut state, "Выйти").contains(&RoomAction::Leave));
    assert!(click(&ctx, &mut state, "Запись").contains(&RoomAction::StartRecording));
    assert!(click(&ctx, &mut state, "Показать экран").contains(&RoomAction::PickScreenSource));
}

#[test]
fn клик_по_микрофону_при_в_процессе_шлёт_команду() {
    let ctx = egui::Context::default();
    let mut state = room();
    // «В процессе» не блокирует кнопку: повторный клик шлёт команду —
    // очередь приказов решает сессия.
    state.mic_pending = true;
    assert!(
        click(&ctx, &mut state, "Микрофон").contains(&RoomAction::ToggleMicrophone),
        "клик по приглушённой кнопке доходит действием"
    );
}

// ---- экран и курсор (перенесены из прежнего файла) ----

#[test]
fn screen_rect_maps_the_area_to_whole_device_pixels() {
    let (rect, target) = screen_rect(
        egui::Rect::from_min_size(egui::pos2(100.33, 50.2), egui::vec2(800.0, 600.0)),
        (1920, 1080),
        1.5,
    );
    // Область 1200×900 px с началом (150, 75): кадр 1920×1080 → 1200×675, тесна ширина,
    // чётность даёт 674, отступ (900−674)/2 = 113 px сверху. Начало результата — от
    // округлённого начала области.
    assert_eq!(target, (1200, 674));
    assert_eq!(rect.min.x, 150.0 / 1.5, "начало области встало на пиксельную сетку");
    assert_eq!(rect.min.y, (75.0 + 113.0) / 1.5);
    assert_eq!((rect.width(), rect.height()), (800.0, 674.0 / 1.5));
}

#[test]
fn screen_rect_at_100_percent_keeps_pixels() {
    let (rect, target) = screen_rect(
        egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0)),
        (400, 300),
        1.0,
    );
    assert_eq!(target, (400, 300));
    assert_eq!(
        rect,
        egui::Rect::from_min_size(egui::pos2(200.0, 150.0), egui::vec2(400.0, 300.0))
    );
}

#[test]
fn cursor_is_painted_over_the_frame_rect() {
    // Курсор в центре кадра: рисуется внутри прямоугольника кадра.
    let ctx = egui::Context::default();
    let mut state = room();
    state.participants = vec![me(), anna()];
    state.watching = Some("a".into());
    state.watched_name = Some("Анна".into());
    state.media.cursor.update(
        "a",
        cursor::Sample {
            seq: 1,
            visible: true,
            x: 0.5,
            y: 0.5,
        },
        Instant::now(),
    );
    load_screen(&ctx, &mut state);
    let (_, _, shapes) = show_offscreen(&ctx, &mut state);
    let arrow = shapes.iter().find_map(|clipped| match &clipped.shape {
        egui::Shape::Path(path) if path.closed && path.fill == egui::Color32::WHITE => {
            Some(egui::Rect::from_points(&path.points))
        }
        _ => None,
    });
    let arrow = arrow.expect("стрелка курсора нарисована");
    let frame = image_rect(&shapes).expect("кадр нарисован");
    assert!(
        arrow.intersects(frame),
        "курсор внутри кадра: {arrow:?} против {frame:?}"
    );
    let center = frame.center();
    assert!(
        (arrow.center().x - center.x).abs() < 20.0,
        "кончик у центра кадра: {arrow:?}"
    );
}

#[test]
fn arrow_outline_is_clockwise_on_screen() {
    // Тесселлятор epaint реверсирует путь с отрицательной shoelace-площадью — и веер
    // заливки растёт уже не из кончика, а из первой точки после реверса: белая заливка
    // лезет за контур по вогнутой выемке. Контракт: точки идут по часовой на экране,
    // где ось y смотрит вниз, — сумма (x_i·y_{i+1} − x_{i+1}·y_i) по кольцу положительна.
    let mut area = 0.0;
    for i in 0..ARROW_OUTLINE.len() {
        let (x0, y0) = ARROW_OUTLINE[i];
        let (x1, y1) = ARROW_OUTLINE[(i + 1) % ARROW_OUTLINE.len()];
        area += x0 * y1 - x1 * y0;
    }
    assert!(area > 0.0, "контур стрелки по часовой (y вниз): площадь {area}");
}

#[test]
fn screen_texture_follows_new_frames_and_clears() {
    let ctx = egui::Context::default();
    let frames = LatestFrame::default();
    let mut screen = ScreenTexture::default();
    screen.refresh(&ctx, &frames, &ScreenTarget::default());
    assert_eq!(screen.size(), None, "кадра ещё не было");

    frames.replace(
        frames.generation(),
        (64, 36),
        egui::ColorImage::filled([64, 36], egui::Color32::WHITE),
    );
    screen.refresh(&ctx, &frames, &ScreenTarget::default());
    assert_eq!(screen.size(), Some((64, 36)));

    frames.replace(
        frames.generation(),
        (32, 32),
        egui::ColorImage::filled([32, 32], egui::Color32::BLACK),
    );
    screen.refresh(&ctx, &frames, &ScreenTarget::default());
    assert_eq!(screen.size(), Some((32, 32)), "новый кадр заменяет прежний");

    // Вместе с текстурой сессия очищает и очередь кадров: прежний кадр не возвращается.
    screen.clear();
    frames.clear();
    assert_eq!(screen.size(), None, "после сброса кадра нет");
    screen.refresh(&ctx, &frames, &ScreenTarget::default());
    assert_eq!(screen.size(), None);

    frames.replace(
        frames.generation(),
        (8, 8),
        egui::ColorImage::filled([8, 8], egui::Color32::BLACK),
    );
    screen.refresh(&ctx, &frames, &ScreenTarget::default());
    assert_eq!(screen.size(), Some((8, 8)), "новый кадр загружается в новую текстуру");
}

#[test]
fn screen_texture_is_dropped_with_the_frame_queue() {
    let ctx = egui::Context::default();
    let frames = LatestFrame::default();
    let mut screen = ScreenTexture::default();
    frames.replace(
        frames.generation(),
        (64, 36),
        egui::ColorImage::filled([64, 36], egui::Color32::WHITE),
    );
    screen.refresh(&ctx, &frames, &ScreenTarget::default());
    assert_eq!(screen.size(), Some((64, 36)));

    // Очередь очистилась без текстуры: при отрисовке пустой кадр не остаётся в окне.
    frames.clear();
    screen.refresh(&ctx, &frames, &ScreenTarget::default());
    assert_eq!(screen.size(), None, "пустая очередь сбрасывает текстуру");
}

// ---- режим «100 %» (V4) ----

/// Смотрю экран Анны (кадр в очереди).
fn watch_anna_with_screen(ctx: &egui::Context, state: &mut Room) {
    state.participants = vec![me(), anna()];
    state.watching = Some("a".into());
    state.watched_name = Some("Анна".into());
    load_screen(ctx, state);
}

#[test]
fn zoom_toggle_switches_to_natural_size_and_back() {
    let ctx = egui::Context::default();
    let mut state = room();
    watch_anna_with_screen(&ctx, &mut state);
    let (_, drawn, shapes) = show_offscreen(&ctx, &mut state);
    assert!(text(&drawn, "100 %"), "переключатель предлагает 100 %");
    let fitted = image_rect(&shapes).expect("кадр вписан");

    let actions = click(&ctx, &mut state, "100 %");
    // Режим показа — состояние самой комнаты, окну действие не нужно.
    assert_eq!(actions, Vec::new());
    let (_, drawn, shapes) = show_offscreen(&ctx, &mut state);
    assert!(text(&drawn, "Вписать"), "переключатель предлагает вписать");
    let zoomed = image_rect(&shapes).expect("кадр натурального размера");
    assert_eq!(zoomed.size(), egui::vec2(1920.0, 1080.0), "один тексель — один пиксель");
    assert!(
        zoomed.width() > fitted.width(),
        "кадр шире области — прокрутка заведена"
    );

    click(&ctx, &mut state, "Вписать");
    let (_, drawn, shapes) = show_offscreen(&ctx, &mut state);
    assert!(text(&drawn, "100 %"));
    let back = image_rect(&shapes).expect("кадр вписан");
    assert_eq!(back.size(), fitted.size(), "возврат к вписанному виду");
}

#[test]
fn wheel_scrolls_the_zoomed_frame_without_leaving_the_edges() {
    let ctx = egui::Context::default();
    let mut state = room();
    watch_anna_with_screen(&ctx, &mut state);
    click(&ctx, &mut state, "100 %");
    let (_, _, shapes) = show_offscreen(&ctx, &mut state);
    let before = image_rect(&shapes).expect("кадр нарисован");
    let wheel = |delta: f32| {
        vec![egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, delta),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: egui::Modifiers::default(),
        }]
    };
    // Колесо вниз поднимает кадр. egui анимирует прокрутку (smooth scroll), поэтому
    // проверяется направление, а не точная величина шага.
    draw_frame(&ctx, &mut state, WINDOW, wheel(-60.0));
    let (_, _, shapes) = show_offscreen(&ctx, &mut state);
    let after = image_rect(&shapes).expect("кадр после прокрутки");
    assert!(after.top() < before.top(), "колесо вниз поднимает кадр");
    // До упора: нижний край кадра поднят к нижней границе области, дальше нельзя.
    draw_frame(&ctx, &mut state, WINDOW, wheel(-2000.0));
    let _ = show_offscreen(&ctx, &mut state);
    let (_, _, shapes) = show_offscreen(&ctx, &mut state);
    let clamped = image_rect(&shapes).expect("кадр на пределе");
    assert!(clamped.bottom() < after.bottom(), "докрутили до нижнего края кадра");
    draw_frame(&ctx, &mut state, WINDOW, wheel(-2000.0));
    let _ = show_offscreen(&ctx, &mut state);
    let (_, _, shapes) = show_offscreen(&ctx, &mut state);
    let stuck = image_rect(&shapes).expect("кадр на пределе");
    assert_eq!(stuck.top(), clamped.top(), "за край кадра прокрутить нельзя");
}

#[test]
fn zoomed_frame_clips_the_cursor_to_the_area() {
    let ctx = egui::Context::default();
    let mut state = room();
    watch_anna_with_screen(&ctx, &mut state);
    state.media.cursor.update(
        "a",
        cursor::Sample {
            seq: 1,
            visible: true,
            x: 0.5,
            y: 0.5,
        },
        Instant::now(),
    );
    click(&ctx, &mut state, "100 %");
    let (_, _, shapes) = show_offscreen(&ctx, &mut state);
    let (arrow, clip) = shapes
        .iter()
        .find_map(|clipped| match &clipped.shape {
            egui::Shape::Path(path) if path.closed && path.fill == egui::Color32::WHITE => {
                Some((egui::Rect::from_points(&path.points), clipped.clip_rect))
            }
            _ => None,
        })
        .expect("стрелка курсора нарисована");
    let frame = image_rect(&shapes).expect("кадр нарисован");
    // Кончик (0.5, 0.5) кадра, вставшего центром в окно, — в центре области.
    assert!(
        (arrow.center().x - frame.center().x).abs() < 20.0,
        "курсор в центре кадра: {arrow:?} против {frame:?}"
    );
    // Клип курсора — область показа, а не весь кадр.
    assert!(
        clip.width() < frame.width() && clip.contains(frame.center()),
        "курсор срезается краем области: клип {clip:?}, кадр {frame:?}"
    );
}

#[test]
fn new_watching_resets_zoom_to_fitted() {
    let ctx = egui::Context::default();
    let mut state = room();
    watch_anna_with_screen(&ctx, &mut state);
    click(&ctx, &mut state, "100 %");
    let (_, drawn, _) = show_offscreen(&ctx, &mut state);
    assert!(text(&drawn, "Вписать"), "режим 100 % включён");
    // Смена показа возвращает «Вписать»: настройка сессии просмотра, не постоянная.
    state.watching_changed(Some("b".into()));
    state.participants = vec![me(), anna(), row("b", "Борис")];
    state.watching = Some("b".into());
    state.watched_name = Some("Борис".into());
    load_screen(&ctx, &mut state);
    let (_, drawn, _) = show_offscreen(&ctx, &mut state);
    assert!(text(&drawn, "100 %"), "новый показ начинается вписанным");
    assert!(!text(&drawn, "Вписать"));
}
