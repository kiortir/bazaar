//! Проверка ссылки по мере ввода на экране «Добавить сервер» (спека сервера 8.2).
//!
//! Экран владеет `LinkCheck`: правки и вставки уходят в `on_edit`/`on_paste`, по `due` экран
//! запускает `api::fetch_server`, ответ возвращается через `set_result`. Сетью модуль не
//! занимается: только состояние и тайминги.

use std::time::{Duration, Instant};

use kiotalk_core::link::Link;

use crate::api::{ApiError, ServerInfo};

/// Пауза после последней правки: не долбим сервис запросом на каждый символ.
const PAUSE: Duration = Duration::from_millis(400);

/// Что видно на экране по мере ввода ссылки.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkState {
    /// Поле пусто или идёт пауза перед проверкой (сам текст поля хранится на экране).
    Empty,
    /// Текст в поле — не ссылка на сервер.
    Unreadable,
    /// Ссылка ушла в сервис, ждём ответ.
    Checking,
    /// Сервис признал ссылку: имя сервера и его комнаты.
    Valid { name: String, info: ServerInfo },
    /// Сервис ответил 403: секрета нет в его базе.
    InvalidLink,
    /// Сервис не ответил или ответил непонятно.
    Unavailable,
}

/// Чистая логика проверки ссылки по мере ввода.
#[derive(Debug)]
pub struct LinkCheck {
    /// Ссылка из поля: разобрана и ждёт своей паузы или результата проверки.
    link: Option<Link>,
    /// Срок истечения паузы; `None` — проверять нечего (поле пусто или нечитаемо).
    deadline: Option<Instant>,
    /// Ссылка уже выдана `due` на этой паузе — повторного запроса не будет.
    issued: bool,
    /// Состояние, которое видит экран.
    state: LinkState,
}

impl Default for LinkCheck {
    fn default() -> Self {
        Self {
            link: None,
            deadline: None,
            issued: false,
            state: LinkState::Empty,
        }
    }
}

impl LinkCheck {
    /// Правка поля: нечитаемый текст — отказ сразу, читаемый — новая пауза.
    pub fn on_edit(&mut self, text: &str, now: Instant) {
        self.enter(text, now, PAUSE);
    }

    /// Вставка из буфера: то же, но пауза нулевая — вставку проверяют сразу.
    pub fn on_paste(&mut self, text: &str, now: Instant) {
        self.enter(text, now, Duration::ZERO);
    }

    /// Любая правка сбрасывает прошлый результат: старой ссылке больше не верим, пауза начинается
    /// заново. Пауза снаружи читается как `Empty` — сам текст поля хранится на экране.
    fn enter(&mut self, text: &str, now: Instant, pause: Duration) {
        self.issued = false;
        match Link::parse(text) {
            Ok(link) => {
                self.link = Some(link);
                self.deadline = Some(now + pause);
                self.state = LinkState::Empty;
            }
            Err(_) => {
                // Пробелы, как и пустое поле, — не ошибка: читать нечего и проверять нечего.
                self.link = None;
                self.deadline = None;
                self.state = if text.trim().is_empty() {
                    LinkState::Empty
                } else {
                    LinkState::Unreadable
                };
            }
        }
    }

    /// Ссылка, которую пора проверить: пауза истекла, а запроса на неё ещё не было.
    pub fn due(&mut self, now: Instant) -> Option<Link> {
        let link = self.link.clone()?;
        let deadline = self.deadline?;
        if self.issued || now < deadline {
            return None;
        }
        self.issued = true;
        self.state = LinkState::Checking;
        Some(link)
    }

    /// Ответ сервиса на ссылку, выданную `due`; ответ на другую ссылку устарел и теряется:
    /// пока он шёл, поле могло поменяться.
    pub fn set_result(&mut self, link: &Link, result: &Result<ServerInfo, ApiError>) {
        if !self.issued || self.link.as_ref() != Some(link) {
            return;
        }
        self.state = match result {
            Ok(info) => LinkState::Valid {
                name: info.server.name.clone(),
                info: info.clone(),
            },
            // 403 — единственный отказ по ссылке; сеть, 5xx и нечитаемый ответ снаружи
            // неотличимы: сервер недоступен.
            Err(ApiError::InvalidLink) => LinkState::InvalidLink,
            Err(_) => LinkState::Unavailable,
        };
    }

    /// Состояние для экрана.
    pub fn state(&self) -> LinkState {
        self.state.clone()
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    const URL: &str = "https://<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq";

    fn server(name: &str) -> ServerInfo {
        ServerInfo {
            server: crate::api::ServerBrief {
                id: "Ab3xYzQwEr12".into(),
                name: name.into(),
            },
            rooms: vec![crate::api::RoomInfo {
                id: "default".into(),
                name: "Default".into(),
            }],
        }
    }

    fn t(sec: u64) -> Instant {
        Instant::now() + Duration::from_secs(sec)
    }

    #[test]
    fn unreadable_text_is_rejected_without_a_request() {
        let mut check = LinkCheck::default();
        check.on_edit("не ссылка", t(0));
        assert_eq!(check.state(), LinkState::Unreadable);
        assert_eq!(check.due(t(1)), None, "нечитаемая не уходит в запрос");
        check.on_edit(URL, t(1));
        assert_eq!(
            check.state(),
            LinkState::Empty,
            "правка после отказа — поле снова чистое"
        );
    }

    #[test]
    fn check_is_due_after_the_pause_and_once_per_pause() {
        let mut check = LinkCheck::default();
        let start = Instant::now();
        check.on_edit(URL, start);
        assert_eq!(
            check.due(start + Duration::from_millis(399)),
            None,
            "пауза 400 мс не истекла"
        );
        let link = check.due(start + Duration::from_millis(400)).expect("пауза истекла");
        assert_eq!(link.url(), URL);
        assert_eq!(
            check.due(start + Duration::from_millis(500)),
            None,
            "второй запрос не нужен"
        );
        assert!(matches!(check.state(), LinkState::Checking));
    }

    #[test]
    fn paste_is_checked_immediately() {
        let mut check = LinkCheck::default();
        let start = Instant::now();
        check.on_paste(URL, start);
        assert!(check.due(start).is_some(), "вставка проверяется сразу");
    }

    #[test]
    fn editing_resets_the_previous_result() {
        let mut check = LinkCheck::default();
        let start = Instant::now();
        check.on_edit(URL, start);
        let link = check.due(start + Duration::from_secs(1)).unwrap();
        check.set_result(&link, &Ok(server("Штаб")));
        assert_eq!(
            check.state(),
            LinkState::Valid {
                name: "Штаб".into(),
                info: server("Штаб")
            }
        );
        check.on_edit(URL, start + Duration::from_secs(2));
        assert!(
            !matches!(check.state(), LinkState::Valid { .. }),
            "правка сбросила прошлый результат"
        );
    }

    #[test]
    fn results_map_to_their_states() {
        let mut check = LinkCheck::default();
        let start = Instant::now();
        check.on_edit(URL, start);
        let link = check.due(start + Duration::from_secs(1)).unwrap();
        check.set_result(&link, &Err(ApiError::InvalidLink));
        assert_eq!(check.state(), LinkState::InvalidLink);
        check.on_edit(URL, start + Duration::from_secs(2));
        let link = check.due(start + Duration::from_secs(3)).unwrap();
        check.set_result(&link, &Err(ApiError::ServerUnavailable));
        assert_eq!(check.state(), LinkState::Unavailable);
        check.on_edit(URL, start + Duration::from_secs(4));
        let link = check.due(start + Duration::from_secs(5)).unwrap();
        check.set_result(&link, &Ok(server("Кладовка")));
        assert!(matches!(check.state(), LinkState::Valid { .. }));
    }

    #[test]
    fn old_format_link_is_unreadable() {
        let mut check = LinkCheck::default();
        check.on_edit("http://x.example/j#r=room1&e=2000&s=sig&k=key", t(0));
        assert_eq!(check.state(), LinkState::Unreadable);
    }
}
