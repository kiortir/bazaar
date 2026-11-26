//! Оболочка сервера (5.3): сайдбар — шапка сервера с меню, раздел «Комнаты» со строкой
//! комнаты и строка пользователя с поповером «Имя».
//!
//! Панель создаёт вызывающий (`lobby_screen::show`); `shell` рисует содержимое и держит
//! размеры раскладки — сайдбар 232 px, шапка над основной областью 48 px (7.3).

use crate::api::{ApiParticipant, RoomInfo};
use crate::lobby_screen::{Lobby, LobbyAction};
use crate::theme;
use crate::widgets::{avatar, mic_off_icon, server_badge};

/// Идентификатор и ширина сайдбара (7.3).
pub const SIDEBAR_ID: &str = "lobby-sidebar";
pub const SIDEBAR_WIDTH: f32 = 232.0;

/// Идентификатор и высота шапки над основной областью (7.3, решение P3).
pub const HEADER_ID: &str = "lobby-header";
pub const HEADER_HEIGHT: f32 = 48.0;

/// Высоты строк сайдбара: шапка сервера, строка комнаты, строка пользователя.
const HEADER_ROW: f32 = 40.0;
const ROOM_ROW: f32 = 32.0;
const USER_ROW: f32 = 44.0;

/// Тексты сайдбара (спека интерфейса 5.3, P2).
const ROOMS: &str = "Комнаты";
const ADD_ROOM_HINT: &str = "В первой версии одна комната";
const NOT_IN_ROOM: &str = "Вы не в комнате";
const INVITE_LINK: &str = "Пригласить по ссылке";
const EXIT_SERVER: &str = "Выйти с сервера";
const NAME: &str = "Имя";
const SAVE: &str = "Сохранить";
const CANCEL: &str = "Отмена";

/// Рисует сайдбар и возвращает действия пользователя.
pub fn show_sidebar(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    server_name: &str,
    room: &RoomInfo,
    participants: &[ApiParticipant],
    in_room: bool,
    lobby: &mut Lobby,
) -> Vec<LobbyAction> {
    let _ = ctx; // поповеры сами читают контекст из откликов; параметр — по контракту
    let mut actions = Vec::new();

    ui.vertical(|ui| {
        // Шапка сервера: знак, имя, по клику — меню сервера (5.3).
        let header = server_header(ui, server_name);
        if header.clicked() {
            lobby.menu_open = true;
        }
        actions.extend(show_server_menu(&header, lobby));

        ui.add_space(14.0);
        // Раздел «Комнаты» подписью строчными 13 px; справа — неактивный «+» (5.3).
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(ROOMS).small().color(theme::TEXT_TERTIARY));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Круглая малая кнопка-значок: в первой версии комната одна.
                let plus = egui::Button::new(egui::WidgetText::from("+").small().color(theme::TEXT_TERTIARY))
                    .fill(theme::SURFACE)
                    .corner_radius(9.0)
                    .min_size(egui::vec2(18.0, 18.0));
                ui.add_enabled(false, plus).on_disabled_hover_text(ADD_ROOM_HINT);
            });
        });
        ui.add_space(4.0);

        // Строка комнаты: имя, синяя точка показа экрана; под ней — кто в комнате.
        if room_row(ui, room, participants.iter().any(|participant| participant.screen_on)) {
            actions.push(LobbyAction::RoomRow);
        }
        occupants(ui, participants);

        // Строка пользователя прибита к низу сайдбара (5.3).
        let user_row = ui
            .with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                ui.add_space(6.0);
                let row = user_row(ui, room, in_room, lobby);
                ui.add_space(6.0);
                ui.separator();
                row
            })
            .inner;

        // Поповер «Имя» над строкой пользователя (решение 19).
        actions.extend(show_user_popover(&user_row, lobby));
    });

    actions
}

/// Шапка сервера: знак по имени и само имя; вся строка — цель клика (меню сервера).
fn server_header(ui: &mut egui::Ui, server_name: &str) -> egui::Response {
    let id = egui::Id::unique("lobby-server-header");
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), HEADER_ROW), egui::Sense::hover());
    let response = ui.interact(rect, id, egui::Sense::click());
    // Подсветка наведения с прошлого кадра: рисуется до содержимого, чтобы не закрыть текст.
    if let Some(previous) = ui.ctx().read_response(id) && previous.hovered() {
        ui.painter().rect_filled(previous.rect, 8.0, theme::SURFACE);
    }
    let mut row = ui.new_child(
        egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    server_badge(&mut row, server_name, 28.0);
    row.add_space(6.0);
    row.label(egui::RichText::new(server_name).font(egui::FontId::new(14.0, theme::heavy_family())));
    response
}

/// Меню сервера: поповер под шапкой, закрывается кликом мимо; состояние — `menu_open`.
fn show_server_menu(anchor: &egui::Response, lobby: &mut Lobby) -> Vec<LobbyAction> {
    let mut actions = Vec::new();
    let mut open = lobby.menu_open;
    egui::Popup::from_response(anchor)
        .open_bool(&mut open)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(180.0);
            if ui.selectable_label(false, INVITE_LINK).clicked() {
                actions.push(LobbyAction::CopyLink);
            }
            if ui.selectable_label(false, EXIT_SERVER).clicked() {
                actions.push(LobbyAction::ExitServer);
            }
        });
    // Клик мимо (и Esc) сбрасывает `menu_open` через открытый поповер.
    lobby.menu_open = open;
    actions
}

/// Строка комнаты: имя и точка показа экрана; клик по ней — `RoomRow`, тот же вход.
fn room_row(ui: &mut egui::Ui, room: &RoomInfo, screen_on: bool) -> bool {
    let id = egui::Id::unique("lobby-room-row");
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROOM_ROW), egui::Sense::hover());
    let response = ui.interact(rect, id, egui::Sense::click());
    if let Some(previous) = ui.ctx().read_response(id) && previous.hovered() {
        ui.painter().rect_filled(previous.rect, 8.0, theme::SURFACE);
    }
    let mut row = ui.new_child(
        egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    row.add_space(4.0);
    row.label(egui::RichText::new(&room.name).font(egui::FontId::new(14.0, theme::heavy_family())));
    row.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if screen_on {
            // Индикатор показа: синяя точка справа на строке комнаты (5.3).
            let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
            ui.painter().circle_filled(rect.center(), 3.0, theme::BLUE);
        }
    });
    response.clicked()
}

/// Кто в комнате: аватар 20 px, имя 12 px, у выключенного микрофона — перечёркнутый значок.
fn occupants(ui: &mut egui::Ui, participants: &[ApiParticipant]) {
    for participant in participants {
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            avatar(ui, &participant.name, &participant.identity, 20.0);
            ui.label(egui::RichText::new(&participant.name).size(12.0));
            if !participant.microphone_on {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                mic_off_icon(ui.painter(), rect.center(), 9.0, theme::TEXT_TERTIARY);
            }
        });
    }
}

/// Строка пользователя: аватар, имя и статус под ним; клик открывает поповер «Имя».
fn user_row(ui: &mut egui::Ui, room: &RoomInfo, in_room: bool, lobby: &mut Lobby) -> egui::Response {
    let id = egui::Id::unique("lobby-user-row");
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), USER_ROW), egui::Sense::hover());
    let response = ui.interact(rect, id, egui::Sense::click());
    if let Some(previous) = ui.ctx().read_response(id) && previous.hovered() {
        ui.painter().rect_filled(previous.rect, 8.0, theme::SURFACE);
    }
    // Имя в строке — сохранённое имя пользователя; правки живут в черновике поповера.
    let name = lobby.user_name.clone();
    let mut row = ui.new_child(
        egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    row.add_space(2.0);
    avatar(&mut row, &name, &name, 32.0);
    row.add_space(6.0);
    row.vertical(|ui| {
        ui.label(egui::RichText::new(&name).font(egui::FontId::new(14.0, theme::heavy_family())));
        // В лобби пользователь не в комнате (решение P2).
        let status =
            if in_room { format!("В комнате {}", room.name) } else { NOT_IN_ROOM.to_string() };
        ui.label(egui::RichText::new(status).size(12.0).color(theme::TEXT_TERTIARY));
    });
    if response.clicked() {
        lobby.name_draft = Some(lobby.user_name.clone());
    }
    response
}

/// Поповер «Имя» над строкой пользователя: поле до 64 символов, «Сохранить» — только
/// с непустым именем после trim (решение 19), «Отмена». Клик мимо закрывает поповер
/// и отбрасывает черновик.
pub fn show_user_popover(anchor: &egui::Response, lobby: &mut Lobby) -> Vec<LobbyAction> {
    let mut actions = Vec::new();
    let Some(mut draft) = lobby.name_draft.clone() else { return actions };
    let mut open = true;
    egui::Popup::from_response(anchor)
        .open_bool(&mut open)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .align(egui::RectAlign::TOP_START) // над строкой пользователя, как в прототипе
        .show(|ui| {
            ui.set_min_width(240.0);
            ui.label(egui::RichText::new(NAME).small().color(theme::TEXT_TERTIARY));
            ui.add(
                egui::TextEdit::singleline(&mut draft)
                    .id_salt("lobby-name-field")
                    .char_limit(64)
                    .text_color(theme::TEXT)
                    .desired_width(ui.available_width()),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // «Сохранить» недоступна при пустом trim (решение 19): та же компактная
                // кнопка, что в `widgets::small_button`, но с управляемой доступностью.
                let save = ui.add_enabled(
                    !draft.trim().is_empty(),
                    egui::Button::new(egui::WidgetText::from(SAVE).size(12.0))
                        .fill(theme::SURFACE)
                        .corner_radius(10.0),
                );
                if save.clicked() {
                    actions.push(LobbyAction::SaveName(draft.trim().to_owned()));
                }
                if crate::widgets::small_button(ui, CANCEL).clicked() {
                    actions.push(LobbyAction::CancelName);
                }
            });
        });
    if open {
        // Правки поля живут между кадрами в черновике.
        lobby.name_draft = Some(draft);
    } else {
        // Клик мимо или Esc: черновик отбрасывается.
        lobby.name_draft = None;
    }
    actions
}
