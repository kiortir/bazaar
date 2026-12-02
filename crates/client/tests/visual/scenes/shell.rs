//! Сцены сайдбара (спека, раздел 6): сервер с occupant'ами, открытое меню сервера
//! и поповер «Имя» над строкой пользователя.
use crate::scenes::{Scene, Settle};
use kiotalk_client::api::RoomInfo;
use kiotalk_client::ui::screens::shell::{self, Chrome, Occupant, RoomFlags, Server, StatusLine};
use kiotalk_client::ui::theme;

/// Комната по умолчанию — копия хелпера `room()` из `mod tests` экрана
/// («почему»: тестовые хелперы экрана наружу не видны, дублирование фикстур
/// принято префлайт-решением).
fn room() -> RoomInfo {
    RoomInfo {
        id: "default".into(),
        name: "Default".into(),
    }
}

/// Кто в комнате — копия фикстур `rows()` из `mod tests` экрана в пересчёте на
/// `Occupant`: пользователь «Дима» (говорит, микрофон включён) и «Анна»
/// (микрофон выключен).
fn occupants() -> Vec<Occupant<'static>> {
    vec![
        Occupant {
            name: "Дима",
            identity: "me",
            is_self: true,
            speaking: true,
            microphone_on: true,
        },
        Occupant {
            name: "Анна",
            identity: "a",
            is_self: false,
            speaking: false,
            microphone_on: false,
        },
    ]
}

/// Состояние строки комнаты из теста `in_room_sidebar_lists_everyone_…`:
/// строка активна, идут показ и запись — видны подложка, красная точка и значок экрана.
const ROOM_FLAGS: RoomFlags = RoomFlags {
    active: true,
    screen_on: true,
    recording: true,
};

/// Один кадр сайдбара: панель-хост — как у лобби (`lobby_screen::show`): 232 px,
/// фон `SIDEBAR`, поля 8 px; внутри — один вызов `show_sidebar`.
///
/// «почему»: `Server`, `occupants` и флаги пересобираются каждый кадр — данные
/// сцены без внутреннего состояния (как у `servers_*`); `chrome` вынесен из
/// замыкания — открытое меню и черновик поповера живут между кадрами в egui,
/// пересоздание вернуло бы закрытое состояние навсегда.
fn draw_sidebar(ui: &mut egui::Ui, chrome: &mut Chrome) {
    let room = room();
    let occupants = occupants();
    egui::Panel::left(shell::SIDEBAR_ID)
        .resizable(false)
        .exact_size(shell::SIDEBAR_WIDTH)
        .frame(
            egui::Frame::new()
                .fill(theme::SIDEBAR)
                .inner_margin(egui::Margin::same(8)),
        )
        .show(ui, |ui| {
            let server = Server {
                name: "Штаб",
                room: &room,
            };
            let _ = shell::show_sidebar(
                ui,
                server,
                &occupants,
                ROOM_FLAGS,
                StatusLine::in_room(true),
                "Дима",
                chrome,
            );
        });
}

/// Сайдбар с occupant'ами: шапка сервера, активная строка комнаты с индикаторами,
/// участники — кольцо говорящего и значок выключенного микрофона, строка
/// пользователя «В комнате Default» (5.3) — как в тесте
/// `in_room_sidebar_lists_everyone_including_the_user`.
fn shell_sidebar_with_occupants_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut chrome = Chrome::default();
    Box::new(move |ui| draw_sidebar(ui, &mut chrome))
}

/// Меню сервера открыто (5.3): «К серверам» поповером под шапкой.
/// Пункта «Пригласить по ссылке» больше нет: ссылок с У6 не существует —
/// серверы выдаёт администратор.
// «почему»: открытие — прямым `chrome.menu_open = true`, без клик-хореографии:
// клик по шапке служит проверке действий экрана, сцене достаточно состояния —
// поповер открывается с первого кадра и устаёт сам (sizing-pass, затем
// настоящий кадр; `run` харнесса дожидается его).
fn shell_server_menu_open_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut chrome = Chrome {
        menu_open: true,
        name_draft: None,
    };
    Box::new(move |ui| draw_sidebar(ui, &mut chrome))
}

/// Поповер «Имя» над строкой пользователя (решение 19): черновик открыт с
/// текущим именем — поле, «Сохранить» и «Отмена».
// «почему»: открытие — прямым `chrome.name_draft = Some(…)`, без клика по строке
// пользователя: `show_user_popover` открывается от самого `chrome`, состояние
// то же, что после клика; поповер живёт между кадрами, поэтому черновик
// вынесен из замыкания — как `menu_open` у `shell_server_menu_open`.
fn shell_user_popover_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut chrome = Chrome {
        menu_open: false,
        name_draft: Some("Дима".into()),
    };
    Box::new(move |ui| draw_sidebar(ui, &mut chrome))
}

pub fn inventory() -> Vec<Scene> {
    vec![
        Scene {
            name: "shell_sidebar_with_occupants",
            ui: shell_sidebar_with_occupants_ui,
            settle: Settle::Run,
            allowed_overlaps: &[],
        },
        Scene {
            name: "shell_server_menu_open",
            ui: shell_server_menu_open_ui,
            settle: Settle::Run,
            allowed_overlaps: &[],
        },
        Scene {
            name: "shell_user_popover",
            ui: shell_user_popover_ui,
            settle: Settle::Run,
            allowed_overlaps: &[],
        },
    ]
}
