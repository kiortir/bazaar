//! Оболочка сервера (5.3): сайдбар — шапка сервера с меню, раздел «Комнаты» со строкой
//! комнаты и строка пользователя с поповером «Профиль» / «Выйти из учётной записи»
//! (У5 5.4).
//!
//! Сайдбар один на лобби и комнату: `shell` не знает про `Lobby` — данные приходят
//! аргументами, а между кадрами живут в `Chrome`. Панель создаёт вызывающий
//! (`lobby_screen::show`); `shell` рисует содержимое и держит размеры раскладки —
//! сайдбар 232 px, шапка над основной областью 48 px (7.3).
//!
//! Строка пользователя одна на сайдбар и низ «Ваших серверов»: аватар по постоянному
//! идентификатору учётной записи (Р18), «<Имя> · @<логин>», кнопка «Выйти» (Р14).
//! Под подписью в сайдбаре — строка статуса (У5 5.4, `StatusLine`): «Вы не в комнате»
//! в лобби, «В комнате <комната>» или красное «Микрофон выключен» в комнате; на
//! «Ваших серверах» строки статуса нет (У5 5.2).

use crate::api::{Account, RoomInfo, RoomMember};
use crate::session::ParticipantRow;
use crate::ui::theme;
use crate::ui::widgets::{self, avatar_ring, mic_off_icon, server_badge, speaking_ring};

/// Идентификатор и ширина сайдбара (7.3).
pub const SIDEBAR_ID: &str = "lobby-sidebar";
pub const SIDEBAR_WIDTH: f32 = 232.0;

/// Идентификатор и высота шапки над основной областью (7.3, решение P3).
pub const HEADER_ID: &str = "lobby-header";
pub const HEADER_HEIGHT: f32 = 48.0;

/// Идентификатор и ширина панели участников (5.3) и порог ширины окна, до которого она
/// по умолчанию скрыта (7.3).
pub const PARTICIPANTS_ID: &str = "room-participants";
pub const PARTICIPANTS_WIDTH: f32 = 288.0;
pub const PEOPLE_AUTO_WIDTH: f32 = 1120.0;

/// Высоты строк сайдбара: шапка сервера, строка комнаты, строка пользователя.
const HEADER_ROW: f32 = 40.0;
const ROOM_ROW: f32 = 32.0;
/// Строка пользователя: аватар 32 px и рядом до двух строк — подпись и статус.
const USER_ROW: f32 = 44.0;

/// Зазор подписи строки пользователя: аватар 32 и промежутки после него.
const CAPTION_LEAD: f32 = 54.0;

/// Зазор между подписью пользователя и строкой статуса (сетка 4 px, 7.3).
const STATUS_GAP: f32 = 4.0;

/// Тексты сайдбара и строки пользователя (У5 5.4, раздел 6).
const ROOMS: &str = "Комнаты";
const ADD_ROOM_HINT: &str = "В первой версии одна комната";
const TO_SERVERS: &str = "К серверам";
const LEAVE_SERVER: &str = "Покинуть сервер";
const PROFILE: &str = "Профиль";
const SIGN_OUT_ACCOUNT: &str = "Выйти из учётной записи";
const SIGN_OUT: &str = "Выйти";
const NOT_IN_ROOM: &str = "Вы не в комнате";
const IN_ROOM: &str = "В комнате";

/// Сервер и комната, к которым относится сайдбар.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Server<'a> {
    pub name: &'a str,
    pub room: &'a RoomInfo,
}

/// Строка статуса под подписью пользователя (У5 5.4: аватар, имя, статус): где
/// пользователь и что с его микрофоном.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusLine {
    /// Пользователь в лобби: сервер открыт, в комнату он не входил.
    NotInRoom,
    InRoom,
    /// Выключенный микрофон: важнее всего, пишется красным (решение P2).
    MicrophoneOff,
}

impl StatusLine {
    /// Строка пользователя в комнате по состоянию его микрофона.
    #[must_use]
    pub fn in_room(microphone_on: bool) -> Self {
        if microphone_on {
            Self::InRoom
        } else {
            Self::MicrophoneOff
        }
    }

    /// Текст строки; комнате нужно её имя.
    #[must_use]
    pub fn text(self, room: &RoomInfo) -> String {
        match self {
            Self::NotInRoom => NOT_IN_ROOM.to_string(),
            Self::InRoom => format!("{IN_ROOM} {}", room.name),
            Self::MicrophoneOff => super::MICROPHONE_OFF.to_string(),
        }
    }

    /// Выключенный микрофон — тревога.
    #[must_use]
    pub fn is_alert(self) -> bool {
        matches!(self, Self::MicrophoneOff)
    }

    /// Цвет строки: тревога — красным, прочее — третий уровень.
    #[must_use]
    pub fn color(self) -> egui::Color32 {
        if self.is_alert() {
            theme::RED_TEXT
        } else {
            theme::TEXT_TERTIARY
        }
    }
}

/// Строка статуса строки пользователя (У5 5.4): на серверных экранах — где
/// пользователь и что с микрофоном; на «Ваших серверах» её нет (У5 5.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserStatus<'a> {
    pub state: StatusLine,
    pub room: &'a RoomInfo,
}

impl UserStatus<'_> {
    /// Текст строки для своей комнаты.
    #[must_use]
    fn text(self) -> String {
        self.state.text(self.room)
    }
}

/// Кто в комнате — строка под комнатой в сайдбаре: в лобби из участников сервиса,
/// в комнате — из сессии.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Occupant<'a> {
    pub name: &'a str,
    pub identity: &'a str,
    pub is_self: bool,
    pub speaking: bool,
    pub microphone_on: bool,
}

impl<'a> From<&'a RoomMember> for Occupant<'a> {
    fn from(member: &'a RoomMember) -> Self {
        Self {
            name: &member.name,
            identity: &member.identity,
            is_self: false,
            speaking: false,
            microphone_on: member.microphone_on,
        }
    }
}

impl<'a> From<&'a ParticipantRow> for Occupant<'a> {
    fn from(row: &'a ParticipantRow) -> Self {
        Self {
            name: &row.name,
            identity: &row.identity,
            is_self: row.is_self,
            speaking: row.speaking,
            microphone_on: row.microphone_on,
        }
    }
}

/// Состояние строки комнаты: пользователь в ней и индикаторы комнаты.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RoomFlags {
    /// Пользователь в комнате: строка активна.
    pub active: bool,
    /// В комнате идёт показ, включая свой.
    pub screen_on: bool,
    /// В комнате идёт запись, включая свою.
    pub recording: bool,
}

/// Действие пользователя в строке пользователя (Р14, У5 5.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserLineAction {
    /// Клик по строке: поповер открыла сама `user_line`, окну делать нечего.
    ShowMenu,
    /// «Профиль» в поповере: открывает диалог профиля.
    Profile,
    /// «Выйти» на строке и «Выйти из учётной записи» в поповере.
    SignOut,
}

/// Состояние сайдбара между кадрами: открытое меню сервера и открытый поповер
/// строки пользователя.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chrome {
    pub menu_open: bool,
    /// Открыт поповер строки пользователя «Профиль» / «Выйти из учётной записи».
    pub user_open: bool,
}

/// Действие пользователя в сайдбаре — общее для лобби и комнаты.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellAction {
    /// «К серверам» в меню шапки: закрыть сервер, вернуться к списку.
    ToServers,
    /// «Покинуть сервер» в меню шапки (Р16): подтвердить и удалиться из состава.
    LeaveServer,
    /// Клик по строке комнаты.
    RoomRow,
    /// Действие строки пользователя: поповер и «Выйти» (Р14).
    User(UserLineAction),
}

/// Рисует сайдбар и возвращает действия пользователя. `status` — строка статуса
/// под подписью пользователя (У5 5.4).
pub fn show_sidebar(
    ui: &mut egui::Ui,
    server: Server<'_>,
    occupants: &[Occupant<'_>],
    flags: RoomFlags,
    status: StatusLine,
    account: &Account,
    chrome: &mut Chrome,
) -> Vec<ShellAction> {
    let mut actions = Vec::new();
    ui.vertical(|ui| {
        // Шапка сервера: знак, имя, по клику — меню сервера (5.3).
        let header = server_header(ui, server.name);
        if header.clicked() {
            chrome.menu_open = true;
        }
        actions.extend(show_server_menu(&header, chrome));
        ui.add_space(14.0);
        // Раздел «Комнаты»: подпись и неактивный «+» (5.3).
        rooms_heading(ui);
        ui.add_space(4.0);
        if room_row(ui, server.room, flags) {
            actions.push(ShellAction::RoomRow);
        }
        occupant_rows(ui, occupants);
        // Строка пользователя прибита к низу сайдбара (5.3): «Имя · @логин» со строкой
        // статуса под ней (У5 5.4) и поповером профиля (Р14).
        let user_actions = ui
            .with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                ui.add_space(6.0);
                let user_status = UserStatus {
                    state: status,
                    room: server.room,
                };
                let shown = user_line(ui, account, Some(user_status), chrome);
                ui.add_space(6.0);
                ui.separator();
                shown
            })
            .inner;
        actions.extend(user_actions.into_iter().map(ShellAction::User));
    });
    actions
}

/// Шапка сервера: знак по имени и само имя; вся строка — цель клика (меню сервера).
fn server_header(ui: &mut egui::Ui, server_name: &str) -> egui::Response {
    let id = egui::Id::unique("lobby-server-header");
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), HEADER_ROW), egui::Sense::hover());
    let response = ui.interact(rect, id, egui::Sense::click());
    // Подсветка наведения текущего кадра: рисуется до содержимого, чтобы не закрыть текст.
    if response.hovered() {
        ui.painter().rect_filled(rect, 8.0, theme::SURFACE);
    }
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(widgets::ROW_INSET, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    server_badge(&mut row, server_name, 28.0);
    row.add_space(6.0);
    row.label(egui::RichText::new(server_name).font(egui::FontId::new(14.0, theme::heavy_family())));
    response
}

/// Меню сервера: поповер под шапкой, закрывается кликом мимо; состояние — `chrome.menu_open`.
fn show_server_menu(anchor: &egui::Response, chrome: &mut Chrome) -> Vec<ShellAction> {
    let mut actions = Vec::new();
    let mut open = chrome.menu_open;
    egui::Popup::from_response(anchor)
        .open_bool(&mut open)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(180.0);
            // Пункта «Пригласить по ссылке» больше нет: ссылки с У6 не существуют —
            // серверы выдаёт администратор.
            if ui.selectable_label(false, TO_SERVERS).clicked() {
                actions.push(ShellAction::ToServers);
            }
            // Разделитель между выходом к списку и удалением из состава (У5 5.6):
            // уход и потеря состава — действия разного веса.
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);
            // «Покинуть сервер» (Р16) — красный пункт: состав отдаётся только адми-
            // нистратором, до удаления спросит подтверждение машина состояний.
            if ui
                .selectable_label(false, egui::RichText::new(LEAVE_SERVER).color(theme::RED_TEXT))
                .clicked()
            {
                actions.push(ShellAction::LeaveServer);
            }
        });
    // Клик мимо (и Esc) сбрасывает `menu_open` через открытый поповер.
    chrome.menu_open = open;
    actions
}

/// Раздел «Комнаты»: подпись строчными 13 px, справа неактивный «+» с подсказкой.
fn rooms_heading(ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(ROOMS).small().color(theme::TEXT_TERTIARY));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // «+» на одной линии содержимого строк: тот же отступ от края сайдбара,
            // иначе кнопка висит в отрыве от всего списка.
            ui.add_space(widgets::ROW_INSET);
            // Круглая малая кнопка-значок: в первой версии комната одна.
            let plus = egui::Button::new(egui::WidgetText::from("+").small().color(theme::TEXT_TERTIARY))
                .fill(theme::SURFACE)
                .corner_radius(9.0)
                .min_size(egui::vec2(18.0, 18.0));
            ui.add_enabled(false, plus).on_disabled_hover_text(ADD_ROOM_HINT);
        });
    });
}

/// Строка комнаты: значок-динамик, имя и индикаторы показа и записи; в комнате строка активна.
fn room_row(ui: &mut egui::Ui, room: &RoomInfo, flags: RoomFlags) -> bool {
    let id = egui::Id::unique("lobby-room-row");
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROOM_ROW), egui::Sense::hover());
    let response = ui.interact(rect, id, egui::Sense::click());
    // Активная строка — всегда с подложкой (на всю строку); прочая — при наведении текущим кадром.
    if flags.active || response.hovered() {
        ui.painter().rect_filled(rect, 8.0, theme::SURFACE);
    }
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(widgets::ROW_INSET, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    let (speaker, _) = row.allocate_exact_size(egui::vec2(17.0, 17.0), egui::Sense::hover());
    widgets::icon(row.painter(), widgets::Icon::Volume, speaker, theme::TEXT_SECONDARY);
    row.add_space(8.0);
    let name_color = if flags.active {
        theme::TEXT
    } else {
        theme::TEXT_SECONDARY
    };
    row.label(
        egui::RichText::new(&room.name)
            .font(egui::FontId::new(14.0, theme::heavy_family()))
            .color(name_color),
    );
    row.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        room_flags(ui, flags);
    });
    response.clicked()
}

/// Индикаторы комнаты на строке справа: красная точка записи и синий значок экрана.
fn room_flags(ui: &mut egui::Ui, flags: RoomFlags) {
    if flags.recording {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
        ui.painter().circle_filled(rect.center(), 4.0, theme::RED);
        ui.add_space(8.0);
    }
    if flags.screen_on {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(15.0, 15.0), egui::Sense::hover());
        widgets::icon(ui.painter(), widgets::Icon::MonitorUp, rect, theme::BLUE);
    }
}

/// Кто в комнате: аватар 24 px с кольцом говорящего, имя, «(вы)», значок выключенного микрофона.
///
/// Имя `occupant_rows`: в `show_sidebar` параметр `occupants` затенил бы функцию.
fn occupant_rows(ui: &mut egui::Ui, occupants: &[Occupant<'_>]) {
    for occupant in occupants {
        ui.horizontal(|ui| {
            // Аватары на одной линии содержимого строк сайдбара.
            ui.add_space(widgets::ROW_INSET);
            // У выключенного микрофона кольца не бывает (6.1).
            let ring = speaking_ring(
                ui.ctx(),
                "side-speaking",
                occupant.identity,
                occupant.speaking && occupant.microphone_on,
            );
            avatar_ring(ui, occupant.name, occupant.identity, 24.0, ring, theme::SIDEBAR);
            ui.label(egui::RichText::new(occupant.name).size(13.0));
            if occupant.is_self {
                ui.label(egui::RichText::new("(вы)").size(13.0).color(theme::TEXT_TERTIARY));
            }
            if !occupant.microphone_on {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                mic_off_icon(ui.painter(), rect.center(), 9.0, theme::TEXT_TERTIARY);
            }
        });
    }
}

/// Строка пользователя (Р14, У5 5.4): аватар по постоянному идентификатору учётной
/// записи, «<Имя> · @<логин>»; клик по строке открывает поповер «Профиль» / «Выйти из
/// учётной записи». Одна и для низа «Ваших серверов». `status` — строка статуса под
/// подписью (сайдбар сервера: где пользователь и что с микрофоном); на «Ваших
/// серверах» её нет (`None`, У5 5.2).
///
/// Кнопка «Выйти» — «на списке серверов» (У5 5.4): в сайдбаре 232 px строка с ней не
/// помещается — длинная подпись наезжала на кнопку (инцидент приёмки 2026-12-02,
/// правило наложений), а выход и так есть в поповере. Кнопка видна, когда на подпись
/// остаётся место с запасом; подпись, совсем не влезающая в строку, срезается
/// многоточием.
pub fn user_line(
    ui: &mut egui::Ui,
    account: &Account,
    status: Option<UserStatus<'_>>,
    chrome: &mut Chrome,
) -> Vec<UserLineAction> {
    let mut actions = Vec::new();
    let id = egui::Id::unique("user-line");
    let row_width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(row_width, USER_ROW), egui::Sense::hover());
    let response = ui.interact(rect, id, egui::Sense::click());
    // Подсветка текущего кадра: rect прошлого кадра отставал, и когда список над строкой
    // менял расклад, «карточка» рисовалась по старому месту — аватар вылезал из неё.
    if response.hovered() {
        ui.painter().rect_filled(rect, 8.0, theme::SURFACE);
    }
    let caption = format!("{} · @{}", account.display_name, account.username);
    // Измеряем, а не угадываем: текст кнопки 12 px с полями темы, подпись — 14 px
    // тяжёлым семейством. Зазор подписи: аватар 32, промежутки после него.
    let measure =
        |text: &str, font: egui::FontId| ui.painter().layout_no_wrap(text.to_owned(), font, theme::TEXT).size().x;
    let caption_size = measure(&caption, egui::FontId::new(14.0, theme::heavy_family()));
    let sign_out_size = measure(SIGN_OUT, egui::FontId::proportional(12.0)) + 2.0 * ui.style().spacing.button_padding.x;
    let show_button = row_width - CAPTION_LEAD >= caption_size + sign_out_size + widgets::ROW_INSET + 24.0;
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(widgets::ROW_INSET, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    // Аватар по постоянному идентификатору: цвет стабилен, имя его не меняет (Р18).
    widgets::avatar(&mut row, &account.display_name, &account.id, 32.0);
    row.add_space(6.0);
    let caption_label = || {
        egui::Label::new(egui::RichText::new(&caption).font(egui::FontId::new(14.0, theme::heavy_family()))).truncate()
    };
    if let Some(status) = status {
        // Сайдбар сервера (У5 5.4): подпись и строка статуса — столбцом; обе срезаются
        // многоточием, чтобы длинное имя или комната не вылезли из строки — и не
        // зашли под видимую кнопку «Выйти» (инцидент приёмки 2026-12-02). Предел
        // колонки — левый край кнопки минус тот же запас, что в `show_button`.
        let text_limit = if show_button {
            rect.right() - widgets::ROW_INSET - sign_out_size - 24.0
        } else {
            rect.right() - widgets::ROW_INSET
        };
        row.vertical(|ui| {
            ui.set_max_width(text_limit - ui.max_rect().left());
            ui.spacing_mut().item_spacing.y = STATUS_GAP;
            ui.add(caption_label());
            ui.add(
                egui::Label::new(
                    egui::RichText::new(status.text())
                        .size(12.0)
                        .color(status.state.color()),
                )
                .truncate(),
            );
        });
    } else {
        // «Ваши серверы» (У5 5.2): одна строка — расклад та же, что была до строки статуса.
        row.add(caption_label());
    }
    if show_button {
        row.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Кнопка не упирается в край строки — как содержимое строк прототипа.
            ui.add_space(widgets::ROW_INSET);
            if widgets::small_button(ui, SIGN_OUT).clicked() {
                actions.push(UserLineAction::SignOut);
            }
        });
    }
    // Строка регистрируется до содержимого: клик по любому месту строки, кроме кнопки
    // «Выйти», доходит до неё и открывает поповер.
    if response.clicked() {
        chrome.user_open = true;
        actions.push(UserLineAction::ShowMenu);
    }
    actions.extend(user_popover(&response, account, chrome));
    actions
}

/// Поповер строки пользователя (У5 5.4): заголовок «Имя · @логин», пункты «Профиль»
/// и «Выйти из учётной записи». Клик мимо и Esc закрывают.
fn user_popover(anchor: &egui::Response, account: &Account, chrome: &mut Chrome) -> Vec<UserLineAction> {
    let mut actions = Vec::new();
    let mut open = chrome.user_open;
    let mut picked: Option<UserLineAction> = None;
    egui::Popup::from_response(anchor)
        .open_bool(&mut open)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .align(egui::RectAlign::TOP_START) // над строкой пользователя, как в прототипе
        .show(|ui| {
            ui.set_min_width(220.0);
            // Заголовок поповера — «Имя · @логин» (У5 5.4).
            ui.label(
                egui::RichText::new(format!("{} · @{}", account.display_name, account.username))
                    .small()
                    .color(theme::TEXT_TERTIARY),
            );
            if ui.selectable_label(false, PROFILE).clicked() {
                picked = Some(UserLineAction::Profile);
            }
            if ui.selectable_label(false, SIGN_OUT_ACCOUNT).clicked() {
                picked = Some(UserLineAction::SignOut);
            }
        });
    if picked.is_some() {
        // Диалог откроется (или произойдёт выход) поверх — поповер больше не нужен.
        open = false;
    }
    // Клик мимо (и Esc) сбрасывает `user_open` через открытый поповер.
    chrome.user_open = open;
    actions.extend(picked);
    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room() -> RoomInfo {
        RoomInfo {
            id: "default".into(),
            name: "Default".into(),
        }
    }

    /// Учётная запись пользователя: «Дима» с логином «dima» и постоянным
    /// идентификатором «me-id» — как в тестах окна (`testkit::account`).
    fn account() -> Account {
        Account {
            id: "me-id".into(),
            username: "dima".into(),
            display_name: "Дима".into(),
            is_admin: false,
        }
    }

    fn rows() -> Vec<ParticipantRow> {
        vec![
            ParticipantRow {
                identity: "me".into(),
                name: "Дима".into(),
                is_self: true,
                speaking: true,
                microphone_on: true,
                screen_on: false,
                screen_codec: String::new(),
            },
            ParticipantRow {
                identity: "a".into(),
                name: "Анна".into(),
                is_self: false,
                speaking: false,
                microphone_on: false,
                screen_on: true,
                screen_codec: String::new(),
            },
        ]
    }

    /// Нарисованные тексты кадра с их положением.
    type Texts = Vec<(String, egui::Pos2)>;

    /// Клик по точке над последним кадром сайдбара: кадры нажатия и отпускания.
    fn click_at(
        ctx: &egui::Context,
        occupants: &[Occupant<'_>],
        flags: RoomFlags,
        status: StatusLine,
        pos: egui::Pos2,
    ) -> Vec<ShellAction> {
        let press = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        let room = room();
        let server = Server {
            name: "Штаб",
            room: &room,
        };
        let mut actions = Vec::new();
        for event in [press(pos, true), press(pos, false)] {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(SIDEBAR_WIDTH, 800.0),
                )),
                events: vec![event],
                ..Default::default()
            };
            let mut chrome = Chrome::default();
            let output = ctx.run_ui(input, |ui| {
                actions = show_sidebar(ui, server, occupants, flags, status, &account(), &mut chrome);
            });
            output.drop_without_applying_deltas();
        }
        actions
    }

    /// Рисует сайдбар 232×800 и возвращает действия, тексты и фигуры второго кадра.
    /// `chrome` — состояние меню и поповера между кадрами.
    fn show_offscreen(
        ctx: &egui::Context,
        occupants: &[Occupant<'_>],
        flags: RoomFlags,
        status: StatusLine,
        chrome: Chrome,
    ) -> (Vec<ShellAction>, Texts, Vec<egui::Shape>) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(SIDEBAR_WIDTH, 800.0),
            )),
            ..Default::default()
        };
        let room = room();
        let server = Server {
            name: "Штаб",
            room: &room,
        };
        let mut chrome = chrome;
        ctx.run_ui(input.clone(), |ui| {
            let _ = show_sidebar(ui, server, occupants, flags, status, &account(), &mut chrome);
        })
        .drop_without_applying_deltas();
        let mut actions = Vec::new();
        let mut output = ctx.run_ui(input, |ui| {
            actions = show_sidebar(ui, server, occupants, flags, status, &account(), &mut chrome);
        });
        let shapes = std::mem::take(&mut output.shapes);
        output.drop_without_applying_deltas();
        let texts = shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) => Some((text.galley.text().to_string(), text.pos)),
                _ => None,
            })
            .collect();
        let shapes = shapes.into_iter().map(|clipped| clipped.shape).collect();
        (actions, texts, shapes)
    }

    #[test]
    fn clicking_on_the_room_row_text_opens_the_room() {
        // Клик ровно по имени комнаты в строке сайдбара: метки без выделения текста
        // (тема) не перехватывают клик, и строка комнаты получает его целиком.
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let flags = RoomFlags {
            active: true,
            ..RoomFlags::default()
        };
        let (_, texts, _) = show_offscreen(&ctx, &[], flags, StatusLine::InRoom, Chrome::default());
        let target = texts.iter().find(|(t, _)| t == "Default").map_or_else(
            || panic!("имя комнаты не нарисовано"),
            |(_, pos)| *pos + egui::vec2(14.0, 8.0),
        );
        let actions = click_at(&ctx, &[], flags, StatusLine::InRoom, target);
        assert!(
            actions.iter().any(|a| matches!(a, ShellAction::RoomRow)),
            "клик по тексту строки комнаты входит в комнату"
        );
    }

    /// Рисует `user_line` заданной ширины двумя кадрами — в форме «Ваших серверов»
    /// (без строки статуса, У5 5.2); отдаёт действия, тексты и залитые круги (диски аватаров).
    fn draw_user_line(
        ctx: &egui::Context,
        width: f32,
        popover_open: bool,
    ) -> (Vec<UserLineAction>, Texts, Vec<(egui::Color32, f32)>) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 120.0))),
            ..Default::default()
        };
        let mut chrome = Chrome {
            menu_open: false,
            user_open: popover_open,
        };
        let mut actions = Vec::new();
        let mut texts = Texts::new();
        let mut disks = Vec::new();
        // Первый кадр знакомит поповер со своим размером; смотрим второй.
        for _ in 0..2 {
            let mut output = ctx.run_ui(input.clone(), |ui| {
                actions = user_line(ui, &account(), None, &mut chrome);
            });
            let shapes = std::mem::take(&mut output.shapes);
            output.drop_without_applying_deltas();
            texts = shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) => Some((text.galley.text().to_string(), text.pos)),
                    _ => None,
                })
                .collect();
            disks = shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    // Залитые круги — диски аватаров; контурных кругов у строки нет.
                    egui::Shape::Circle(circle) if circle.fill != egui::Color32::TRANSPARENT => {
                        Some((circle.fill, circle.radius))
                    }
                    _ => None,
                })
                .collect();
        }
        (actions, texts, disks)
    }

    /// Строка пользователя (Р14, У5 5.4): «Имя · @логин», кнопка «Выйти» (место есть —
    /// строка в ширину «Ваших серверов») и аватар, чей диск красится по постоянному
    /// идентификатору учётки (Р18).
    #[test]
    fn user_line_shows_name_login_and_avatar_by_account_id() {
        // Фикстура: по идентификатору и по имени цвета разные — иначе тест ничего не ловит.
        assert_ne!(
            widgets::avatar_color("me-id"),
            widgets::avatar_color("Дима"),
            "фикстура: цвет по id отличается от цвета по имени"
        );
        let ctx = egui::Context::default();
        let (actions, texts, disks) = draw_user_line(&ctx, 616.0, false);
        assert!(actions.is_empty(), "без ввода действий нет");
        let text = |s: &str| texts.iter().any(|(t, _)| t == s);
        assert!(text("Дима · @dima"), "строка — «<Имя> · @<логин>» (У5 5.4)");
        assert!(text(SIGN_OUT), "на строке кнопка «Выйти»");
        assert!(
            disks.contains(&(widgets::avatar_color("me-id"), 16.0)),
            "диск аватара 32 px красится по постоянному идентификатору (Р18): {disks:?}"
        );
        assert!(
            !disks.contains(&(widgets::avatar_color("Дима"), 16.0)),
            "цвета по имени больше нет: аватар — по `Account.id`"
        );
        // В сайдбаре 232 px кнопки нет (У5 5.4: «на списке серверов»), подпись точна.
        let (_, narrow, _) = draw_user_line(&ctx, SIDEBAR_WIDTH, false);
        let narrow_text = |s: &str| narrow.iter().any(|(t, _)| t == s);
        assert!(narrow_text("Дима · @dima"), "подпись не срезана");
        assert!(!narrow_text(SIGN_OUT), "в узкой строке «Выйти» нет — выход в поповере");
    }

    /// Длинная строка статуса срезается раньше видимой кнопки «Выйти» (OW-24,
    /// инцидент приёмки 2026-12-02): колонка текста не заходит под кнопку — правый
    /// край статуса левее левого края «Выйти».
    #[test]
    fn status_line_truncates_before_the_visible_sign_out_button() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 120.0))),
            ..Default::default()
        };
        let mut chrome = Chrome {
            menu_open: false,
            user_open: false,
        };
        // Длинное имя комнаты: статус заведомо не влезает и срезается многоточием.
        let long_room = RoomInfo {
            id: "long".into(),
            name: "Очень длинное название совещания по планированию".into(),
        };
        let status = UserStatus {
            state: StatusLine::InRoom,
            room: &long_room,
        };
        let mut texts: Vec<(String, egui::Rect)> = Vec::new();
        // Два кадра, как живое окно; смотрим второй.
        for _ in 0..2 {
            let mut output = ctx.run_ui(input.clone(), |ui| {
                let _ = user_line(ui, &account(), Some(status), &mut chrome);
            });
            let shapes = std::mem::take(&mut output.shapes);
            output.drop_without_applying_deltas();
            texts.clear();
            for clipped in &shapes {
                if let egui::Shape::Text(text) = &clipped.shape {
                    // Гелей хранится в локальных координатах — переводим в экранные.
                    texts.push((
                        text.galley.text().to_string(),
                        text.galley.rect.translate(text.pos.to_vec2()),
                    ));
                }
            }
        }
        let rect_of = |s: &str| texts.iter().find(|(t, _)| t == s).map(|(_, r)| *r);
        assert!(rect_of("Дима · @dima").is_some(), "подпись на месте");
        let sign_out = rect_of(SIGN_OUT).expect("на ширине 400 кнопка «Выйти» видна");
        let status_text = texts
            .iter()
            .find(|(t, _)| t.starts_with("В комнате"))
            .map(|(_, r)| *r)
            .expect("строка статуса нарисована");
        assert!(
            status_text.right() < sign_out.left(),
            "статус срезан раньше кнопки: правый край {status_text:?} левее «Выйти» {sign_out:?}",
        );
    }

    /// Поповер строки пользователя (У5 5.4): заголовок «Имя · @логин», пункты
    /// «Профиль» и «Выйти из учётной записи».
    #[test]
    fn popover_lists_profile_and_sign_out() {
        let ctx = egui::Context::default();
        let (_, texts, _) = draw_user_line(&ctx, SIDEBAR_WIDTH, true);
        let text = |s: &str| texts.iter().any(|(t, _)| t == s);
        assert!(text("Дима · @dima"), "заголовок поповера — «Имя · @логин»");
        assert!(text(PROFILE), "пункт «Профиль» — открывает диалог (У5 5.4)");
        assert!(text(SIGN_OUT_ACCOUNT), "пункт «Выйти из учётной записи»");
    }

    /// Меню сервера (У5 5.6, Р16): «К серверам», разделитель и красный «Покинуть
    /// сервер» — удаление из состава отделено от выхода к списку.
    #[test]
    fn server_menu_offers_to_servers_leave_server_and_separator() {
        let ctx = egui::Context::default();
        let chrome = Chrome {
            menu_open: true,
            user_open: false,
        };
        let (_, texts, shapes) = show_offscreen(&ctx, &[], RoomFlags::default(), StatusLine::NotInRoom, chrome);
        let text_rect = |s: &str| {
            texts
                .iter()
                .find(|(t, _)| t == s)
                .map_or_else(|| panic!("пункт «{s}» не нарисован"), |(_, pos)| *pos)
        };
        let to_servers_y = text_rect(TO_SERVERS).y;
        let leave_server_y = text_rect(LEAVE_SERVER).y;
        assert!(to_servers_y < leave_server_y, "«Покинуть сервер» — под «К серверам»");
        // Разделитель — горизонтальный отрезок строго между пунктами (У5 5.6).
        let separator = shapes.iter().any(|shape| match shape {
            egui::Shape::LineSegment { points, .. } => {
                let (from, to) = (points[0], points[1]);
                (from.y - to.y).abs() < 1.0 && from.y > to_servers_y && from.y < leave_server_y
            }
            _ => false,
        });
        assert!(separator, "между пунктами меню есть горизонтальный разделитель");
    }

    #[test]
    fn occupants_come_from_both_participant_kinds() {
        let member = RoomMember {
            identity: "a".into(),
            name: "Анна".into(),
            microphone_on: false,
            screen_on: true,
        };
        let from_member = Occupant::from(&member);
        assert_eq!(
            (
                from_member.name,
                from_member.identity,
                from_member.microphone_on,
                from_member.is_self,
                from_member.speaking
            ),
            ("Анна", "a", false, false, false)
        );
        let rows = rows();
        let from_row = Occupant::from(&rows[0]);
        assert_eq!(
            (
                from_row.name,
                from_row.is_self,
                from_row.speaking,
                from_row.microphone_on
            ),
            ("Дима", true, true, true)
        );
    }

    #[test]
    fn in_room_sidebar_lists_everyone_including_the_user() {
        let ctx = egui::Context::default();
        let rows = rows();
        let occupants: Vec<Occupant<'_>> = rows.iter().map(Occupant::from).collect();
        let (_, texts, _) = show_offscreen(
            &ctx,
            &occupants,
            RoomFlags {
                active: true,
                screen_on: true,
                recording: true,
            },
            StatusLine::in_room(true),
            Chrome::default(),
        );
        let text = |s: &str| texts.iter().any(|(t, _)| t == s);
        assert!(text("Штаб"), "шапка сервера");
        assert!(text("Комнаты"));
        assert!(text("Default"), "строка комнаты");
        assert!(
            text("Дима") && text("(вы)") && text("Анна"),
            "в комнате в сайдбаре все, включая себя"
        );
        assert!(
            text("Дима · @dima"),
            "низ сайдбара — строка пользователя «Имя · @логин» (Р14)"
        );
        assert!(
            text("В комнате Default"),
            "под именем — строка статуса «В комнате <комната>» (У5 5.4)"
        );
        assert!(!text("Без шумоподавления"), "строки «Без шумоподавления» больше нет");
    }

    #[test]
    fn lobby_sidebar_keeps_the_user_out_of_the_room() {
        let ctx = egui::Context::default();
        let rows = rows();
        let occupants: Vec<Occupant<'_>> = rows[1..].iter().map(Occupant::from).collect();
        let (_, texts, _) = show_offscreen(
            &ctx,
            &occupants,
            RoomFlags::default(),
            StatusLine::NotInRoom,
            Chrome::default(),
        );
        let text = |s: &str| texts.iter().any(|(t, _)| t == s);
        assert!(text("Анна") && !text("(вы)"), "в лобби в списке только остальные");
        assert!(text("Дима · @dima"), "строка пользователя на месте и в лобби");
        assert!(
            text("Вы не в комнате"),
            "в лобби строка статуса — «Вы не в комнате» (У5 5.4)"
        );
    }

    /// Строка статуса (У5 5.4, семантика прежнего `StatusLine`): где пользователь и что
    /// с его микрофоном; выключенный микрофон важнее всего (решение P2) и красный.
    #[test]
    fn status_line_names_where_the_user_is() {
        assert_eq!(StatusLine::NotInRoom.text(&room()), "Вы не в комнате");
        assert_eq!(StatusLine::in_room(true).text(&room()), "В комнате Default");
        assert_eq!(StatusLine::in_room(false).text(&room()), "Микрофон выключен");
        assert!(StatusLine::MicrophoneOff.is_alert());
        assert!(!StatusLine::InRoom.is_alert());
        assert!(!StatusLine::NotInRoom.is_alert());
        assert_eq!(StatusLine::MicrophoneOff.color(), theme::RED_TEXT, "тревога — красным");
        assert_eq!(StatusLine::InRoom.color(), theme::TEXT_TERTIARY);
        assert_eq!(StatusLine::NotInRoom.color(), theme::TEXT_TERTIARY);
    }

    /// Выключенный микрофон в комнате (У5 5.4): строка статуса под именем — красное
    /// «Микрофон выключен», а не «В комнате <комната>».
    #[test]
    fn muted_microphone_replaces_the_room_in_the_status_line() {
        let ctx = egui::Context::default();
        let rows = rows();
        let occupants: Vec<Occupant<'_>> = rows.iter().map(Occupant::from).collect();
        let (_, texts, _) = show_offscreen(
            &ctx,
            &occupants,
            RoomFlags {
                active: true,
                ..RoomFlags::default()
            },
            StatusLine::in_room(false),
            Chrome::default(),
        );
        let text = |s: &str| texts.iter().any(|(t, _)| t == s);
        assert!(text("Дима · @dima"), "строка пользователя на месте");
        assert!(text("Микрофон выключен"), "строка статуса — «Микрофон выключен»");
        assert!(
            !text("В комнате Default"),
            "выключенный микрофон важнее строки о комнате"
        );
    }
}
