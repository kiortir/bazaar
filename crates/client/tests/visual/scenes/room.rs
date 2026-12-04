//! Сцены комнаты (спека, раздел 6): плитки, выключенный микрофон, показ экрана,
//! пикер «Что показать» и диалоги комнаты.
use crate::scenes::{Scene, Settle};
use kiotalk_client::api::{Account, RoomInfo};
use kiotalk_client::session::{Device, ParticipantRow};
use kiotalk_client::share::capture::{CaptureKind, CaptureTarget};
use kiotalk_client::ui::screens::room::dialogs::{self, Devices, ExitQuestion};
use kiotalk_client::ui::screens::room::pickers::{self, SourcePicker};
use kiotalk_client::ui::screens::room::{self, Room, RoomMedia, Zoom};

/// Участник комнаты — копия фикстур `mod tests` экрана («почему»: тестовые
/// хелперы экрана наружу не видны, дублирование фикстур принято
/// префлайт-решением).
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

/// Пользователь комнаты — копия `me()` из `mod tests` экрана.
fn me() -> ParticipantRow {
    ParticipantRow {
        identity: "me".into(),
        name: "Дима".into(),
        is_self: true,
        ..row("", "")
    }
}

/// Анна показывает экран — копия `anna()` из `mod tests` экрана.
fn anna() -> ParticipantRow {
    ParticipantRow {
        screen_on: true,
        screen_codec: "VP9".into(),
        ..row("a", "Анна")
    }
}

/// Учётная запись пользователя — копия фикстур тестов окна (`testkit::account`):
/// сайдбар комнаты рисует по ней строку пользователя (Р14).
fn account() -> Account {
    Account {
        id: "me-id".into(),
        username: "dima".into(),
        display_name: "Дима".into(),
        is_admin: false,
    }
}

/// Комната по умолчанию — копия хелпера `room()` из `mod tests` экрана
/// (названа `room_state`, потому что имя `room` занято модулем экрана).
fn room_state() -> Room {
    let info = RoomInfo {
        id: "default".into(),
        name: "Default".into(),
    };
    Room::new(RoomMedia::default(), info, "Штаб".into(), "Дима".into(), false, false)
}

/// Кладёт в очередь белый кадр чужого экрана — копия хелпера `load_screen` из
/// `mod tests` экрана: исходный кадр 1920×1080, в текстуру идёт 64×36 (§5:
/// живого приёма нет, кадр — заглушка). Отдельной загрузки текстуры сцене не
/// нужно: `room::show` вызывает `refresh_textures` в начале каждого кадра.
fn load_screen(state: &mut Room) {
    let generation = state.media.frames.generation();
    state.media.frames.replace(
        generation,
        (1920, 1080),
        egui::ColorImage::filled([64, 36], egui::Color32::WHITE),
    );
}

/// Один кадр комнаты: тот же вызов `show`, что у машины состояний окна.
///
/// «почему»: первый кадр раскладывает панели — контракт `show_offscreen`
/// тестов экрана («смотрим второй»); egui сам перерисовки за смену расклада
/// не просит, поэтому сцена просит её один раз после первого кадра —
/// эталонным становится устоявшийся кадр, как того ждут тесты экрана.
fn draw_room(ui: &mut egui::Ui, state: &mut Room, warmup: &mut bool) {
    let ctx = ui.ctx().clone();
    let _ = room::show(ui, &ctx, state, &account());
    if *warmup {
        *warmup = false;
        ctx.request_repaint();
    }
}

/// Комната с четырьмя участниками: шапка со счётом, плитки по центру, док и
/// панель участников (5.3, 5.4) — как в тесте `room_shows_tiles_…`.
// «почему»: состояние и флаг прогревочного кадра вынесены из замыкания —
// экран помнит раскладку и ответы `read_response` между кадрами, пересоздание
// вернуло бы раскладочный первый кадр навсегда.
fn room_with_participants_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut state = room_state();
    state.participants = vec![me(), row("a", "Анна"), row("b", "Борис"), row("c", "Вера")];
    // Кнопка микрофона включена: состояние кнопки — не список участников (док белый).
    state.mic_on = true;
    let mut warmup = true;
    Box::new(move |ui| draw_room(ui, &mut state, &mut warmup))
}

/// Микрофон пользователя выключен: красная группа в доке, «микрофон выключен»
/// на своей плитке и в сайдбаре (6.1) — как в тесте `off_microphone_…`.
// «почему»: состояние и флаг прогревочного кадра вынесены из замыкания — как
// у `room_with_participants`.
fn room_mic_muted_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut state = room_state();
    let mut user = me();
    user.microphone_on = false;
    state.participants = vec![user, row("a", "Анна")];
    // Кнопка выключена: состояние кнопки — не список участников (док красный).
    state.mic_on = false;
    let mut warmup = true;
    Box::new(move |ui| draw_room(ui, &mut state, &mut warmup))
}

/// Микрофон включён и «в процессе»: приказ у сессии в работе — иконка и фон
/// приглушены (`GhostPending`), клики кнопка принимает (OW-13).
// «почему»: состояние и флаг прогревочного кадра вынесены из замыкания — как
// у `room_mic_muted`.
fn room_mic_pending_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut state = room_state();
    state.participants = vec![me(), row("a", "Анна")];
    state.mic_on = true;
    state.mic_pending = true;
    let mut warmup = true;
    Box::new(move |ui| draw_room(ui, &mut state, &mut warmup))
}

/// Смотрю экран Анны: кадр в основной области, «Экран Анна» и размер в шапке,
/// «Смотрю» у показывающего (5.4) — как в тесте `watching_shows_…`.
// «почему»: состояние и флаг прогревочного кадра вынесены из замыкания — как
// у `room_with_participants`; кадр экрана кладётся в очередь один раз, текстура
// грузится в первом же кадре `show` и дальше не меняется.
fn room_screen_share_active_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut state = room_state();
    state.participants = vec![me(), anna()];
    state.watching = Some("a".into());
    state.watched_name = Some("Анна".into());
    // Кнопка микрофона включена: состояние кнопки — не список участников (док белый).
    state.mic_on = true;
    load_screen(&mut state);
    let mut warmup = true;
    Box::new(move |ui| draw_room(ui, &mut state, &mut warmup))
}

/// Смотрю экран Анны в режиме «100 %» (V4): кадр 1920×1080 натурального размера,
/// вставлен центром — края срезаны областью; в шапке «Вписать». Прокрутка в сцене
/// не вводится: смещение без истории — центр кадра, курсорных сэмплов нет.
// «почему»: состояние вынесено из замыкания — как у `room_screen_share_active`;
// кадр кладётся в очередь один раз и не меняется между кадрами.
fn room_screen_zoomed_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut state = room_state();
    state.participants = vec![me(), anna()];
    state.watching = Some("a".into());
    state.watched_name = Some("Анна".into());
    state.zoom = Zoom::Actual;
    // Кнопка микрофона включена: состояние кнопки — не список участников (док белый).
    state.mic_on = true;
    load_screen(&mut state);
    let mut warmup = true;
    Box::new(move |ui| draw_room(ui, &mut state, &mut warmup))
}

/// Монитор — копия фикстур `mod tests` пикера.
fn monitor() -> CaptureTarget {
    CaptureTarget {
        kind: CaptureKind::Screen,
        id: 1,
        label: "Монитор 1".to_string(),
    }
}

/// Окно — копия фикстур `mod tests` пикера.
fn window() -> CaptureTarget {
    CaptureTarget {
        kind: CaptureKind::Window,
        id: 7,
        label: "Документ — Word".to_string(),
    }
}

/// Диалог «Что показать» (6.2) открыт со списком источников: мониторы и окна
/// разделами, «Показывать» недоступна, пока источник не выбран.
// «почему»: состояние с открытым диалогом вынесено из замыкания: первый кадр
// модала — sizing-pass, по-настоящему диалог рисует следующий кадр; `run`
// харнесса дожидается его сам. Список
// открывается тем же путём, что в тестах пикера (`open` + `listed`), без
// живого захвата (§5).
fn room_source_picker_open_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut picker = SourcePicker::default();
    picker.open();
    picker.listed(Ok(vec![monitor(), window()]));
    // Миниатюры доехали (OW-7): однотонные заглушки вместо живых кадров (§5) —
    // плитки с картинками и подписями, обе секции.
    picker.thumbnail(
        CaptureKind::Screen,
        1,
        egui::ColorImage::filled([200, 112], egui::Color32::from_rgb(0x2E, 0x5E, 0x8A)),
    );
    picker.thumbnail(
        CaptureKind::Window,
        7,
        egui::ColorImage::filled([64, 116], egui::Color32::from_rgb(0x3D, 0x6E, 0x3A)),
    );
    Box::new(move |ui| {
        let ctx = ui.ctx().clone();
        let _ = pickers::show_what_to_show(&ctx, &mut picker);
    })
}

/// Поповер устройств над «▾» (5.6) — расклад тестов диалогов: «▾» по центру
/// внизу, поповер над ним; один микрофон и один выход, уровень 0,4.
// «почему»: `open` и списки устройств вынесены в замыкание — поповер живёт
// между кадрами (sizing-pass, затем настоящий кадр). Данные — копия фикстур
// `mod tests` диалогов.
fn room_devices_dialog_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let microphones = vec![Device {
        id: "m1".to_string(),
        name: "Микрофон (Logitech USB)".to_string(),
    }];
    let outputs = vec![Device {
        id: "s1".to_string(),
        name: "Динамики (Realtek)".to_string(),
    }];
    let mut open = true;
    Box::new(move |ui| {
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
            // «▾» — по центру внизу; поповер открывается над ним (как в тестах).
            let (_, anchor) = ui.allocate_exact_size(egui::vec2(26.0, 40.0), egui::Sense::click());
            let devices = Devices {
                microphones: &microphones,
                outputs: &outputs,
                microphone: Some("m1"),
                output: None,
                enhanced: true,
                level: 0.4,
                microphone_on: true,
            };
            let _ = dialogs::show_devices(&anchor, &mut open, devices);
        });
    })
}

/// Вопрос о выходе (6.5): «Остановить запись и выйти из комнаты?» с кнопками
/// «Выйти» и «Отмена»; случай выхода из комнаты.
fn room_exit_question_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    Box::new(move |ui| {
        let ctx = ui.ctx().clone();
        let _ = dialogs::show_exit_question(&ctx, ExitQuestion::LeaveRoom);
    })
}

pub fn inventory() -> Vec<Scene> {
    vec![
        Scene {
            name: "room_with_participants",
            ui: room_with_participants_ui,
            settle: Settle::Run,
            allowed_overlaps: &[],
        },
        Scene {
            name: "room_mic_muted",
            ui: room_mic_muted_ui,
            settle: Settle::Run,
            allowed_overlaps: &[],
        },
        Scene {
            name: "room_mic_pending",
            ui: room_mic_pending_ui,
            settle: Settle::Run,
            allowed_overlaps: &[],
        },
        Scene {
            name: "room_screen_share_active",
            ui: room_screen_share_active_ui,
            settle: Settle::Run,
            allowed_overlaps: &[],
        },
        Scene {
            name: "room_screen_zoomed",
            ui: room_screen_zoomed_ui,
            settle: Settle::Run,
            allowed_overlaps: &[],
        },
        Scene {
            name: "room_source_picker_open",
            ui: room_source_picker_open_ui,
            settle: Settle::Run,
            allowed_overlaps: &[],
        },
        Scene {
            name: "room_devices_dialog",
            ui: room_devices_dialog_ui,
            settle: Settle::Run,
            allowed_overlaps: &[],
        },
        Scene {
            name: "room_exit_question",
            ui: room_exit_question_ui,
            settle: Settle::Run,
            allowed_overlaps: &[],
        },
    ]
}
