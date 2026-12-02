//! Сцены лобби сервера (спека, раздел 6; состав — У5 5.3).
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::scenes::{Scene, Settle};
use kiotalk_client::api::{Account, Member, RoomInfo, RoomMember};
use kiotalk_client::audio::devices::LobbyAudio;
use kiotalk_client::ui::screens::lobby::{self, Lobby, Poll};
use kiotalk_client::ui::screens::shell;
use kiotalk_client::ui::toasts::{MARGIN, Toasts};

/// Тосты живут 3,6 с от момента появления, а `Instant` подделать нельзя. Ставим
/// тосты на час вперёд от реального «сейчас»: сколько бы кадров ни гонял харнесс
/// и сколько бы ни длился прогон на медленной машине, тосты не истекут между
/// кадрами. Нарисованный кадр от запаса не зависит: тост, уже переживший своё
/// появление, рисуется полностью непрозрачным (альфа успевает дойти до единицы
/// за 160 мс анимации, а харнесс гонит кадры до остановки анимаций).
const TOAST_HEADSTART: Duration = Duration::from_secs(3600);

/// Присутствующий в комнате — копия фикстур `mod tests` экрана («почему»: тестовые
/// хелперы экрана наружу не видны, дублирование фикстур принято
/// префлайт-решением).
fn participant(identity: &str, name: &str, screen_on: bool) -> RoomMember {
    RoomMember {
        identity: identity.into(),
        name: name.into(),
        microphone_on: true,
        screen_on,
    }
}

/// Член состава сервера — копия фикстур `mod tests` экрана («почему»: тестовые
/// хелперы экрана наружу не видны, дублирование фикстур принято
/// префлайт-решением).
fn member(id: &str, name: &str) -> Member {
    Member {
        id: id.into(),
        username: id.into(),
        display_name: name.into(),
        is_admin: false,
    }
}

/// Комната по умолчанию — как в тестах экрана.
fn default_room() -> RoomInfo {
    RoomInfo {
        id: "default".into(),
        name: "Default".into(),
    }
}

/// Учётная запись пользователя — копия фикстур тестов окна (`testkit::account`):
/// «Дима» с логином «dima». Сайдбар рисует по ней строку пользователя (Р14).
fn account() -> Account {
    Account {
        id: "me-id".into(),
        username: "dima".into(),
        display_name: "Дима".into(),
        is_admin: false,
    }
}

/// Лобби для сцен без тракта — копия хелпера `lobby` из `mod tests` экрана:
/// устройства пусты, «Микрофон выключен», уровень нулевой. Состав (`members`)
/// приходит с открытием сервера, «сейчас в комнате» — с опросом. Строку
/// пользователя сайдбар рисует по учётной записи окна (Р14).
fn lobby_state(members: Vec<Member>, present: Vec<RoomMember>) -> Lobby {
    Lobby {
        server_name: "Штаб".into(),
        room: default_room(),
        members,
        present,
        poll: Poll::start(Instant::now()),
        joining: false,
        join_error: None,
        audio: None,
        chrome: shell::Chrome::default(),
        exit_notice: None,
    }
}

/// Один кадр экрана: тот же вызов `show`, что у машины состояний окна.
///
/// «почему»: столбец лобби центрируется по вертикали по высоте прошлого кадра —
/// первый кадр рисует оценку (`COLUMN_HEIGHT_GUESS`), следующий — точную. egui
/// сам перерисовки за смену расклада не просит, и без запроса харнесс мог бы
/// остановиться на оценочном кадре; сцена просит перерисовку, пока ключ высоты
/// экрана меняется, поэтому эталонным становится устоявшийся кадр. Ключ тот же,
/// что у экрана: `Id::unique` в egui 0.37 — детерминированный хеш источника.
fn draw_screen(ui: &mut egui::Ui, state: &mut Lobby) {
    let ctx = ui.ctx().clone();
    let height_id = egui::Id::unique("lobby-column-height");
    let before = ctx.data(|d| d.get_temp::<f32>(height_id));
    let _ = lobby::show(ui, &ctx, state, &account());
    if before != ctx.data(|d| d.get_temp::<f32>(height_id)) {
        ctx.request_repaint();
    }
}

/// Пустая комната и состав без ответа на открытие: «В комнате пока никого нет» (P1),
/// заголовок пустого состава, ряд устройств без тракта.
// «почему»: состояние вынесено из замыкания — ключ высоты экрана живёт между
// кадрами харнесса, пересоздание состояния каждый кадр вернуло бы оценочный
// расклад навсегда.
fn lobby_empty_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut state = lobby_state(Vec::new(), Vec::new());
    Box::new(move |ui| draw_screen(ui, &mut state))
}

/// Состав сервера (У5 5.3): пометки «в комнате» у Анны и Веры, Дима и Борис —
/// приглушённые офлайн-строки; порядок — по отображаемому имени.
// «почему»: состояние вынесено из замыкания — как у `lobby_empty`.
fn lobby_membership_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut state = lobby_state(
        vec![
            member("me-id", "Дима"),
            member("b-id", "Борис"),
            member("v-id", "Вера"),
            member("a-id", "Анна"),
        ],
        vec![participant("a-id", "Анна", true), participant("v-id", "Вера", false)],
    );
    Box::new(move |ui| draw_screen(ui, &mut state))
}

/// Проверка микрофона перед входом (5.2): тракт аудио лобби есть, селекты
/// устройств привязаны к настоящим спискам, у участника включён показ экрана.
// «почему»: состояние вынесено из замыкания — как у `lobby_empty`. Тракт
// строится `LobbyAudio::start(false, …)` из тестов приложения (`app/tests.rs`,
// `app_in_lobby`): §5 запрещает настоящий захват микрофона, поэтому микрофон
// выключен и шкала уровня — в покое; при выключенном микрофоне `start` ничего
// не спавнит, и tokio-контекст не нужен (платформенное аудио — синхронный FFI).
fn lobby_mic_check_with_level_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut state = Lobby::new(
        "Штаб".into(),
        default_room(),
        Vec::new(),
        LobbyAudio::start(false, false, None),
    );
    state.present.push(participant("a", "Анна", true));
    Box::new(move |ui| draw_screen(ui, &mut state))
}

/// Тосты поверх лобби: начало чужой записи, конец чужого показа и тост о записи
/// с кнопкой «Перейти» (решение 23; §6.4).
// «почему»: состояние вынесено из замыкания — как у `lobby_empty`; тосты
// ставятся один раз, `show_at` каждый кадр читает их по живому `Instant`.
fn lobby_with_toasts_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut state = lobby_state(
        Vec::new(),
        vec![participant("a", "Анна", true), participant("b", "Борис", false)],
    );
    let mut toasts = Toasts::default();
    let now = Instant::now() + TOAST_HEADSTART;
    toasts.push_at("Борис начал(а) запись".to_string(), now);
    toasts.push_at("Анна закончил(а) показ".to_string(), now);
    // Путь в тосте — строка для отрисовки: файлы сцена не открывает (§5),
    // кнопку «Перейти» в сцене никто не нажимает.
    toasts.push_folder_at(
        "Запись остановлена. Файлы: C:\\Записи\\встреча".to_string(),
        Some(PathBuf::from("C:\\Записи\\встреча")),
        now,
    );
    Box::new(move |ui| {
        draw_screen(ui, &mut state);
        // Тосты рисует окно последними, поверх экрана (`app/window.rs`); лобби не
        // в комнате, поэтому отступ стопки — `MARGIN`, а не `ABOVE_DOCK`.
        let ctx = ui.ctx().clone();
        let _ = toasts.show_at(ui, &ctx, MARGIN);
    })
}

pub fn inventory() -> Vec<Scene> {
    vec![
        Scene {
            name: "lobby_empty",
            ui: lobby_empty_ui,
            settle: Settle::Run,
            allowed_overlaps: &[],
        },
        Scene {
            name: "lobby_membership",
            ui: lobby_membership_ui,
            settle: Settle::Run,
            allowed_overlaps: &[],
        },
        Scene {
            name: "lobby_mic_check_with_level",
            ui: lobby_mic_check_with_level_ui,
            settle: Settle::Run,
            allowed_overlaps: &[],
        },
        // Тосты поверх контента — намеренный слой: рисуются в отдельной области
        // egui (Order::Foreground) с clip на весь экран, тексты панелей под ними
        // несут clip своих панелей — правило наложений разные clip не сравнивает,
        // allowlist не нужен (проверено прогоном). Пара «тост — Перейти» раньше
        // стояла здесь из-за артефакта расклада: галлея в обёртке несёт ведущее
        // пространство от начала строки; `text_boxes` срезает его по первому
        // глифу (OW-4), поэтому allowlist пуст.
        Scene {
            name: "lobby_with_toasts",
            ui: lobby_with_toasts_ui,
            settle: Settle::Run,
            allowed_overlaps: &[],
        },
    ]
}
