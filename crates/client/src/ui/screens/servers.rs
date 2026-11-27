//! Экран «Ваши серверы» (5.1): список запомненных серверов, забывание с подтверждением
//! и строка состояния запуска.
//!
//! Сети экран не касается: статус приходит в `Servers` извне (машина состояний окна,
//! задача 10), а экран только сообщает о намерениях пользователя — `ServersAction`.

use kiotalk_core::link::Link;
use kiotalk_core::settings::{RememberedServer, Settings};

use crate::api::ApiError;
use crate::ui::theme;
use crate::ui::widgets::{button, link_button, primary_button, server_badge, status_row};

/// Действие пользователя на экране «Ваших серверов».
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServersAction {
    /// Войти на сервер: клик по строке списка.
    Enter(RememberedServer),
    /// Открыть «Добавить сервер».
    OpenConnect,
    /// Зарезервировано: вопрос о забывании экран ставит сам — через `state.forget` при
    /// клике «Забыть» в строке (5.6), — поэтому действием `ForgetAsk` не порождается.
    /// Снимает вопрос машина состояний окна: `Forget` или `CancelForget`.
    #[expect(dead_code, reason = "вариант зарезервирован: вопрос ставится через `state.forget`")]
    ForgetAsk(String),
    /// «Забыть» в вопросе: убрать сервер из списка.
    Forget(String),
    /// Вопрос о забывании снят: фон диалога, Esc или «Отмена».
    CancelForget,
    /// Повторить проверку ссылки из строки состояния.
    Retry,
}

/// Строка состояния под списком: что с проверкой ссылки при запуске (решение 7).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Status {
    /// Список без проверок: обычный просмотр.
    #[default]
    None,
    /// Запрос идёт: «Проверяем ссылку…» (решение 7).
    Checking,
    /// Ответ сервиса; `link` — какую ссылку проверяли, «Повторить» повторяет её.
    Failed { link: Link, error: ApiError },
}

/// Состояние экрана «Ваших серверов».
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Servers {
    pub status: Status,
    /// Сервер в вопросе «Забыть» (5.6).
    pub forget: Option<RememberedServer>,
}

/// Тексты экрана (спека интерфейса 5.1, 5.6).
const HEADING: &str = "Ваши серверы";
const EMPTY_LIST: &str = "Здесь появятся серверы, на которые вы входили.";
const ADD_SERVER: &str = "Добавить сервер";
const ENCRYPTION: &str = "Разговоры и экран шифруются на устройствах участников. Сервер их не видит.";
const CHECKING: &str = "Проверяем ссылку…";
const FORGET: &str = "Забыть";
const FORGET_EXPLANATION: &str = "Сервис не вернёт ссылку на него — её придётся попросить у участников сервера.";
const CANCEL: &str = "Отмена";
const RETRY: &str = "Повторить";

/// Поля экранов входа по прототипу: 40 сверху, 72 по бокам.
const SIDE: i8 = 72;
const TOP: i8 = 40;
/// Видимых строк списка — пять, дальше прокрутка (5.1); строка — 40 px.
const ROW_HEIGHT: f32 = 40.0;
const VISIBLE_ROWS: f32 = 5.0;
/// Заглушка пустого списка: рамка высотой 132 px по прототипу.
const EMPTY_HEIGHT: f32 = 132.0;

/// Рисует экран и возвращает действия пользователя за этот кадр.
pub fn show(ui: &mut egui::Ui, state: &mut Servers, settings: &Settings) -> Vec<ServersAction> {
    let mut actions = Vec::new();

    // Внизу окна — строка о шифровании (5.1); над ней — весь экран.
    egui::Panel::bottom("servers-encryption")
        .frame(egui::Frame::new().inner_margin(egui::Margin {
            left: SIDE,
            right: SIDE,
            top: 12,
            bottom: 20,
        }))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(ENCRYPTION).small().color(theme::TEXT_TERTIARY));
        });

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
            ui.heading(HEADING);
            ui.add_space(14.0); // список на 22 ниже заголовка
            if settings.servers.is_empty() {
                empty_list(ui);
            } else {
                server_list(ui, settings, state, &mut actions);
            }
            status_line(ui, state, &mut actions);
            ui.add_space(8.0); // «Добавить сервер» на 16 ниже строки состояния
            if primary_button(ui, ADD_SERVER).clicked() {
                actions.push(ServersAction::OpenConnect);
            }
        });

    // Вопрос о забывании поверх экрана (5.6); вопрос снимает машина состояний,
    // получив `Forget` или `CancelForget` — экран держит его, пока `forget` не пуст.
    if let Some(server) = state.forget.clone() {
        ask_forget(ui, &server, &mut actions);
    }

    actions
}

/// Заглушка пустого списка: рамка, подпись по центру (5.1; в прототипе — `place-items:center`).
fn empty_list(ui: &mut egui::Ui) -> egui::Rect {
    egui::Frame::new()
        .stroke(egui::Stroke::new(1.0, theme::LINE))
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

/// Список серверов: видно пять строк, дальше прокрутка (5.1).
fn server_list(ui: &mut egui::Ui, settings: &Settings, state: &mut Servers, actions: &mut Vec<ServersAction>) {
    egui::ScrollArea::vertical()
        .max_height(ROW_HEIGHT * VISIBLE_ROWS)
        .id_salt("servers-list")
        .show(ui, |ui| {
            for remembered in &settings.servers {
                let (row, forget_clicked) = server_row(ui, remembered);
                if forget_clicked {
                    // «Забыть» ставит вопрос о забывании (5.6).
                    state.forget = Some(remembered.clone());
                } else if row.clicked() {
                    actions.push(ServersAction::Enter(remembered.clone()));
                }
            }
        });
}

/// Строка сервера: знак, имя и «Забыть» (5.1). Клик по строке мимо кнопки — войти.
fn server_row(ui: &mut egui::Ui, server: &RememberedServer) -> (egui::Response, bool) {
    // Строка регистрируется до содержимого: хит-тест egui отдаёт клик нарисованному позже,
    // и клик по «Забыть» ушёл бы строке, а не кнопке.
    let row_id = egui::Id::unique(("servers-row", server.id.as_str()));
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_HEIGHT), egui::Sense::hover());
    let row = ui.interact(rect, row_id, egui::Sense::click());
    // Подсветка наведения текущего кадра: рисуется до содержимого, чтобы не закрыть текст.
    if row.hovered() {
        ui.painter().rect_filled(rect, 8.0, theme::SURFACE);
    }
    let mut forget_clicked = false;
    let mut row_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(crate::ui::widgets::ROW_INSET, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    server_badge(&mut row_ui, &server.name, 26.0);
    row_ui.label(&server.name);
    row_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if link_button(ui, FORGET).clicked() {
            forget_clicked = true;
        }
    });
    (row, forget_clicked)
}

/// Строка состояния под списком (5.1, решение 7): спиннер и текст, «Повторить» —
/// только когда сервер не ответил.
fn status_line(ui: &mut egui::Ui, state: &Servers, actions: &mut Vec<ServersAction>) {
    match &state.status {
        Status::None => {}
        Status::Checking => status_row(ui, true, CHECKING),
        Status::Failed { error, .. } => {
            status_row(ui, false, &error.text());
            if error.retryable() && link_button(ui, RETRY).clicked() {
                actions.push(ServersAction::Retry);
            }
        }
    }
}

/// Вопрос о забывании (5.6): фон, Esc или «Отмена» — `CancelForget`, «Забыть» — `Forget`.
fn ask_forget(ui: &mut egui::Ui, server: &RememberedServer, actions: &mut Vec<ServersAction>) {
    let response = egui::Modal::new(egui::Id::unique("servers-forget-question")).show(ui.ctx(), |ui| {
        // «Узкий» диалог прототипа: 460 px с полями.
        ui.set_min_width(460.0);
        ui.label(
            egui::RichText::new(format!("Забыть сервер «{}»?", server.name))
                .font(egui::FontId::new(18.0, theme::heavy_family())),
        );
        ui.label(
            egui::RichText::new(FORGET_EXPLANATION)
                .size(15.0)
                .color(theme::TEXT_SECONDARY),
        );
        ui.add_space(14.0);
        let mut forget_pressed = false;
        let mut cancel_pressed = false;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if button(ui, FORGET).clicked() {
                forget_pressed = true;
            }
            if button(ui, CANCEL).clicked() {
                cancel_pressed = true;
            }
        });
        (forget_pressed, cancel_pressed)
    });
    let (forget_pressed, cancel_pressed) = response.inner;
    if forget_pressed {
        actions.push(ServersAction::Forget(server.id.clone()));
    }
    if cancel_pressed || response.should_close() {
        actions.push(ServersAction::CancelForget);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq";
    const SECRET: &str = "Ab3xYzQwEr12Cd5LmNo9Pq";

    /// Нарисованные тексты кадра с их положением.
    type Texts = Vec<(String, egui::Pos2)>;

    /// Рисует окно 760×600 без экрана и возвращает действия пользователя и тексты кадра.
    fn show_offscreen(ctx: &egui::Context, state: &mut Servers, settings: &Settings) -> (Vec<ServersAction>, Texts) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(760.0, 600.0))),
            ..Default::default()
        };
        ctx.run_ui(input.clone(), |ui| {
            let _ = show(ui, state, settings);
        })
        .drop_without_applying_deltas();
        let mut actions = Vec::new();
        let mut output = ctx.run_ui(input, |ui| actions = show(ui, state, settings));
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

    /// Настройки с серверами из пар (идентификатор, имя).
    fn settings_with(servers: &[(&str, &str)]) -> Settings {
        Settings {
            servers: servers
                .iter()
                .map(|(id, name)| RememberedServer {
                    id: id.to_string(),
                    name: name.to_string(),
                    url: format!("https://<service-domain>/j#s={SECRET}"),
                })
                .collect(),
            ..Settings::default()
        }
    }

    #[test]
    fn empty_list_shows_the_placeholder_and_the_heading() {
        let ctx = egui::Context::default();
        let mut state = Servers::default();
        let (_, texts) = show_offscreen(&ctx, &mut state, &Settings::default());
        let text = |s: &str| texts.iter().any(|(t, _)| t == s);
        assert!(text("Ваши серверы"));
        assert!(text("Здесь появятся серверы, на которые вы входили."));
        assert!(text("Добавить сервер"));
        assert!(text(
            "Разговоры и экран шифруются на устройствах участников. Сервер их не видит."
        ));
    }

    /// Клик по точке над последним кадром: кадр нажатия и кадр отпускания.
    fn click_at(ctx: &egui::Context, state: &mut Servers, settings: &Settings, pos: egui::Pos2) -> Vec<ServersAction> {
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
            let output = ctx.run_ui(input, |ui| actions = show(ui, state, settings));
            output.drop_without_applying_deltas();
        }
        actions
    }

    #[test]
    fn rows_offer_to_enter_and_to_forget() {
        let ctx = egui::Context::default();
        let settings = settings_with(&[("id-штаб", "Штаб"), ("id-кладовка", "Кладовка")]);
        let mut state = Servers::default();
        let (actions, texts) = show_offscreen(&ctx, &mut state, &settings);
        for name in ["Штаб", "Кладовка"] {
            assert!(texts.iter().any(|(t, _)| t == name), "{name} не нарисован");
            assert!(texts.iter().any(|(t, _)| t == "Забыть"));
        }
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
        let settings = settings_with(&[("id-штаб", "Штаб")]);
        let mut state = Servers::default();
        let (_, texts) = show_offscreen(&ctx, &mut state, &settings);
        let target = texts.iter().find(|(t, _)| t == "Штаб").map_or_else(
            || panic!("«Штаб» не нарисован"),
            |(_, pos)| *pos + egui::vec2(12.0, 8.0),
        );
        let actions = click_at(&ctx, &mut state, &settings, target);
        assert!(
            actions.iter().any(|a| matches!(a, ServersAction::Enter(_))),
            "клик по тексту строки входит на сервер"
        );
    }

    #[test]
    fn status_rows_name_their_cases() {
        let ctx = egui::Context::default();
        let settings = Settings::default();
        let link = Link::parse(URL).unwrap();
        for (status, expected) in [
            (Status::Checking, "Проверяем ссылку…"),
            (
                Status::Failed {
                    link: link.clone(),
                    error: ApiError::InvalidLink,
                },
                "Ссылка неверна. Попросите её у участников сервера.",
            ),
            (
                Status::Failed {
                    link: link.clone(),
                    error: ApiError::ServerUnavailable,
                },
                "Сервер недоступен",
            ),
        ] {
            let mut state = Servers { status, forget: None };
            let (_, texts) = show_offscreen(&ctx, &mut state, &settings);
            assert!(texts.iter().any(|(t, _)| t == expected), "{expected:?} не показан");
        }
    }

    #[test]
    fn forgetting_asks_and_then_reports_the_id() {
        let ctx = egui::Context::default();
        let settings = settings_with(&[("id-штаб", "Штаб")]);
        let mut state = Servers {
            forget: Some(settings.servers[0].clone()),
            ..Servers::default()
        };
        let (_, texts) = show_offscreen(&ctx, &mut state, &settings);
        assert!(texts.iter().any(|(t, _)| t == "Забыть сервер «Штаб»?"));
        assert!(
            texts
                .iter()
                .any(|(t, _)| t == "Сервис не вернёт ссылку на него — её придётся попросить у участников сервера.")
        );
        assert!(texts.iter().any(|(t, _)| t == "Отмена") && texts.iter().any(|(t, _)| t == "Забыть"));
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
