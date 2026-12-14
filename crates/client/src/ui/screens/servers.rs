//! Экран «Ваши серверы» (У5, 5.1): список серверов с сервиса, строка состояния и
//! строка пользователя внизу (Р14).
//!
//! Сети экран не касается: список и статус приходят в `Servers` извне (машина состояний
//! окна), а экран только сообщает о намерениях пользователя — `ServersAction`. Строка
//! пользователя рисуется по учётной записи окна; пока её нет (молчаливая проверка
//! запуска), строки нет (Р8).

use crate::api::{Account, ServerBrief};
use crate::ui::screens::shell::{self, UserLineAction};
use crate::ui::screens::{self, SIDE, TOP};
use crate::ui::theme;
use crate::ui::widgets::{ROW_INSET, link_button, server_badge, status_row};

/// Действие пользователя на экране «Ваших серверов».
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServersAction {
    #[cfg(windows)]
    Meetings,
    /// Открыть сервер: клик по строке списка.
    Enter(ServerBrief),
    /// «Повторить» у строки «Сервер недоступен»: проверка сессии и список заново (Р8).
    Retry,
    /// Действие строки пользователя внизу: поповер и «Выйти» (Р14).
    User(UserLineAction),
}

/// Состояние списка (5.1): грузится, готов или сервис не ответил.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ServersStatus {
    /// Списка ещё нет — «Получаем список…».
    #[default]
    Loading,
    /// Список на экране; пустой — заглушка «Пока серверов нет…».
    Ready,
    /// Сервис не ответил — «Сервер недоступен» с «Повторить».
    Unavailable,
}

/// Состояние экрана «Ваших серверов».
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Servers {
    pub status: ServersStatus,
    /// Серверы с сервиса в порядке привычки: последний открытый — первый (Р10).
    pub list: Vec<ServerBrief>,
    /// Состояние строки пользователя между кадрами — открыт ли её поповер
    /// (`shell::Chrome`, как у лобби и комнаты).
    pub chrome: shell::Chrome,
}

/// Тексты экрана (У5, раздел 6).
const HEADING: &str = "Ваши серверы";
const EMPTY_LIST: &str = "Пока серверов нет — попросите администратора добавить вас.";
const LOADING: &str = "Получаем список…";
const NO_SERVER: &str = "Сервер недоступен";
const RETRY: &str = "Повторить";

/// Видимых строк списка — пять, дальше прокрутка (5.1); строка — 40 px, промежуток 2.
const ROW_HEIGHT: f32 = 40.0;
const VISIBLE_ROWS: f32 = 5.0;
const ROW_GAP: f32 = 2.0;
/// Заглушка пустого списка: рамка высотой 132 px по прототипу.
const EMPTY_HEIGHT: f32 = 132.0;
/// Строка состояния резервирует высоту и пустой (прототип: `min-height: 20px`).
const STATUS_HEIGHT: f32 = 20.0;

/// Рисует экран и возвращает действия пользователя за этот кадр. Строка пользователя
/// внизу — по учётной записи окна; `None` — строки нет (Р8).
pub fn show(ui: &mut egui::Ui, state: &mut Servers, account: Option<&Account>) -> Vec<ServersAction> {
    show_with_history(ui, state, account, false)
}

pub(crate) fn show_with_history(
    ui: &mut egui::Ui,
    state: &mut Servers,
    account: Option<&Account>,
    history: bool,
) -> Vec<ServersAction> {
    let mut actions = Vec::new();

    // Внизу окна — строка о шифровании (5.1); над ней — весь экран.
    screens::encryption_line(ui);

    egui::CentralPanel::default()
        .frame(egui::Frame::new().inner_margin(egui::Margin {
            left: SIDE,
            right: SIDE,
            top: TOP,
            bottom: 0,
        }))
        .show(ui, |ui| {
            // Знак приложения и заголовок (5.1).
            server_badge(ui, kiotalk_core::APP_NAME, 44.0);
            ui.add_space(20.0); // знак отстоит от заголовка на 28 с межвиджетным интервалом
            if history {
                ui.horizontal_wrapped(|ui| {
                    ui.heading(HEADING);
                    #[cfg(windows)]
                    if crate::ui::widgets::button(ui, "Встречи").clicked() {
                        actions.push(ServersAction::Meetings);
                    }
                });
            } else {
                ui.heading(HEADING);
            }
            ui.add_space(14.0); // список на 22 ниже заголовка
            match state.status {
                ServersStatus::Ready if state.list.is_empty() => {
                    empty_list(ui);
                }
                ServersStatus::Ready => server_list(ui, &state.list, &mut actions),
                // Списка нет — одна строка состояния (прототип: `loading` и `noServer` без списка).
                ServersStatus::Loading | ServersStatus::Unavailable => {}
            }
            status_line(ui, state, &mut actions);
            // Строка пользователя над строкой о шифровании (У5 5.2, Р14): поповер
            // строки — общая `shell::user_line`, состояние — в `chrome` экрана;
            // строки статуса на списке нет (У5 5.2).
            if let Some(account) = account {
                let shown = shell::user_line(ui, account, None, &mut state.chrome);
                actions.extend(shown.into_iter().map(ServersAction::User));
            }
        });

    actions
}

/// Заглушка пустого списка: рамка, подпись по центру (5.1; в прототипе — `place-items:center`).
fn empty_list(ui: &mut egui::Ui) -> egui::Rect {
    egui::Frame::new()
        .stroke(egui::Stroke::new(1.0, theme::LINE_STRONG))
        .corner_radius(10.0)
        .inner_margin(egui::Margin::symmetric(16, 16))
        .show(ui, |ui| {
            let (rect, _) =
                ui.allocate_exact_size(egui::vec2(ui.available_width(), EMPTY_HEIGHT), egui::Sense::hover());
            // Расклад egui по вертикали не центрует — подпись рисуется сама, по центру рамки.
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                EMPTY_LIST,
                egui::FontId::proportional(13.0),
                theme::TEXT_TERTIARY,
            );
            rect
        })
        .inner
}

/// Список серверов (5.1): рамка, внутри видно пять строк, дальше прокрутка; клик по
/// строке — войти.
fn server_list(ui: &mut egui::Ui, servers: &[ServerBrief], actions: &mut Vec<ServersAction>) {
    egui::Frame::new()
        .stroke(egui::Stroke::new(1.0, theme::LINE))
        .corner_radius(10.0)
        .inner_margin(egui::Margin::same(4))
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .max_height(ROW_HEIGHT * VISIBLE_ROWS + ROW_GAP * (VISIBLE_ROWS - 1.0))
                .id_salt("servers-list")
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = ROW_GAP;
                    for server in servers {
                        if server_row(ui, server).clicked() {
                            actions.push(ServersAction::Enter(server.clone()));
                        }
                    }
                });
        });
}

/// Строка сервера: знак и имя (5.1). Клик по строке — войти.
fn server_row(ui: &mut egui::Ui, server: &ServerBrief) -> egui::Response {
    let row_id = egui::Id::unique(("servers-row", server.id.as_str()));
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_HEIGHT), egui::Sense::hover());
    let row = ui.interact(rect, row_id, egui::Sense::click());
    // Подсветка наведения текущего кадра: рисуется до содержимого, чтобы не закрыть текст.
    if row.hovered() {
        ui.painter().rect_filled(rect, 8.0, theme::SURFACE);
    }
    let mut row_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(ROW_INSET, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    server_badge(&mut row_ui, &server.name, 26.0);
    row_ui.add_space(2.0); // знак и имя в 10 друг от друга (прототип: `gap: 10px`)
    row_ui.label(&server.name);
    row
}

/// Строка состояния под списком (5.1): «Получаем список…» с спиннером, «Сервер
/// недоступен» с «Повторить»; в готовом списке — пустая, высота зарезервирована.
fn status_line(ui: &mut egui::Ui, state: &Servers, actions: &mut Vec<ServersAction>) {
    ui.vertical(|ui| {
        ui.set_min_height(STATUS_HEIGHT);
        match state.status {
            ServersStatus::Ready => {}
            ServersStatus::Loading => status_row(ui, true, LOADING),
            ServersStatus::Unavailable => {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(NO_SERVER).small().color(theme::RED_TEXT));
                    if link_button(ui, RETRY).clicked() {
                        actions.push(ServersAction::Retry);
                    }
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Учётная запись пользователя: как в тестах окна (`testkit::account`).
    fn account() -> Account {
        Account {
            id: "me-id".into(),
            username: "dima".into(),
            display_name: "Дима".into(),
            is_admin: false,
        }
    }

    /// Нарисованные тексты кадра с их положением.
    type Texts = Vec<(String, egui::Pos2)>;

    /// Рисует окно 760×600 без ввода и возвращает действия пользователя и тексты кадра.
    fn show_offscreen(ctx: &egui::Context, state: &mut Servers) -> (Vec<ServersAction>, Texts) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(760.0, 600.0))),
            ..Default::default()
        };
        ctx.run_ui(input.clone(), |ui| {
            let _ = show(ui, state, Some(&account()));
        })
        .drop_without_applying_deltas();
        let mut actions = Vec::new();
        let mut output = ctx.run_ui(input, |ui| actions = show(ui, state, Some(&account())));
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

    /// Список из пар (идентификатор, имя), как у прототипа: три сервера.
    fn list(servers: &[(&str, &str)]) -> Vec<ServerBrief> {
        servers
            .iter()
            .map(|(id, name)| ServerBrief {
                id: (*id).to_string(),
                name: (*name).to_string(),
            })
            .collect()
    }

    /// Клик по точке над последним кадром: кадр нажатия и кадр отпускания.
    fn click_at(ctx: &egui::Context, state: &mut Servers, pos: egui::Pos2) -> Vec<ServersAction> {
        let press = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        let mut actions = Vec::new();
        for event in [press(pos, true), press(pos, false)] {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(760.0, 600.0))),
                events: vec![event],
                ..Default::default()
            };
            let output = ctx.run_ui(input, |ui| actions = show(ui, state, Some(&account())));
            output.drop_without_applying_deltas();
        }
        actions
    }

    /// Экран со списком из одного сервера — для кликов.
    fn one_server() -> Servers {
        Servers {
            status: ServersStatus::Ready,
            list: list(&[("id-штаб", "Штаб")]),
            chrome: shell::Chrome::default(),
        }
    }

    #[test]
    fn empty_list_shows_the_placeholder_and_the_heading() {
        let ctx = egui::Context::default();
        let mut state = Servers {
            status: ServersStatus::Ready,
            list: Vec::new(),
            chrome: shell::Chrome::default(),
        };
        let (actions, texts) = show_offscreen(&ctx, &mut state);
        assert!(actions.is_empty(), "без ввода действий нет");
        let text = |s: &str| texts.iter().any(|(t, _)| t == s);
        assert!(text(HEADING));
        assert!(text(EMPTY_LIST));
        assert!(text("Соединение защищено шифрованием"));
        assert!(!text("Добавить сервер") && !text("Забыть"), "кнопок мира ссылок нет");
        assert!(
            !text(LOADING) && !text(NO_SERVER),
            "пустой готовый список — без строки состояния"
        );
        // Строка пользователя на месте: учётная запись известна (Р14).
        assert!(text("Дима · @dima"), "низ окна — строка пользователя «Имя · @логин»");
    }

    /// Строки пользователя нет, пока учётной записи нет (Р8): молчаливая проверка
    /// запуска ещё идёт или не удалась.
    #[test]
    fn user_line_waits_for_the_account() {
        let ctx = egui::Context::default();
        let mut state = Servers {
            status: ServersStatus::Loading,
            list: Vec::new(),
            chrome: shell::Chrome::default(),
        };
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(760.0, 600.0))),
            ..Default::default()
        };
        let mut texts = Texts::new();
        for _ in 0..2 {
            let mut output = ctx.run_ui(input.clone(), |ui| {
                let _ = show(ui, &mut state, None);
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
        }
        assert!(
            !texts.iter().any(|(t, _)| t == "Дима · @dima") && !texts.iter().any(|(t, _)| t == "Выйти"),
            "без учётной записи строки пользователя нет (Р8)"
        );
        assert!(texts.iter().any(|(t, _)| t == LOADING));
    }

    #[test]
    fn rows_offer_to_enter() {
        let ctx = egui::Context::default();
        let mut state = Servers {
            status: ServersStatus::Ready,
            list: list(&[("id-штаб", "Штаб"), ("id-кладовка", "Кладовка")]),
            chrome: shell::Chrome::default(),
        };
        let (actions, texts) = show_offscreen(&ctx, &mut state);
        for name in ["Штаб", "Кладовка"] {
            assert!(texts.iter().any(|(t, _)| t == name), "{name} не нарисован");
        }
        assert!(!texts.iter().any(|(t, _)| t == "Забыть"), "строка — только имя");
        assert!(
            !actions.iter().any(|a| matches!(a, ServersAction::Enter(_))),
            "кликов в пустом кадре нет"
        );
    }

    #[test]
    fn clicking_on_the_row_text_enters_the_server() {
        // Клик ровно по имени строки — не по пустому месту рядом. С egui-дефолтом
        // `selectable_labels` метки чувствуют клики и, стоя поверх строки, съедают клик
        // по своему тексту; тема приложения выключает выделение — клик доходит до строки.
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut state = one_server();
        let (_, texts) = show_offscreen(&ctx, &mut state);
        let target = texts.iter().find(|(t, _)| t == "Штаб").map_or_else(
            || panic!("«Штаб» не нарисован"),
            |(_, pos)| *pos + egui::vec2(12.0, 8.0),
        );
        let actions = click_at(&ctx, &mut state, target);
        assert!(
            actions
                .iter()
                .any(|a| matches!(a, ServersAction::Enter(server) if server.name == "Штаб")),
            "клик по тексту строки входит на сервер"
        );
    }

    #[test]
    fn status_rows_name_their_cases() {
        let ctx = egui::Context::default();
        let text = |texts: &Texts, s: &str| texts.iter().any(|(t, _)| t == s);

        let mut state = Servers {
            status: ServersStatus::Loading,
            list: Vec::new(),
            chrome: shell::Chrome::default(),
        };
        let (_, texts) = show_offscreen(&ctx, &mut state);
        assert!(text(&texts, LOADING), "«Получаем список…» нарисовано");
        assert!(!text(&texts, RETRY), "у загрузки «Повторить» нет");

        let mut state = Servers {
            status: ServersStatus::Unavailable,
            list: Vec::new(),
            chrome: shell::Chrome::default(),
        };
        let (_, texts) = show_offscreen(&ctx, &mut state);
        assert!(text(&texts, NO_SERVER), "«Сервер недоступен» нарисовано");
        let retry = texts.iter().find(|(t, _)| t == RETRY).map_or_else(
            || panic!("«Повторить» не нарисован"),
            |(_, pos)| egui::Rect::from_min_size(*pos, egui::vec2(60.0, 18.0)).center(),
        );
        let actions = click_at(&ctx, &mut state, retry);
        assert_eq!(actions, [ServersAction::Retry], "«Повторить» — действие Retry");

        let mut state = one_server();
        let (_, texts) = show_offscreen(&ctx, &mut state);
        assert!(
            !text(&texts, LOADING) && !text(&texts, NO_SERVER) && !text(&texts, RETRY),
            "готовый список — без строки состояния"
        );
    }

    /// Загрузка и недоступность рисуют только строку состояния: списка на экране нет
    /// (прототип: `S.loading || S.noServer ? '' : …`).
    #[test]
    fn loading_and_unavailable_draw_no_list() {
        let ctx = egui::Context::default();
        for status in [ServersStatus::Loading, ServersStatus::Unavailable] {
            let mut state = Servers {
                status,
                list: list(&[("id-штаб", "Штаб")]),
                chrome: shell::Chrome::default(),
            };
            let (_, texts) = show_offscreen(&ctx, &mut state);
            assert!(
                !texts.iter().any(|(t, _)| t == "Штаб"),
                "{status:?}: список не рисуется"
            );
        }
    }

    #[test]
    fn empty_list_caption_is_centred_in_its_frame() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(616.0, 400.0))),
            ..Default::default()
        };
        let mut frame = egui::Rect::NOTHING;
        let output = ctx.run_ui(input, |ui| frame = empty_list(ui));
        let caption = output.shapes.iter().find_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) if text.galley.text() == EMPTY_LIST => {
                Some(egui::Rect::from_min_size(text.pos, text.galley.size()))
            }
            _ => None,
        });
        output.drop_without_applying_deltas();
        let caption = caption.expect("подпись пустого списка нарисована");
        assert!(
            (caption.center().y - frame.center().y).abs() < 2.0,
            "подпись не по вертикали в центре рамки: {caption:?} в {frame:?}"
        );
        assert!(
            (caption.center().x - frame.center().x).abs() < 2.0,
            "подпись не по горизонтали в центре рамки: {caption:?} в {frame:?}"
        );
    }
}
