//! Экран «Добавить сервер» (5.1): проверка ссылки по мере ввода, имя и вход, а также
//! модальный диалог «Создать сервер» (5.6, спека сервера 8.3).
//!
//! Сети экран не касается: созревшую ссылку он отдаёт наружу — `ConnectAction::Check`
//! (добавление к контрактам шага 2), запросы `fetch_server` и создание сервера запускает
//! машина состояний (задача 10); ответы возвращаются в `LinkCheck::set_result` и в поля
//! диалога `busy`/`failed`.

pub mod check;

use std::time::Instant;

use egui::RichText;
use kiotalk_core::link::{Link, service_base};
use kiotalk_core::settings::Settings;

use crate::api::{ApiError, ServerInfo};
use crate::ui::screens::connect::check::{LinkCheck, LinkState};
use crate::ui::theme;
use crate::ui::widgets::{button, field, link_button, server_badge, status_row};

/// Действие пользователя на экране «Добавить сервер».
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectAction {
    /// «Назад»: вернуться к списку серверов.
    Back,
    /// «Войти»: имя и ссылка, а также сведения о сервере, полученные при проверке
    /// (спека сервера 8.4) — отдельного запроса при «Войти» нет.
    Join { name: String, link: Link, info: ServerInfo },
    /// «Создать сервер»: кнопку обработал сам экран (`open_create`, значения из настроек).
    OpenCreate,
    /// «Создать» в диалоге: имя и секрет организатора, адрес сервиса без хвостового «/».
    Create { name: String, base: String, secret: String },
    /// «Отмена», фон или Esc в диалоге: закрыть без действия.
    CancelCreate,
    /// ДОБАВЛЕНИЕ к контрактам шага 2 (раздел «kiotalk-client, модули экранов и app»):
    /// ссылка созрела для проверки после паузы или вставки (`LinkCheck::due`). Запрос
    /// `fetch_server` запускает машина состояний (задача 10), ответ возвращается экрану
    /// через `LinkCheck::set_result`.
    Check(Link),
}

/// Состояние экрана «Добавить сервер».
#[derive(Debug, Default)]
pub struct Connect {
    pub link_text: String,
    pub check: LinkCheck,
    pub name: String,
    pub name_error: Option<&'static str>,
    /// Диалог «Создать сервер», пока открыт.
    pub create: Option<CreateServer>,
}

/// Состояние диалога «Создать сервер» (5.6).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CreateServer {
    pub name: String,
    pub secret: String,
    pub url: String,
    pub errors: CreateErrors,
    pub busy: bool,
    /// Неудача, которая не про поля: недоступен или неожиданный код.
    pub failed: Option<ApiError>,
}

/// Ошибки под полями диалога: заполняет `validate`, снимает правка своего поля.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CreateErrors {
    pub name: Option<&'static str>,
    pub secret: Option<&'static str>,
    pub url: Option<&'static str>,
}

impl Connect {
    /// Имя для «Войти»: после trim от 1 до 64 символов; отказ — под полем имени.
    #[must_use]
    pub fn validate_name(&self) -> Option<&'static str> {
        let name = self.name.trim();
        if name.is_empty() {
            Some("Введите имя")
        } else if name.chars().count() > 64 {
            Some("Имя длиннее 64 символов")
        } else {
            None
        }
    }

    /// Открывает диалог «Создать сервер» с предзаполнением из настроек (5.6): секрет —
    /// из настроек; адрес — из `server_url`, пуст — из ссылки в поле экрана, пуст — пустой.
    /// Повторное открытие начинает диалог заново.
    pub fn open_create(&mut self, settings: &Settings) {
        let url = if settings.server_url.is_empty() {
            service_base(&self.link_text).unwrap_or_default()
        } else {
            settings.server_url.clone()
        };
        self.create = Some(CreateServer {
            name: String::new(),
            secret: settings.organizer_secret.clone(),
            url,
            errors: CreateErrors::default(),
            busy: false,
            failed: None,
        });
    }
}

impl CreateServer {
    /// Проверки перед отправкой (решение 13): имя после trim 1…64, адрес — начинается
    /// с `http://` или `https://`, после схемы — непустой адрес без пробелов
    /// (голый `https://` раньше проходил и давал `base() == "https:"`). Секрет не
    /// проверяется.
    pub fn validate(&mut self) {
        let name = self.name.trim();
        self.errors.name = if name.is_empty() {
            Some("Введите имя сервера")
        } else if name.chars().count() > 64 {
            Some("Имя сервера длиннее 64 символов")
        } else {
            None
        };
        let url = self.url.trim();
        self.errors.url = match url.strip_prefix("http://").or_else(|| url.strip_prefix("https://")) {
            None => Some("Адрес сервера должен начинаться с http:// или https://"),
            Some(rest) if rest.trim().is_empty() || rest.contains(char::is_whitespace) => {
                Some("После http:// или https:// нужен адрес сервера")
            }
            Some(_) => None,
        };
    }

    /// Форма готова к отправке: поля без ошибок и запрос ещё не идёт.
    #[must_use]
    pub fn ready(&self) -> bool {
        self.errors.name.is_none() && self.errors.secret.is_none() && self.errors.url.is_none() && !self.busy
    }

    /// Адрес сервиса из поля: без пробелов по краям и без завершающих слэшей.
    #[must_use]
    pub fn base(&self) -> String {
        self.url.trim().trim_end_matches('/').to_string()
    }
}

/// Тексты экрана и диалога (таблица «Тексты» зонтика, 5.1, 5.6, 8, решения 8, 13, P6).
const HEADING: &str = "Добавить сервер";
const LEAD: &str = "Вставьте ссылку на сервер. Её присылает любой участник.";
const LINK_LABEL: &str = "Ссылка на сервер";
const CHECKING: &str = "Проверяем ссылку…";
const UNREADABLE: &str = "Не получилось прочитать ссылку. Вставьте ссылку, которую вам прислали.";
const INVALID_LINK: &str = "Ссылка неверна. Попросите её у участников сервера.";
const UNAVAILABLE: &str = "Сервер недоступен";
const RETRY: &str = "Повторить";
const NAME_LABEL: &str = "Ваше имя";
const NAME_HINT: &str = "Так вас видят остальные";
const ENTER: &str = "Войти";
const CREATE_SERVER: &str = "Создать сервер";
const BACK: &str = "Назад";
const ENCRYPTION: &str = "Разговоры и экран шифруются на устройствах участников. Сервер их не видит.";
const CREATE_TITLE: &str = "Создать сервер";
const CREATE_LEAD: &str = "Ссылку на новый сервер вы возьмёте в меню сервера — «Пригласить по ссылке».";
const SERVER_NAME_LABEL: &str = "Имя сервера";
const SERVER_NAME_HINT: &str = "Например, Штаб";
const SECRET_LABEL: &str = "Секрет организатора";
const URL_LABEL: &str = "Адрес сервера";
const CANCEL: &str = "Отмена";
const CREATE: &str = "Создать";

/// Поля экранов входа по прототипу: 40 сверху, 72 по бокам.
const SIDE: i8 = 72;
const TOP: i8 = 40;

/// Рисует экран и возвращает действия пользователя за этот кадр.
pub fn show(ui: &mut egui::Ui, ctx: &egui::Context, state: &mut Connect, settings: &Settings) -> Vec<ConnectAction> {
    let mut actions = Vec::new();
    // Ссылка созрела для проверки: запрос запустит машина состояний (задача 10), ответ
    // вернётся в `set_result`, поэтому экрану достаточно отдать ссылку наружу.
    if let Some(link) = state.check.due(Instant::now()) {
        actions.push(ConnectAction::Check(link));
    }

    // Внизу окна — строка о шифровании (5.1); над ней — весь экран.
    egui::Panel::bottom("connect-encryption")
        .frame(egui::Frame::new().inner_margin(egui::Margin {
            left: SIDE,
            right: SIDE,
            top: 12,
            bottom: 20,
        }))
        .show(ui, |ui| {
            ui.label(RichText::new(ENCRYPTION).small().color(theme::TEXT_TERTIARY));
        });

    egui::CentralPanel::default()
        .frame(egui::Frame::new().inner_margin(egui::Margin {
            left: SIDE,
            right: SIDE,
            top: TOP,
            bottom: 0,
        }))
        .show(ui, |ui| {
            // Знак приложения, заголовок и подсказка (5.1).
            server_badge(ui, kiotalk_core::APP_NAME, 44.0);
            ui.add_space(20.0); // знак отстоит от заголовка на 28 с межвиджетным интервалом
            ui.heading(HEADING);
            ui.add_space(14.0);
            ui.label(RichText::new(LEAD).small().color(theme::TEXT_TERTIARY));
            ui.add_space(14.0);

            // Ссылка на сервер и строка состояния под ней; правка и вставка уходят в check.
            let link_response = field(ui, LINK_LABEL, None, "connect-link", &mut state.link_text);
            if link_response.changed() {
                state.check.on_edit(&state.link_text, Instant::now());
            }
            // Вставка в поле ссылки: проверяем текущий текст сразу, без паузы (спека 8.2).
            if link_response.has_focus() && ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Paste(_)))) {
                state.check.on_paste(&state.link_text, Instant::now());
            }
            status_line(ui, state);
            ui.add_space(8.0);

            // Имя участника; правка снимает прошлый отказ.
            let name_response = field(ui, NAME_LABEL, Some(NAME_HINT), "connect-name", &mut state.name);
            if name_response.changed() {
                state.name_error = None;
            }
            if let Some(error) = state.name_error {
                ui.label(RichText::new(error).small().color(theme::RED));
            }
            ui.add_space(8.0);

            ui.horizontal(|ui| {
                // «Войти»: кнопка или Enter в любом из полей; Enter при неопределённой
                // проверке ничего не делает — результат проверки дожидается.
                let enter = (link_response.has_focus() || name_response.has_focus())
                    && ctx.input(|i| i.key_pressed(egui::Key::Enter));
                // Кнопка доступна, когда ссылка признана и имя проходит проверку.
                if crate::ui::widgets::primary_button_on(ui, ENTER, join_available(state)).clicked() || enter {
                    try_join(state, &mut actions);
                }
                if button(ui, CREATE_SERVER).clicked() {
                    // Диалог предзаполняет сам экран — значениями из настроек.
                    state.open_create(settings);
                    actions.push(ConnectAction::OpenCreate);
                }
                if link_button(ui, BACK).clicked() {
                    actions.push(ConnectAction::Back);
                }
            });
        });

    // Диалог «Создать сервер» поверх экрана (5.6): экран сам его закрывает («Отмена», фон,
    // Esc) и отдаёт машине `CancelCreate`, чтобы она знала о закрытии.
    if state.create.is_some() {
        show_create(ui, state, &mut actions);
    }

    actions
}

/// Строка под полем ссылки по `check.state()` (5.1, спека сервера 8.2). Пауза перед
/// запросом (`Empty` при непустом поле) видна как проверка: бриф ждёт «Проверяем
/// ссылку…» уже в кадре правки, а запрос уходит сразу после паузы. «Повторить» действия
/// не порождает: `check` сам вернёт ссылку в `due`, и она уйдёт наружу с `Check`.
fn status_line(ui: &mut egui::Ui, state: &mut Connect) {
    match state.check.state() {
        LinkState::Empty => {
            if !state.link_text.trim().is_empty() {
                status_row(ui, true, CHECKING);
            }
        }
        LinkState::Checking => status_row(ui, true, CHECKING),
        LinkState::Unreadable => status_row(ui, false, UNREADABLE),
        // Решение 8 (T1): имя сервера без обрамления, вторым цветом.
        LinkState::Valid { name, .. } => {
            ui.label(RichText::new(name).small().color(theme::TEXT_SECONDARY));
        }
        LinkState::InvalidLink => status_row(ui, false, INVALID_LINK),
        LinkState::Unavailable => {
            status_row(ui, false, UNAVAILABLE);
            if link_button(ui, RETRY).clicked() {
                // Повтор — та же ссылка без паузы: `check` сам вернёт её в `due`.
                state.check.on_paste(&state.link_text, Instant::now());
            }
        }
    }
}

/// «Войти» доступна, когда ссылка признана и имя проходит проверку (5.1).
fn join_available(state: &Connect) -> bool {
    matches!(state.check.state(), LinkState::Valid { .. }) && state.validate_name().is_none()
}

/// Нажатие «Войти» или Enter: плохое имя — отказ под полем, хорошее — `Join` с обрезанным
/// именем и сведениями из последней успешной проверки. Во время проверки состояние не
/// `Valid`, поэтому действие не возникает — Enter дожидается результата.
fn try_join(state: &mut Connect, actions: &mut Vec<ConnectAction>) {
    if let Some(error) = state.validate_name() {
        state.name_error = Some(error);
        return;
    }
    let Ok(link) = Link::parse(&state.link_text) else {
        return;
    };
    if let LinkState::Valid { info, .. } = state.check.state() {
        actions.push(ConnectAction::Join {
            name: state.name.trim().to_string(),
            link,
            info,
        });
    }
}

/// Диалог «Создать сервер» (5.6, спека сервера 8.3). «Создать» при готовой форме —
/// `Create` (запрос и его исход — у машины состояний, как и `busy`/`failed`); «Отмена»,
/// фон или Esc — диалог закрыт и `CancelCreate`.
fn show_create(ui: &mut egui::Ui, state: &mut Connect, actions: &mut Vec<ConnectAction>) {
    let Some(create) = state.create.as_mut() else { return };
    let mut submit_pressed = false;
    let mut cancel_pressed = false;
    let response = egui::Modal::new(egui::Id::unique("connect-create-server")).show(ui.ctx(), |ui| {
        // «Узкий» диалог прототипа: 460 px с полями.
        ui.set_min_width(460.0);
        ui.label(RichText::new(CREATE_TITLE).font(egui::FontId::new(18.0, theme::heavy_family())));
        ui.label(RichText::new(CREATE_LEAD).size(15.0).color(theme::TEXT_SECONDARY));
        ui.add_space(6.0);

        // Имя сервера; правка снимает и отказ прошлого запроса — он был про старые значения.
        let name = field(
            ui,
            SERVER_NAME_LABEL,
            Some(SERVER_NAME_HINT),
            "create-name",
            &mut create.name,
        );
        if name.changed() {
            create.errors.name = None;
            create.failed = None;
        }
        if let Some(error) = create.errors.name {
            ui.label(RichText::new(error).small().color(theme::RED));
        }

        // Секрет организатора; проверок нет, отказ 401 приходит в `failed`.
        let secret = field(ui, SECRET_LABEL, None, "create-secret", &mut create.secret);
        if secret.changed() {
            create.failed = None;
        }
        let mut secret_error = create.errors.secret;
        if matches!(create.failed, Some(ApiError::BadOrganizerSecret)) {
            secret_error = Some("Неверный секрет организатора");
        }
        if let Some(error) = secret_error {
            ui.label(RichText::new(error).small().color(theme::RED));
        }

        // Адрес сервиса ссылок.
        let url = field(ui, URL_LABEL, None, "create-url", &mut create.url);
        if url.changed() {
            create.errors.url = None;
            create.failed = None;
        }
        if let Some(error) = create.errors.url {
            ui.label(RichText::new(error).small().color(theme::RED));
        }

        // Неудача не про поля — над кнопками; «Повторить» — только когда сервер не ответил.
        if let Some(failed) = &create.failed
            && !matches!(failed, ApiError::BadOrganizerSecret)
        {
            ui.label(RichText::new(failed.text()).small().color(theme::RED));
            if failed.retryable() && link_button(ui, RETRY).clicked() {
                submit_pressed = true;
            }
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // «Создать» недоступна, пока запрос идёт.
            if crate::ui::widgets::primary_button_on(ui, CREATE, !create.busy).clicked() {
                submit_pressed = true;
            }
            if button(ui, CANCEL).clicked() {
                cancel_pressed = true;
            }
        });
    });

    let submit = submit_pressed && !create.busy;
    let cancel = cancel_pressed || response.should_close();
    if submit {
        create.validate();
        if create.ready() {
            // Имя — как у «Войти» (решение 12); base — адрес без пробелов и слэшей.
            actions.push(ConnectAction::Create {
                name: create.name.trim().to_string(),
                base: create.base(),
                secret: create.secret.clone(),
            });
        }
    }
    if cancel {
        state.create = None;
        actions.push(ConnectAction::CancelCreate);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::api::{RoomInfo, ServerBrief};

    const URL: &str = "https://<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq";

    fn server(name: &str) -> ServerInfo {
        ServerInfo {
            server: ServerBrief {
                id: "Ab3xYzQwEr12".into(),
                name: name.into(),
            },
            rooms: vec![RoomInfo {
                id: "default".into(),
                name: "Default".into(),
            }],
        }
    }

    /// Нарисованные тексты кадра с их положением.
    type Texts = Vec<(String, egui::Pos2)>;

    /// Рисует окно 760×600 без окна (как в задаче 7) и возвращает действия и тексты кадра.
    ///
    /// Отличия от задачи 7. После прогревочного кадра помощник «нажимает» кнопки «Войти» и
    /// «Создать сервер» — нажатием и отпусканием мыши в их положении из предыдущего кадра —
    /// иначе экрану, все действия которого живут на кнопках, неоткуда взять `Join` и
    /// `OpenCreate`. Пока открыт диалог, кликов нет: фон модала поглотил бы их, а
    /// повторное «Создать сервер» затёрло бы отказы из теста. Последний кадр — всегда без
    /// событий: модал, открытый в этом же вызове, первым кадром делает sizing-pass (все
    /// его надписи — заглушки), и только следующий кадр рисует его по-настоящему.
    /// Диалог, открытый кликом помощника, закрывается за ним: тесты продолжают с чистым
    /// экраном.
    fn show_offscreen(ctx: &egui::Context, state: &mut Connect, settings: &Settings) -> (Vec<ConnectAction>, Texts) {
        let mut actions = Vec::new();
        // Прогревочный кадр: раскладывает виджеты, по нему находим, куда целиться мышью.
        let mut frame_texts = draw_frame(ctx, state, settings, vec![], &mut Vec::new());
        let dialog_was_open = state.create.is_some();
        if !dialog_was_open {
            for label in ["Войти", "Создать сервер"] {
                let Some((_, pos, size)) = frame_texts.iter().find(|(t, _, _)| t == label) else {
                    continue;
                };
                let pos = *pos + *size * 0.5;
                let press = egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::default(),
                };
                let release = egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::default(),
                };
                draw_frame(ctx, state, settings, vec![press], &mut Vec::new());
                frame_texts = draw_frame(ctx, state, settings, vec![release], &mut actions);
            }
        }
        // Тексты — из кадра после sizing-passа модала.
        frame_texts = draw_frame(ctx, state, settings, vec![], &mut actions);
        if !dialog_was_open {
            state.create = None;
        }
        let texts = frame_texts.into_iter().map(|(t, pos, _)| (t, pos)).collect();
        (actions, texts)
    }

    /// Один кадр окна 760×600: рисует экран, копит действия и возвращает тексты
    /// с положением и размером каждой надписи.
    fn draw_frame(
        ctx: &egui::Context,
        state: &mut Connect,
        settings: &Settings,
        events: Vec<egui::Event>,
        actions: &mut Vec<ConnectAction>,
    ) -> Vec<(String, egui::Pos2, egui::Vec2)> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(760.0, 600.0))),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| actions.extend(show(ui, ctx, state, settings)));
        let shapes = std::mem::take(&mut output.shapes);
        output.drop_without_applying_deltas();
        shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) => Some((text.galley.text().to_string(), text.pos, text.galley.size())),
                _ => None,
            })
            .collect()
    }

    fn connect() -> Connect {
        Connect {
            link_text: String::new(),
            check: LinkCheck::default(),
            name: "Анна".into(),
            name_error: None,
            create: None,
        }
    }

    /// Приводит проверку ссылки к заданному результату тем же путём, что и экран.
    fn checked(mut state: Connect, result: &Result<ServerInfo, ApiError>) -> Connect {
        state.link_text = URL.into();
        state.check.on_edit(URL, Instant::now());
        if state.check.state() == LinkState::Unreadable {
            return state; // нечитаемая ссылка без запроса
        }
        let link = state
            .check
            .due(Instant::now() + Duration::from_millis(400))
            .expect("ссылка должна уйти в проверку");
        state.check.set_result(&link, result);
        state
    }

    #[test]
    fn link_states_name_themselves_under_the_field() {
        let ctx = egui::Context::default();
        let settings = Settings::default();
        let mut state = connect();
        state.link_text = URL.into();
        state.check.on_edit(URL, Instant::now());
        let (_, texts) = show_offscreen(&ctx, &mut state, &settings);
        assert!(
            texts.iter().any(|(t, _)| t == "Проверяем ссылку…"),
            "Checking — «Проверяем ссылку…» не показан"
        );
        for (result, expected) in [
            (
                Err(ApiError::InvalidLink),
                "Ссылка неверна. Попросите её у участников сервера.",
            ),
            (Err(ApiError::ServerUnavailable), "Сервер недоступен"),
            (Err(ApiError::BadResponse), "Сервер недоступен"),
        ] {
            let mut state = checked(connect(), &result);
            let (_, texts) = show_offscreen(&ctx, &mut state, &settings);
            assert!(texts.iter().any(|(t, _)| t == expected), "{expected:?} не показан");
        }
        let mut state = checked(connect(), &Ok(server("Штаб")));
        let (_, texts) = show_offscreen(&ctx, &mut state, &settings);
        assert!(
            texts.iter().any(|(t, _)| t == "Штаб"),
            "Valid — имя сервера не показано"
        );
        let mut state = connect();
        state.link_text = "не ссылка".into();
        state.check.on_edit("не ссылка", Instant::now());
        let (_, texts) = show_offscreen(&ctx, &mut state, &settings);
        assert!(
            texts
                .iter()
                .any(|(t, _)| t == "Не получилось прочитать ссылку. Вставьте ссылку, которую вам прислали."),
            "Unreadable — отказ не показан"
        );
    }

    #[test]
    fn join_needs_a_valid_link_and_a_name() {
        let ctx = egui::Context::default();
        let settings = Settings::default();
        let mut state = connect();
        // Проверка не удалась: «Войти» не даёт действия.
        state.link_text = URL.into();
        state.check.on_edit(URL, Instant::now());
        let link = state.check.due(Instant::now() + Duration::from_millis(400)).unwrap();
        state.check.set_result(&link, &Err(ApiError::InvalidLink));
        let (actions, _) = show_offscreen(&ctx, &mut state, &settings);
        assert!(
            !actions.iter().any(|a| matches!(a, ConnectAction::Join { .. })),
            "после отказа «Войти» не срабатывает"
        );
        // Проверка удалась: «Войти» срабатывает и несёт имя, ссылку и сведения о сервере.
        state.name = "Дима".into();
        state.check.on_edit(URL, Instant::now());
        let link = state.check.due(Instant::now() + Duration::from_millis(400)).unwrap();
        state.check.set_result(&link, &Ok(server("Штаб")));
        let (actions, _) = show_offscreen(&ctx, &mut state, &settings);
        let Some(ConnectAction::Join { name, link, info }) =
            actions.iter().find(|a| matches!(a, ConnectAction::Join { .. }))
        else {
            panic!("после успеха «Войти» срабатывает");
        };
        assert_eq!(name, "Дима");
        assert_eq!(link.url(), URL);
        assert_eq!(info.server.name, "Штаб");
    }

    #[test]
    fn empty_name_is_reported_before_joining() {
        let mut state = connect();
        state.name = " ".into();
        let error = state.validate_name();
        assert_eq!(error, Some("Введите имя"));
        state.name = "я".repeat(65);
        assert_eq!(state.validate_name(), Some("Имя длиннее 64 символов"));
        state.name = "Анна".into();
        assert_eq!(state.validate_name(), None);
    }

    #[test]
    fn create_dialog_prefills_secret_and_address() {
        let ctx = egui::Context::default();
        let mut settings = Settings {
            organizer_secret: "organizer".into(),
            server_url: "https://<service-domain>".into(),
            ..Settings::default()
        };
        let mut state = connect();
        let (actions, _) = show_offscreen(&ctx, &mut state, &settings);
        assert!(
            actions.iter().any(|a| matches!(a, ConnectAction::OpenCreate)),
            "кнопка «Создать сервер» не нарисована"
        );
        state.open_create(&settings); // предзаполнение обрабатывает экран
        let create = state.create.as_ref().unwrap();
        assert_eq!(create.secret, "organizer");
        assert_eq!(create.url, "https://<service-domain>");
        // Нет server_url — адрес из ссылки в поле экрана.
        settings.server_url = String::new();
        state.link_text = URL.into();
        state.open_create(&settings);
        assert_eq!(state.create.as_ref().unwrap().url, "https://<service-domain>");
    }

    #[test]
    fn create_validates_name_and_address() {
        // Экран в проверках диалога не участвует — держим его рядом для контекста.
        let _state = connect();
        let mut create = CreateServer {
            name: "  ".into(),
            secret: "s".into(),
            url: "ftp://x".into(),
            ..Default::default()
        };
        create.validate();
        assert_eq!(create.errors.name, Some("Введите имя сервера"));
        assert_eq!(
            create.errors.url,
            Some("Адрес сервера должен начинаться с http:// или https://")
        );
        create.name = "я".repeat(65);
        create.url = "https://<service-domain>".into();
        create.validate();
        assert_eq!(create.errors.name, Some("Имя сервера длиннее 64 символов"));
        assert_eq!(create.errors.url, None);
        create.name = "Штаб".into();
        create.validate();
        assert!(create.ready(), "валидная форма даёт Create");
    }

    #[test]
    fn create_validate_rejects_bare_scheme_and_spaces() {
        let _state = connect();
        let mut create = CreateServer {
            name: "Штаб".into(),
            secret: "s".into(),
            url: "https://".into(),
            ..Default::default()
        };
        create.validate();
        assert_eq!(
            create.errors.url,
            Some("После http:// или https:// нужен адрес сервера"),
            "голая схема без адреса не проходит"
        );
        create.url = " https://<service-domain> ".into();
        create.validate();
        assert_eq!(create.errors.url, None, "пробелы по краям не мешают адресу");
        create.url = "https://talk .<service-domain>".into();
        create.validate();
        assert_eq!(
            create.errors.url,
            Some("После http:// или https:// нужен адрес сервера"),
            "пробел внутри адреса — опечатка"
        );
    }

    #[test]
    fn create_refusals_land_in_their_places() {
        let ctx = egui::Context::default();
        let settings = Settings::default();
        let mut state = connect();
        let mut create = CreateServer {
            name: "Штаб".into(),
            secret: "s".into(),
            url: "https://x".into(),
            ..Default::default()
        };
        create.failed = Some(ApiError::BadOrganizerSecret);
        state.create = Some(create);
        let (_, texts) = show_offscreen(&ctx, &mut state, &settings);
        assert!(
            texts.iter().any(|(t, _)| t == "Неверный секрет организатора"),
            "401 — под полем секрета"
        );
        assert!(texts.iter().any(|(t, _)| t == "Создать сервер"));
        let mut create = CreateServer {
            name: "Штаб".into(),
            secret: "s".into(),
            url: "https://x".into(),
            ..Default::default()
        };
        create.failed = Some(ApiError::ServerUnavailable);
        state.create = Some(create);
        let (_, texts) = show_offscreen(&ctx, &mut state, &settings);
        assert!(
            texts.iter().any(|(t, _)| t == "Сервер недоступен"),
            "недоступен — над кнопками"
        );
        assert!(texts.iter().any(|(t, _)| t == "Повторить"));
    }

    #[test]
    fn base_drops_edge_spaces_and_trailing_slashes() {
        let create = CreateServer {
            name: "Штаб".into(),
            secret: "s".into(),
            url: "  https://x.example/  ".into(),
            ..Default::default()
        };
        assert_eq!(
            create.base(),
            "https://x.example",
            "пробелы по краям и завершающий слэш не уходят в запрос"
        );
        let bare = CreateServer {
            url: "https://x.example".into(),
            ..create.clone()
        };
        assert_eq!(bare.base(), "https://x.example");
        let path = CreateServer {
            url: "https://x.example/sub/".into(),
            ..create.clone()
        };
        assert_eq!(path.base(), "https://x.example/sub", "путь адреса сохраняется");
    }
}
