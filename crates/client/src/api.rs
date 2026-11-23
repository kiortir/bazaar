use std::time::Duration;

use kiotalk_core::invite::Invite;
use serde::{Deserialize, Serialize};

/// Дольше этого запрос к сервису ссылок не ждём.
const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Serialize)]
struct TokenRequest<'a> {
    room: &'a str,
    exp: u64,
    sig: &'a str,
    name: &'a str,
}

#[derive(Debug, PartialEq, Deserialize)]
pub struct Fetched {
    pub url: String,
    pub token: String,
}

/// Ответ `POST /api/rooms`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CreatedRoom {
    pub url: String,
    /// Срок ссылки в UTC, как его прислал сервис.
    pub expires_at: String,
}

/// Ошибка сервиса ссылок. Тексты — из таблицы раздела 8 спецификации.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiError {
    /// Сервер не ответил на запрос.
    ServerUnavailable,
    /// 403: подпись неверна или ссылка устарела.
    InvalidInvite,
    /// 401 на создание встречи.
    BadOrganizerSecret,
    /// Код, который клиент не разбирает.
    UnexpectedStatus(u16),
    /// Ответ не разбирается.
    BadResponse,
}

impl ApiError {
    pub fn text(&self) -> String {
        match self {
            Self::ServerUnavailable => "Сервер недоступен".to_string(),
            Self::InvalidInvite => "Ссылка устарела или неверна".to_string(),
            Self::BadOrganizerSecret => "Неверный секрет организатора".to_string(),
            Self::UnexpectedStatus(code) => format!("Сервер вернул ошибку {code}"),
            Self::BadResponse => "Сервер вернул нечитаемый ответ".to_string(),
        }
    }

    /// «Повторить» показывается, только когда сервер не ответил.
    pub fn retryable(&self) -> bool {
        matches!(self, Self::ServerUnavailable)
    }
}

/// Разбирает исход запроса: `denied_status` превращает в `denied`, транспортную ошибку — в «Сервер недоступен».
fn send(
    result: Result<ureq::Response, ureq::Error>,
    denied_status: u16,
    denied: ApiError,
) -> Result<ureq::Response, ApiError> {
    match result {
        Ok(response) => Ok(response),
        Err(ureq::Error::Status(code, _)) if code == denied_status => Err(denied),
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

/// Меняет ссылку на токен LiveKit. Ключ шифрования в запрос не попадает.
pub fn fetch_token(service_base: &str, invite: &Invite, name: &str) -> Result<Fetched, ApiError> {
    let request = TokenRequest {
        room: &invite.room,
        exp: invite.expires_at,
        sig: &invite.sig_b64(),
        name,
    };
    let body = serde_json::to_value(request).map_err(|_| ApiError::BadResponse)?;
    let response = ureq::post(&format!("{service_base}/api/token")).timeout(TIMEOUT).send_json(body);
    read_json(send(response, 403, ApiError::InvalidInvite)?)
}

/// Создаёт встречу по секрету организатора и возвращает ссылку на неё.
pub fn create_room(service_base: &str, organizer_secret: &str) -> Result<CreatedRoom, ApiError> {
    let authorization = format!("Bearer {organizer_secret}");
    let response = ureq::post(&format!("{service_base}/api/rooms"))
        .timeout(TIMEOUT)
        .set("authorization", &authorization)
        .call();
    read_json(send(response, 401, ApiError::BadOrganizerSecret)?)
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::{TcpListener, TcpStream},
    };

    use kiotalk_core::invite::Invite;

    use super::*;

    fn invite() -> Invite {
        Invite::create("room1", 2_000, [7u8; 32], b"link-secret-for-tests")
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

    #[test]
    fn token_request_carries_invite_without_key() {
        let (base, request) = serve_once("200 OK", r#"{"url":"wss://lk.example.com","token":"a.b.c"}"#);
        let fetched = fetch_token(&base, &invite(), "Анна").unwrap();
        assert_eq!(fetched.url, "wss://lk.example.com");
        assert_eq!(fetched.token, "a.b.c");
        let request = request.recv().unwrap();
        assert!(request.starts_with("POST /api/token HTTP/1.1"), "{request}");
        let body = request.split("\r\n\r\n").nth(1).unwrap();
        let value: serde_json::Value = serde_json::from_str(body).unwrap();
        let mut keys: Vec<&str> = value.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        // Ключа шифрования в запросе нет: только эти четыре поля.
        assert_eq!(keys, ["exp", "name", "room", "sig"]);
        assert_eq!(value["name"], "Анна");
        assert_eq!(value["room"], "room1");
    }

    #[test]
    fn token_403_is_invalid_invite() {
        let (base, _) = serve_once("403 Forbidden", r#"{"error":"invalid_invite"}"#);
        assert_eq!(fetch_token(&base, &invite(), "Анна"), Err(ApiError::InvalidInvite));
    }

    #[test]
    fn other_status_is_unexpected() {
        let (base, _) = serve_once("400 Bad Request", r#"{"error":"bad_request"}"#);
        assert_eq!(fetch_token(&base, &invite(), "Анна"), Err(ApiError::UnexpectedStatus(400)));
    }

    #[test]
    fn unreadable_answer_is_bad_response() {
        let (base, _) = serve_once("200 OK", "not json");
        assert_eq!(fetch_token(&base, &invite(), "Анна"), Err(ApiError::BadResponse));
    }

    #[test]
    fn closed_port_is_server_unavailable() {
        // Порт свободен: слушатель закрыт сразу после того, как система выдала номер.
        let base = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", listener.local_addr().unwrap())
        };
        assert_eq!(fetch_token(&base, &invite(), "Анна"), Err(ApiError::ServerUnavailable));
    }

    #[test]
    fn create_room_sends_secret_and_returns_link() {
        let body = r#"{"url":"http://127.0.0.1:8080/j#r=1","expires_at":"2026-11-24T12:00:00Z"}"#;
        let (base, request) = serve_once("200 OK", body);
        let created = create_room(&base, "dev-organizer-secret").unwrap();
        assert_eq!(created.url, "http://127.0.0.1:8080/j#r=1");
        assert_eq!(created.expires_at, "2026-11-24T12:00:00Z");
        let request = request.recv().unwrap();
        assert!(request.starts_with("POST /api/rooms HTTP/1.1"), "{request}");
        assert!(request.to_lowercase().contains("authorization: bearer dev-organizer-secret"), "{request}");
    }

    #[test]
    fn create_room_401_is_bad_secret() {
        let (base, _) = serve_once("401 Unauthorized", r#"{"error":"unauthorized"}"#);
        assert_eq!(create_room(&base, "nope"), Err(ApiError::BadOrganizerSecret));
    }

    #[test]
    fn only_unavailable_server_is_retryable() {
        assert!(ApiError::ServerUnavailable.retryable());
        for error in [ApiError::InvalidInvite, ApiError::BadOrganizerSecret, ApiError::UnexpectedStatus(500), ApiError::BadResponse] {
            assert!(!error.retryable(), "{error:?}");
        }
    }
}
