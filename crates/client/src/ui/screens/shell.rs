//! Оболочка сервера (5.3): сайдбар — шапка сервера с меню, раздел «Комнаты» со строкой
//! комнаты, кто в ней, и строка пользователя с поповером «Имя».
//!
//! Сайдбар один на лобби и комнату: `shell` не знает про `Lobby` — данные приходят
//! аргументами, а между кадрами живут в `Chrome`. Панель создаёт вызывающий
//! (`lobby_screen::show`); `shell` рисует содержимое и держит размеры раскладки —
//! сайдбар 232 px, шапка над основной областью 48 px (7.3).

use crate::api::{ApiParticipant, RoomInfo};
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
const USER_ROW: f32 = 44.0;

/// Тексты сайдбара (спека интерфейса 5.3, P2).
const ROOMS: &str = "Комнаты";
const ADD_ROOM_HINT: &str = "В первой версии одна комната";
const NOT_IN_ROOM: &str = "Вы не в комнате";
const MICROPHONE_OFF: &str = "Микрофон выключен";
const INVITE_LINK: &str = "Пригласить по ссылке";
const EXIT_SERVER: &str = "Выйти с сервера";
const NAME: &str = "Имя";
const SAVE: &str = "Сохранить";
const CANCEL: &str = "Отмена";

/// Сервер и комната, к которым относится сайдбар.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Server<'a> {
    pub name: &'a str,
    pub room: &'a RoomInfo,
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

impl<'a> From<&'a ApiParticipant> for Occupant<'a> {
    fn from(participant: &'a ApiParticipant) -> Self {
        Self {
            name: &participant.name,
            identity: &participant.identity,
            is_self: false,
            speaking: false,
            microphone_on: participant.microphone_on,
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

/// Строка под именем пользователя (5.3, решение P2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusLine {
    /// Пользователь в лобби.
    NotInRoom,
    InRoom,
    /// Выключенный микрофон: важнее всего, пишется красным.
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

    #[must_use]
    pub fn text(self, room: &RoomInfo) -> String {
        match self {
            Self::NotInRoom => NOT_IN_ROOM.to_string(),
            Self::InRoom => format!("В комнате {}", room.name),
            Self::MicrophoneOff => MICROPHONE_OFF.to_string(),
        }
    }

    /// Красным ли писать строку.
    #[must_use]
    pub fn is_alert(self) -> bool {
        matches!(self, Self::MicrophoneOff)
    }
}

/// Состояние сайдбара между кадрами: открытое меню сервера и черновик имени.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Chrome {
    pub menu_open: bool,
    /// Черновик поповера «Имя»; `None` — поповер закрыт.
    pub name_draft: Option<String>,
}

/// Действие пользователя в сайдбаре — общее для лобби и комнаты.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellAction {
    /// «Пригласить по ссылке» в меню шапки.
    CopyLink,
    /// «Выйти с сервера» в меню шапки.
    ExitServer,
    /// Клик по строке комнаты.
    RoomRow,
    /// «Сохранить» в поповере имени; в значении — имя после trim.
    SaveName(String),
    /// «Отмена» в поповере имени.
    CancelName,
}

/// Рисует сайдбар и возвращает действия пользователя.
pub fn show_sidebar(
    ui: &mut egui::Ui,
    server: Server<'_>,
    occupants: &[Occupant<'_>],
    flags: RoomFlags,
    status: StatusLine,
    user_name: &str,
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
        // Строка пользователя прибита к низу сайдбара (5.3).
        let user_row = ui
            .with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                ui.add_space(6.0);
                let row = user_row(ui, server.room, status, user_name, chrome);
                ui.add_space(6.0);
                ui.separator();
                row
            })
            .inner;
        // Поповер «Имя» над строкой пользователя (решение 19).
        actions.extend(show_user_popover(&user_row, chrome));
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
            if ui.selectable_label(false, INVITE_LINK).clicked() {
                actions.push(ShellAction::CopyLink);
            }
            if ui.selectable_label(false, EXIT_SERVER).clicked() {
                actions.push(ShellAction::ExitServer);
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

/// Строка пользователя: аватар, имя и строка под ним; клик открывает поповер «Имя».
fn user_row(
    ui: &mut egui::Ui,
    room: &RoomInfo,
    status: StatusLine,
    user_name: &str,
    chrome: &mut Chrome,
) -> egui::Response {
    let id = egui::Id::unique("lobby-user-row");
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), USER_ROW), egui::Sense::hover());
    let response = ui.interact(rect, id, egui::Sense::click());
    // Подсветка текущего кадра: rect прошлого кадра отставал, и когда список над строкой
    // менял расклад, «карточка» рисовалась по старому месту — аватар вылезал из неё.
    if response.hovered() {
        ui.painter().rect_filled(rect, 8.0, theme::SURFACE);
    }
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(widgets::ROW_INSET, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    widgets::avatar(&mut row, user_name, user_name, 32.0);
    row.add_space(6.0);
    row.vertical(|ui| {
        ui.label(egui::RichText::new(user_name).font(egui::FontId::new(14.0, theme::heavy_family())));
        // Выключенный микрофон — красным (решение P2).
        let color = if status.is_alert() {
            theme::RED_TEXT
        } else {
            theme::TEXT_TERTIARY
        };
        ui.label(egui::RichText::new(status.text(room)).size(12.0).color(color));
    });
    if response.clicked() {
        chrome.name_draft = Some(user_name.to_string());
    }
    response
}

/// Поповер «Имя» над строкой пользователя: поле до 64 символов, «Сохранить» — только
/// с непустым именем после trim (решение 19), «Отмена». Клик мимо закрывает поповер
/// и отбрасывает черновик.
pub fn show_user_popover(anchor: &egui::Response, chrome: &mut Chrome) -> Vec<ShellAction> {
    let mut actions = Vec::new();
    let Some(mut draft) = chrome.name_draft.clone() else {
        return actions;
    };
    let mut open = true;
    egui::Popup::from_response(anchor)
        .open_bool(&mut open)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .align(egui::RectAlign::TOP_START) // над строкой пользователя, как в прототипе
        .show(|ui| {
            let name_label = ui.label(egui::RichText::new(NAME).small().color(theme::TEXT_TERTIARY));
            ui.add(
                egui::TextEdit::singleline(&mut draft)
                    .id_salt("lobby-name-field")
                    .char_limit(64)
                    .text_color(theme::TEXT)
                    // Ширина поля задаёт ширину поповера (240 из макета 7.3): `available_width`
                    // внутри Popup растёт вместе с поповером — петля раздувала его до ~600px
                    // (инцидент приёмки 2026-11-27, эталон `shell_user_popover`).
                    .desired_width(240.0),
            )
            // Подпись над полем — его доступное имя: без связки поле поповера
            // не проходит проверку доступности приёмки (как в `widgets::field`).
            .labelled_by(name_label.id);
            // Ряд кнопок — ровно в 240 из макета: right-to-left в поповере забирает всю
            // доступную ширину, а доступная ширина Popup растёт от контента — петля
            // раздувала поповер до ~600px (инцидент приёмки 2026-11-27).
            ui.allocate_ui_with_layout(
                egui::vec2(240.0, 30.0),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    // «Сохранить» недоступна при пустом trim (решение 19).
                    let save = ui.add_enabled(
                        !draft.trim().is_empty(),
                        egui::Button::new(egui::WidgetText::from(SAVE).size(12.0))
                            .fill(theme::SURFACE)
                            .corner_radius(10.0),
                    );
                    if save.clicked() {
                        actions.push(ShellAction::SaveName(draft.trim().to_owned()));
                    }
                    if widgets::small_button(ui, CANCEL).clicked() {
                        actions.push(ShellAction::CancelName);
                    }
                },
            );
        });
    if open {
        // Правки поля живут между кадрами в черновике.
        chrome.name_draft = Some(draft);
    } else {
        // Клик мимо или Esc: черновик отбрасывается.
        chrome.name_draft = None;
    }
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
                actions = show_sidebar(ui, server, occupants, flags, status, "Дима", &mut chrome);
            });
            output.drop_without_applying_deltas();
        }
        actions
    }

    /// Рисует сайдбар 232×800 и возвращает действия и тексты второго кадра.
    fn show_offscreen(
        ctx: &egui::Context,
        occupants: &[Occupant<'_>],
        flags: RoomFlags,
        status: StatusLine,
    ) -> (Vec<ShellAction>, Texts) {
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
        let mut chrome = Chrome::default();
        ctx.run_ui(input.clone(), |ui| {
            let _ = show_sidebar(ui, server, occupants, flags, status, "Дима", &mut chrome);
        })
        .drop_without_applying_deltas();
        let mut actions = Vec::new();
        let mut output = ctx.run_ui(input, |ui| {
            actions = show_sidebar(ui, server, occupants, flags, status, "Дима", &mut chrome);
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
        (actions, texts)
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
        let (_, texts) = show_offscreen(&ctx, &[], flags, StatusLine::NotInRoom);
        let target = texts.iter().find(|(t, _)| t == "Default").map_or_else(
            || panic!("имя комнаты не нарисовано"),
            |(_, pos)| *pos + egui::vec2(14.0, 8.0),
        );
        let actions = click_at(&ctx, &[], flags, StatusLine::NotInRoom, target);
        assert!(
            actions.iter().any(|a| matches!(a, ShellAction::RoomRow)),
            "клик по тексту строки комнаты входит в комнату"
        );
    }

    #[test]
    fn user_line_names_where_the_user_is() {
        assert_eq!(StatusLine::NotInRoom.text(&room()), "Вы не в комнате");
        assert_eq!(StatusLine::in_room(true).text(&room()), "В комнате Default");
        // Выключенный микрофон важнее всего (решение P2) и пишется красным.
        assert_eq!(StatusLine::in_room(false).text(&room()), "Микрофон выключен");
        assert!(StatusLine::MicrophoneOff.is_alert());
        assert!(!StatusLine::InRoom.is_alert());
        assert!(!StatusLine::NotInRoom.is_alert());
    }

    #[test]
    fn occupants_come_from_both_participant_kinds() {
        let api = ApiParticipant {
            identity: "a".into(),
            name: "Анна".into(),
            microphone_on: false,
            screen_on: true,
        };
        let from_api = Occupant::from(&api);
        assert_eq!(
            (
                from_api.name,
                from_api.identity,
                from_api.microphone_on,
                from_api.is_self,
                from_api.speaking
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
        let (_, texts) = show_offscreen(
            &ctx,
            &occupants,
            RoomFlags {
                active: true,
                screen_on: true,
                recording: true,
            },
            StatusLine::in_room(true),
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
            text("В комнате Default"),
            "строка пользователя говорит, что пользователь в комнате"
        );
        assert!(!text("Вы не в комнате"));
        assert!(!text("Без шумоподавления"), "строки «Без шумоподавления» больше нет");
    }

    #[test]
    fn lobby_sidebar_keeps_the_user_out_of_the_room() {
        let ctx = egui::Context::default();
        let rows = rows();
        let occupants: Vec<Occupant<'_>> = rows[1..].iter().map(Occupant::from).collect();
        let (_, texts) = show_offscreen(&ctx, &occupants, RoomFlags::default(), StatusLine::NotInRoom);
        let text = |s: &str| texts.iter().any(|(t, _)| t == s);
        assert!(text("Вы не в комнате"));
        assert!(text("Анна") && !text("(вы)"), "в лобби в списке только остальные");
    }
}
