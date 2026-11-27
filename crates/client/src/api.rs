use std::{fmt::Write as _, time::Duration};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use kiotalk_core::link::Link;
use serde::Deserialize;

/// Дольше этого запрос к сервису ссылок не ждём.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Комната сервера, как её отдаёт сервис.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RoomInfo {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ServerBrief {
    pub id: String,
    pub name: String,
}

/// Ответ `GET /api/server`: куда ведёт ссылка. Ни имени, ни комнат в самой ссылке нет —
/// их знает только сервис.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ServerInfo {
    pub server: ServerBrief,
    pub rooms: Vec<RoomInfo>,
}

/// Ответ `POST /api/servers`: новый сервер, его комнаты и ссылка-приглашение.
/// Ссылка показывается организатору один раз — в базе сервиса остаётся только её хеш.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Created {
    pub server: ServerBrief,
    pub rooms: Vec<RoomInfo>,
    pub url: String,
}

/// Ответ `POST /api/rooms/<комната>/token`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    pub url: String,
    pub token: String,
    /// Ключ шифрования: приходит только вместе с токеном и нигде не хранится.
    pub key: [u8; 32],
}

#[derive(Deserialize)]
struct TokenResponseDto {
    url: String,
    token: String,
    key: String,
}

/// Участник комнаты, как его отдаёт сервис: идентификатор `LiveKit`, имя и состояние треков.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ApiParticipant {
    pub identity: String,
    pub name: String,
    pub microphone_on: bool,
    pub screen_on: bool,
}

#[derive(Deserialize)]
struct ParticipantsResponseDto {
    participants: Vec<ApiParticipant>,
}

/// Сервис отвечает на создание плоским `{id, name, url, rooms}` — перекладываем в `Created`.
#[derive(Deserialize)]
struct CreatedResponseDto {
    id: String,
    name: String,
    url: String,
    rooms: Vec<RoomInfo>,
}

/// Ошибка сервиса ссылок. Тексты — из раздела 8 спецификации интерфейса.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiError {
    /// Сеть, таймаут или 5xx: сервер не ответил.
    ServerUnavailable,
    /// 403: секрета ссылки нет в базе — ссылка неверна. Других отказов по ссылке нет.
    InvalidLink,
    /// 401 при создании сервера: секрет организатора неверен.
    BadOrganizerSecret,
    /// Код, который клиент не разбирает.
    UnexpectedStatus(u16),
    /// Ответ не разбирается.
    BadResponse,
}

impl ApiError {
    #[must_use]
    pub fn text(self) -> String {
        match self {
            Self::ServerUnavailable => "Сервер недоступен".to_string(),
            Self::InvalidLink => "Ссылка неверна. Попросите её у участников сервера.".to_string(),
            Self::BadOrganizerSecret => "Неверный секрет организатора".to_string(),
            Self::UnexpectedStatus(code) => format!("Сервер вернул ошибку {code}"),
            Self::BadResponse => "Сервер вернул нечитаемый ответ".to_string(),
        }
    }

    /// «Повторить» показывается, только когда сервер не ответил.
    #[must_use]
    pub fn retryable(self) -> bool {
        matches!(self, Self::ServerUnavailable)
    }
}

/// Запрос к сервису с секретом ссылки в заголовке и общим таймаутом.
///
/// Значение заголовка обязано быть видимыми ASCII, иначе ureq отклоняет запрос ещё до отправки
/// (`BadHeader`). Настоящие секреты — base64url и уходят как есть; опечатки не-ASCII кодируем
/// процентами, чтобы отказ пришёл от сервиса (401), а не был догадкой клиента.
fn authorized(request: ureq::Request, secret: &str) -> ureq::Request {
    let mut on_the_wire = String::new();
    for byte in secret.bytes() {
        match byte {
            0x21..=0x7E => on_the_wire.push(byte as char),
            // Запись в String не отказывает.
            _ => {
                let _ = write!(on_the_wire, "%{byte:02X}");
            }
        }
    }
    request
        .timeout(TIMEOUT)
        .set("authorization", &format!("Bearer {on_the_wire}"))
}

/// Разбирает исход запроса: `denied_status` превращает в `denied`, 5xx и транспортную ошибку —
/// в «Сервер недоступен».
fn send(
    result: Result<ureq::Response, ureq::Error>,
    denied_status: u16,
    denied: ApiError,
) -> Result<ureq::Response, ApiError> {
    match result {
        Ok(response) => Ok(response),
        Err(ureq::Error::Status(code, _)) if code == denied_status => Err(denied),
        Err(ureq::Error::Status(code, _)) if code >= 500 => {
            log::warn!("сервис ссылок ответил с кодом {code}");
            Err(ApiError::ServerUnavailable)
        }
        Err(ureq::Error::Status(code, _)) => Err(ApiError::UnexpectedStatus(code)),
        Err(error) => {
            log::warn!("сервис ссылок недоступен: {error}");
            Err(ApiError::ServerUnavailable)
        }
    }
}

fn read_json<T: serde::de::DeserializeOwned>(response: ureq::Response) -> Result<T, ApiError> {
    response.into_json::<T>().map_err(|error| {
        log::warn!("сервис ссылок прислал нечитаемый ответ: {error}");
        ApiError::BadResponse
    })
}

/// Спрашивает сервис, куда ведёт ссылка: имя сервера и его комнаты. Секрет ссылки уходит
/// в заголовке; сервис читает только свою базу и ничего не создаёт.
///
/// # Errors
///
/// Возвращает `ApiError`: сеть или 5xx — `ServerUnavailable`, неизвестный ссылке секрет
/// (403) — `InvalidLink`, нечитаемый ответ — `BadResponse`.
pub fn fetch_server(link: &Link) -> Result<ServerInfo, ApiError> {
    let response = authorized(ureq::get(&format!("{}/api/server", link.base)), &link.secret).call();
    read_json(send(response, 403, ApiError::InvalidLink)?)
}

/// Меняет секрет ссылки на токен `LiveKit` и ключ шифрования. Ключ только приходит:
/// в запросах клиента его нет никогда.
///
/// # Errors
///
/// Возвращает `ApiError`: сеть или 5xx — `ServerUnavailable`, неизвестная ссылка или
/// комната (403) — `InvalidLink`, нечитаемый ответ или ключ не 32 байта — `BadResponse`.
pub fn fetch_token(link: &Link, room: &str, name: &str) -> Result<Fetched, ApiError> {
    let response = authorized(
        ureq::post(&format!("{}/api/rooms/{room}/token", link.base)),
        &link.secret,
    )
    .send_json(serde_json::json!({ "name": name }));
    let response: TokenResponseDto = read_json(send(response, 403, ApiError::InvalidLink)?)?;
    Ok(Fetched {
        url: response.url,
        token: response.token,
        key: decode_key(&response.key)?,
    })
}

/// Ключ шифрования из ответа: 32 байта в base64url без заполнения.
fn decode_key(text: &str) -> Result<[u8; 32], ApiError> {
    let mut key = [0u8; 32];
    let decoded = B64.decode(text).map_err(|error| unreadable_key(error.to_string()))?;
    if decoded.len() != key.len() {
        return Err(unreadable_key(format!("{} байтов", decoded.len())));
    }
    key.copy_from_slice(&decoded);
    Ok(key)
}

fn unreadable_key(cause: impl std::fmt::Display) -> ApiError {
    log::warn!("сервис ссылок прислал нечитаемый ключ шифрования: {cause}");
    ApiError::BadResponse
}

/// Создаёт сервер от имени организатора. В заголовке уходит секрет организатора, а не секрет
/// ссылки: по нему сервис создаёт новую запись и один раз отдаёт ссылку-приглашение. Неверный
/// секрет (401) — отдельная ошибка: организатору надо поправить поле, а не звать участников.
///
/// # Errors
///
/// Возвращает `ApiError`: сеть или 5xx — `ServerUnavailable`, неверный секрет организатора
/// (401) — `BadOrganizerSecret`, нечитаемый ответ — `BadResponse`.
pub fn create_server(base: &str, organizer_secret: &str, name: &str) -> Result<Created, ApiError> {
    let response = authorized(ureq::post(&format!("{base}/api/servers")), organizer_secret)
        .send_json(serde_json::json!({ "name": name }));
    let dto: CreatedResponseDto = read_json(send(response, 401, ApiError::BadOrganizerSecret)?)?;
    Ok(Created {
        server: ServerBrief {
            id: dto.id,
            name: dto.name,
        },
        rooms: dto.rooms,
        url: dto.url,
    })
}

/// Перечисляет участников комнаты. Сервис отдаёт их в произвольном порядке (спека сервера 7),
/// поэтому сортирует клиент: список в интерфейсе не должен прыгать от опроса к опросу.
///
/// # Errors
///
/// Возвращает `ApiError`: сеть или 5xx — `ServerUnavailable`, неизвестная ссылка или
/// комната (403) — `InvalidLink`, нечитаемый ответ — `BadResponse`.
pub fn fetch_participants(link: &Link, room: &str) -> Result<Vec<ApiParticipant>, ApiError> {
    let response = authorized(
        ureq::get(&format!("{}/api/rooms/{room}/participants", link.base)),
        &link.secret,
    )
    .call();
    let mut rows = read_json::<ParticipantsResponseDto>(send(response, 403, ApiError::InvalidLink)?)?.participants;
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::{TcpListener, TcpStream},
    };

    use serde_json::json;

    use super::*;

    const SECRET: &str = "Ab3xYzQwEr12Cd5LmNo9Pq";
    const SERVER: &str =
        r#"{"server":{"id":"Ab3xYzQwEr12","name":"Штаб"},"rooms":[{"id":"default","name":"Default"}]}"#;

    fn link(base: &str) -> Link {
        Link {
            base: base.to_string(),
            secret: SECRET.to_string(),
        }
    }

    /// Сервер на один запрос: возвращает свой адрес и канал с текстом запроса.
    fn serve_once(status: &str, body: &str) -> (String, std::sync::mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let (status, body) = (status.to_string(), body.to_string());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            let head = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body.as_bytes()).unwrap();
            tx.send(request).unwrap();
        });
        (base, rx)
    }

    /// Читает запрос до конца тела: заголовок и тело могут прийти разными пакетами.
    fn read_request(stream: &mut TcpStream) -> String {
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let read = stream.read(&mut chunk).unwrap();
            assert!(read > 0, "клиент закрыл соединение до конца запроса");
            bytes.extend_from_slice(&chunk[..read]);
            if let Some(head_end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&bytes[..head_end]).to_lowercase();
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .map_or(0, |value| value.trim().parse::<usize>().unwrap());
                if bytes.len() >= head_end + 4 + length {
                    return String::from_utf8_lossy(&bytes).into_owned();
                }
            }
        }
    }

    /// Заголовок и тело запроса; заголовок — строчными буквами.
    fn split(request: &str) -> (String, &str) {
        let (head, body) = request.split_once("\r\n\r\n").unwrap();
        (head.to_lowercase(), body)
    }

    #[test]
    fn server_request_carries_the_link_secret_and_nothing_else() {
        let (base, request) = serve_once("200 OK", SERVER);
        let server = fetch_server(&link(&base)).unwrap();
        assert_eq!(
            server.server,
            ServerBrief {
                id: "Ab3xYzQwEr12".into(),
                name: "Штаб".into()
            }
        );
        assert_eq!(
            server.rooms,
            [RoomInfo {
                id: "default".into(),
                name: "Default".into()
            }]
        );
        let request = request.recv().unwrap();
        // Заголовки сведены к строчным буквам — секрет сравнивается в том же регистре.
        let (head, body) = split(&request);
        assert!(head.starts_with("get /api/server http/1.1"), "{head}");
        assert!(
            head.contains(&format!("authorization: bearer {}", SECRET.to_lowercase())),
            "{head}"
        );
        assert!(body.is_empty(), "у запроса нет тела: ключу шифрования неоткуда утечь");
    }

    #[test]
    fn token_request_sends_the_name_and_brings_back_the_key() {
        let body = format!(
            r#"{{"url":"wss://lk.example.com","token":"a.b.c","key":"{}"}}"#,
            B64.encode([7u8; 32])
        );
        let (base, request) = serve_once("200 OK", &body);
        let fetched = fetch_token(&link(&base), "default", "Анна").unwrap();
        assert_eq!(
            fetched,
            Fetched {
                url: "wss://lk.example.com".into(),
                token: "a.b.c".into(),
                key: [7; 32]
            }
        );
        let request = request.recv().unwrap();
        let (head, body) = split(&request);
        assert!(head.starts_with("post /api/rooms/default/token http/1.1"), "{head}");
        assert!(
            head.contains(&format!("authorization: bearer {}", SECRET.to_lowercase())),
            "{head}"
        );
        // В теле только имя: ключ шифрования клиент никогда не отправляет.
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(body).unwrap(),
            json!({ "name": "Анна" })
        );
    }

    #[test]
    fn forbidden_link_is_invalid() {
        let (base, _) = serve_once("403 Forbidden", r#"{"error":"invalid_link"}"#);
        assert_eq!(fetch_server(&link(&base)), Err(ApiError::InvalidLink));
        let (base, _) = serve_once("403 Forbidden", r#"{"error":"invalid_link"}"#);
        assert_eq!(fetch_token(&link(&base), "default", "Анна"), Err(ApiError::InvalidLink));
    }

    #[test]
    fn server_errors_are_unavailable() {
        for status in ["500 Internal Server Error", "503 Service Unavailable"] {
            let (base, _) = serve_once(status, r#"{"error":"room_unavailable","detail":"…"}"#);
            assert_eq!(fetch_server(&link(&base)), Err(ApiError::ServerUnavailable), "{status}");
        }
        let (base, _) = serve_once("503 Service Unavailable", r#"{"error":"room_unavailable"}"#);
        assert_eq!(
            fetch_token(&link(&base), "default", "Анна"),
            Err(ApiError::ServerUnavailable)
        );
    }

    #[test]
    fn other_status_is_unexpected() {
        let (base, _) = serve_once("404 Not Found", r#"{"error":"unknown_room"}"#);
        assert_eq!(
            fetch_token(&link(&base), "other", "Анна"),
            Err(ApiError::UnexpectedStatus(404))
        );
        let (base, _) = serve_once("400 Bad Request", r#"{"error":"bad_request"}"#);
        assert_eq!(
            fetch_token(&link(&base), "default", "Анна"),
            Err(ApiError::UnexpectedStatus(400))
        );
    }

    #[test]
    fn unreadable_answer_is_bad_response() {
        let (base, _) = serve_once("200 OK", "not json");
        assert_eq!(fetch_server(&link(&base)), Err(ApiError::BadResponse));
        // Ключ не из 32 байтов и не в base64url.
        for key in [B64.encode([7u8; 16]), "не base64***".to_string(), String::new()] {
            let body = format!(r#"{{"url":"wss://lk.example.com","token":"a.b.c","key":"{key}"}}"#);
            let (base, _) = serve_once("200 OK", &body);
            assert_eq!(
                fetch_token(&link(&base), "default", "Анна"),
                Err(ApiError::BadResponse),
                "ключ {key:?}"
            );
        }
    }

    #[test]
    fn closed_port_is_server_unavailable() {
        // Порт свободен: слушатель закрыт сразу после того, как система выдала номер.
        let base = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", listener.local_addr().unwrap())
        };
        assert_eq!(fetch_server(&link(&base)), Err(ApiError::ServerUnavailable));
    }

    #[test]
    fn only_unavailable_server_is_retryable() {
        assert!(ApiError::ServerUnavailable.retryable());
        for error in [
            ApiError::InvalidLink,
            ApiError::UnexpectedStatus(404),
            ApiError::BadResponse,
        ] {
            assert!(!error.retryable(), "{error:?}");
        }
    }

    #[test]
    fn errors_name_their_texts() {
        assert_eq!(
            ApiError::InvalidLink.text(),
            "Ссылка неверна. Попросите её у участников сервера."
        );
        assert_eq!(ApiError::ServerUnavailable.text(), "Сервер недоступен");
        assert_eq!(ApiError::UnexpectedStatus(404).text(), "Сервер вернул ошибку 404");
    }

    #[test]
    fn create_sends_the_name_and_brings_back_the_url() {
        let body = r#"{"id":"Ab3xYzQwEr12","name":"Штаб","url":"https://<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq","rooms":[{"id":"default","name":"Default"}]}"#;
        let (base, request) = serve_once("200 OK", body);
        let created = create_server(&base, "organizer", "Штаб").unwrap();
        assert_eq!(
            created.server,
            ServerBrief {
                id: "Ab3xYzQwEr12".into(),
                name: "Штаб".into()
            }
        );
        assert_eq!(
            created.rooms,
            [RoomInfo {
                id: "default".into(),
                name: "Default".into()
            }]
        );
        // Ссылка из ответа разбирается: из неё клиент берёт адрес сервиса и секрет.
        assert!(Link::parse(&created.url).is_ok());
        let request = request.recv().unwrap();
        let (head, body) = split(&request);
        assert!(head.starts_with("post /api/servers http/1.1"), "{head}");
        assert!(head.contains("authorization: bearer organizer"), "{head}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(body).unwrap(),
            json!({ "name": "Штаб" })
        );
    }

    #[test]
    fn wrong_organizer_secret_is_its_own_error() {
        let (base, _) = serve_once("401 Unauthorized", r#"{"error":"unauthorized"}"#);
        assert_eq!(
            create_server(&base, "плохой", "Штаб"),
            Err(ApiError::BadOrganizerSecret)
        );
        assert_eq!(ApiError::BadOrganizerSecret.text(), "Неверный секрет организатора");
        assert!(!ApiError::BadOrganizerSecret.retryable());
    }

    #[test]
    fn participants_come_sorted_by_name() {
        let body = r#"{"participants":[
            {"identity":"v","name":"Вера","microphone_on":true,"screen_on":false},
            {"identity":"a","name":"Анна","microphone_on":false,"screen_on":true}]}"#;
        let (base, request) = serve_once("200 OK", body);
        let rows = fetch_participants(&link(&base), "default").unwrap();
        assert_eq!(
            rows,
            vec![
                ApiParticipant {
                    identity: "a".into(),
                    name: "Анна".into(),
                    microphone_on: false,
                    screen_on: true
                },
                ApiParticipant {
                    identity: "v".into(),
                    name: "Вера".into(),
                    microphone_on: true,
                    screen_on: false
                },
            ]
        );
        let (head, _) = split(&request.recv().unwrap());
        assert!(
            head.starts_with("get /api/rooms/default/participants http/1.1"),
            "{head}"
        );
    }

    #[test]
    fn participants_refusals_follow_the_service_codes() {
        let (base, _) = serve_once("403 Forbidden", r#"{"error":"invalid_link"}"#);
        assert_eq!(fetch_participants(&link(&base), "default"), Err(ApiError::InvalidLink));
        let (base, _) = serve_once(
            "503 Service Unavailable",
            r#"{"error":"room_unavailable","detail":"…"}"#,
        );
        assert_eq!(
            fetch_participants(&link(&base), "default"),
            Err(ApiError::ServerUnavailable)
        );
        let (base, _) = serve_once("404 Not Found", r#"{"error":"unknown_room"}"#);
        assert_eq!(
            fetch_participants(&link(&base), "default"),
            Err(ApiError::UnexpectedStatus(404))
        );
    }

    #[test]
    fn empty_participants_are_an_empty_list() {
        let (base, _) = serve_once("200 OK", r#"{"participants":[]}"#);
        let rows = fetch_participants(&link(&base), "default").unwrap();
        assert_eq!(rows, Vec::new());
    }
}

#[cfg(test)]
mod proptests {
    use base64::Engine;
    use proptest::prelude::*;

    use super::*;

    proptest! {
        /// Ключ, закодированный как в ответе сервиса, читается в точности обратно.
        #[test]
        fn decode_key_roundtrips_32_bytes(key in proptest::collection::vec(any::<u8>(), 32..=32)) {
            let text = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&key);
            let decoded = decode_key(&text).expect("закодированный ключ читается");
            prop_assert_eq!(decoded.as_slice(), key.as_slice());
        }

        /// Произвольный текст не паникует: ключ или отказ (нечитаемый ключ — BadResponse).
        #[test]
        fn garbage_text_is_rejected_without_panicking(text in any::<String>()) {
            let _ = decode_key(&text);
        }
    }
}
