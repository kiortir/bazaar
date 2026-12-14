//! Сцены сайдбара (спека, раздел 6; Р14): сервер с occupant'ами, открытое меню сервера,
//! поповер строки пользователя, диалог «Профиль» и подтверждение «Покинуть сервер?».
use crate::scenes::{Scene, Settle};
use kiotalk_client::api::{Account, RoomInfo};
use kiotalk_client::ui::screens::leave_ask::{self, LeaveAsk};
use kiotalk_client::ui::screens::profile::{self, Profile};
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

/// Учётная запись пользователя — копия фикстур `mod tests` экрана и окна
/// (`testkit::account`): «Дима» с логином «dima».
fn account() -> Account {
    Account {
        id: "me-id".into(),
        username: "dima".into(),
        display_name: "Дима".into(),
        is_admin: false,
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

/// Один кадр сайдбара в состоянии «в комнате» (строка комнаты активна, микрофон
/// пользователя включён): панель-хост — как у лобби (`lobby_screen::show`): 232 px,
/// фон `SIDEBAR`, поля 8 px; внутри — один вызов `show_sidebar`. Строка пользователя
/// рисуется по учётной записи (Р14) со строкой статуса «В комнате Default» (У5 5.4).
///
/// «почему»: `Server`, `occupants` и флаги пересобираются каждый кадр — данные
/// сцены без внутреннего состояния (как у `servers_*`); `chrome` вынесен из
/// замыкания — открытое меню и поповер пользователя живут между кадрами в egui,
/// пересоздание вернуло бы закрытое состояние навсегда.
fn draw_sidebar(ui: &mut egui::Ui, chrome: &mut Chrome) {
    let room = room();
    let user = account();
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
                &user,
                chrome,
            );
        });
}

/// Сайдбар с occupant'ами: шапка сервера, активная строка комнаты с индикаторами,
/// участники — кольцо говорящего и значок выключенного микрофона, строка
/// пользователя «Дима · @dima» со строкой статуса «В комнате Default» под ней (У5 5.4)
/// — как в тесте `in_room_sidebar_lists_everyone_including_the_user`.
fn shell_sidebar_with_occupants_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut chrome = Chrome::default();
    Box::new(move |ui| draw_sidebar(ui, &mut chrome))
}

/// Меню сервера открыто (5.3, Р16): «К серверам» и красный «Покинуть сервер» поповером
/// под шапкой. Пункта «Пригласить по ссылке» больше нет: ссылки с У6 не существуют —
/// серверы выдаёт администратор.
// «почему»: открытие — прямым `chrome.menu_open = true`, без клик-хореографии:
// клик по шапке служит проверке действий экрана, сцене достаточно состояния —
// поповер открывается с первого кадра и устаёт сам (sizing-pass, затем
// настоящий кадр; `run` харнесса дожидается его).
fn shell_server_menu_open_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut chrome = Chrome {
        menu_open: true,
        user_open: false,
    };
    Box::new(move |ui| draw_sidebar(ui, &mut chrome))
}

/// Поповер строки пользователя (У5 5.4): заголовок «Дима · @dima», пункты
/// «Профиль» и «Выйти из учётной записи», над строкой пользователя «Дима · @dima».
// «почему»: открытие — прямым `chrome.user_open = true`, без клика по строке
// пользователя: состояние то же, что после клика; поповер живёт между кадрами,
// поэтому флаг вынесен из замыкания — как `menu_open` у `shell_server_menu_open`.
fn shell_user_popover_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut chrome = Chrome {
        menu_open: false,
        user_open: true,
    };
    Box::new(move |ui| draw_sidebar(ui, &mut chrome))
}

/// Диалог «Профиль» (У5 5.5) поверх сайдбара: секция имени с «Сохранить»
/// (неактивна, пока поле не менялось), примечание, секция пароля с пустыми полями
/// и неактивной «Сменить пароль», «Закрыть» справа внизу.
// «почему»: диалог — оверлей окна, сцена рисует его поверх сайдбара — то
// расположение, которое видит пользователь после «Профиль» в поповере. Состояние
// вынесено из замыкания: поля живут между кадрами (sizing-pass, затем настоящий
// кадр; `run` харнесса дожидается его).
fn shell_profile_dialog_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut chrome = Chrome::default();
    let mut state = Profile::new("Дима".into());
    // Сцена проверяет вёрстку одного и того же профиля при смене версии пакета.
    // Подстановку текущей версии проверяет отдельный тест диалога.
    state.version = "0.1.0";
    Box::new(move |ui| {
        draw_sidebar(ui, &mut chrome);
        let _ = profile::show(ui, &mut state);
    })
}

/// Подтверждение «Покинуть сервер?» (У5 5.6, Р16) поверх сайдбара: вопрос, объяснение
/// с именем сервера и кнопки «Покинуть сервер» / «Отмена». Состояние вынесено из
/// замыкания, как у «Профиля» — модал живёт между кадрами.
fn shell_leave_ask_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut chrome = Chrome::default();
    let ask = LeaveAsk {
        server: "Штаб".into()
    };
    Box::new(move |ui| {
        draw_sidebar(ui, &mut chrome);
        let _ = leave_ask::show(ui, &ask);
    })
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
        Scene {
            name: "shell_profile_dialog",
            ui: shell_profile_dialog_ui,
            settle: Settle::Run,
            allowed_overlaps: &[],
        },
        Scene {
            name: "shell_leave_ask",
            ui: shell_leave_ask_ui,
            settle: Settle::Run,
            allowed_overlaps: &[],
        },
    ]
}
