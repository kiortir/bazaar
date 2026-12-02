//! REST-клиент сервиса учётных записей (спека У6, Р3–Р5): вход по логину и паролю,
//! сессия `Bearer`, серверы и состав, токен связи. Транспорт — синхронный `ureq`
//! с общим таймаутом; блокирующий поток выбирает вызывающий код (`spawn_blocking`).

use std::{fmt::Write as _, time::Duration};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use serde::Deserialize;

/// Дольше этого запрос к сервису не ждём.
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

/// Ошибка маршрутов учётных записей. Тексты — спека У6, Р4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiError {
    /// Сеть, таймаут или 5xx: сервис не ответил.
    Unavailable,
    /// 401 на входе: логин или пароль неверны — сервис их не различает.
    BadCredentials,
    /// 401 вне входа: сессии нет или она истекла. Сигнал «стереть токен, открыть вход».
    Unauthorized,
    /// 403 и 404: права нет или сервера больше нет — для человека одно и то же.
    Forbidden,
    /// 400: сервис отклонил запрос — имя, пароль, состав.
    Rejected,
    /// Ответ не разбирается.
    BadResponse,
}

impl ApiError {
    /// Сообщение для окна.
    #[must_use]
    pub fn text(self) -> String {
        self.message().to_string()
    }

    /// Текст отказа как константа: экраны хранят строку состояния `&'static str`
    /// (`Login::error`), а тексты отказа — литералы.
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::Unavailable => "Сервер недоступен",
            Self::BadCredentials => "Неверный логин или пароль",
            Self::Unauthorized => "Сессия закончилась. Войдите ещё раз.",
            Self::Forbidden => "Доступа к этому серверу нет",
            Self::Rejected => "Сервер отклонил запрос",
            Self::BadResponse => "Сервер вернул нечитаемый ответ",
        }
    }

    /// «Повторить» показывается, только когда сервис не ответил.
    #[must_use]
    pub fn retryable(self) -> bool {
        matches!(self, Self::Unavailable)
    }
}

/// Учётная запись: из ответа входа и `GET`/`PUT /api/me`. Хеш пароля наружу не выходит.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Account {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub is_admin: bool,
}

/// Член состава сервера. `id` — постоянный идентификатор учётки, он же identity в `LiveKit`.
// `pub` среди `pub(crate)` окружения: состав лобби — публичное поле экрана, интеграционная
// визуальная приёмка импортирует его из `kiotalk_client::api` (conventions.md §6 — фасад).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub is_admin: bool,
}

/// Участник комнаты по опросу: кто сейчас в комнате и что у него включено.
// «почему» `pub`: см. `Member`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomMember {
    pub identity: String,
    pub name: String,
    pub microphone_on: bool,
    pub screen_on: bool,
}

/// Ответ `POST /api/servers/<id>/rooms/<комната>/token`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoomAccess {
    pub url: String,
    pub token: String,
    /// Ключ шифрования: приходит только вместе с токеном и нигде не хранится.
    pub key: [u8; 32],
}

/// Ответ `POST /api/login`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Login {
    pub token: String,
    pub account: Account,
}

/// Ответ `GET /api/servers/<id>`: сервер, комнаты и полный состав.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServerInfo {
    pub server: ServerBrief,
    pub rooms: Vec<RoomInfo>,
    pub members: Vec<Member>,
}

// Формы ответов сервиса — как в `link-service/src/http/dto.rs`; наружу выходят только типы выше.

/// `AccountDto`.
#[derive(Deserialize)]
struct AccountDto {
    id: String,
    username: String,
    display_name: String,
    is_admin: bool,
}

/// `LoginResponse`.
#[derive(Deserialize)]
struct LoginResponseDto {
    token: String,
    account: AccountDto,
}

/// `MemberDto`.
#[derive(Deserialize)]
struct MemberDto {
    id: String,
    username: String,
    display_name: String,
    is_admin: bool,
}

/// `ServerOverviewDto` в списке «моих серверов»: комнаты клиенту не нужны, поле игнорируется.
#[derive(Deserialize)]
struct ServerOverviewDto {
    id: String,
    name: String,
}

/// `MyServersResponse`.
#[derive(Deserialize)]
struct MyServersResponseDto {
    servers: Vec<ServerOverviewDto>,
}

/// `ServerResponse`.
#[derive(Deserialize)]
struct ServerResponseDto {
    server: ServerBrief,
    rooms: Vec<RoomInfo>,
    members: Vec<MemberDto>,
}

/// `ParticipantDto`.
#[derive(Deserialize)]
struct ParticipantDto {
    identity: String,
    name: String,
    microphone_on: bool,
    screen_on: bool,
}

/// `ParticipantsResponse`.
#[derive(Deserialize)]
struct ParticipantsResponseDto {
    participants: Vec<ParticipantDto>,
}

/// `TokenResponse`.
#[derive(Deserialize)]
struct TokenResponseDto {
    url: String,
    token: String,
    key: String,
}

/// Тело отказа сервиса: `{"error": код}`.
#[derive(Deserialize)]
struct ErrorDto {
    error: String,
}

impl From<AccountDto> for Account {
    fn from(dto: AccountDto) -> Self {
        Self {
            id: dto.id,
            username: dto.username,
            display_name: dto.display_name,
            is_admin: dto.is_admin,
        }
    }
}

impl From<MemberDto> for Member {
    fn from(dto: MemberDto) -> Self {
        Self {
            id: dto.id,
            username: dto.username,
            display_name: dto.display_name,
            is_admin: dto.is_admin,
        }
    }
}

impl From<ParticipantDto> for RoomMember {
    fn from(dto: ParticipantDto) -> Self {
        Self {
            identity: dto.identity,
            name: dto.name,
            microphone_on: dto.microphone_on,
            screen_on: dto.screen_on,
        }
    }
}

/// Адрес сервиса, как его ввёл человек: без схемы считается `https://`; порт, путь,
/// запрос и фрагмент остаются как введены — сервис может стоять за обратным прокси
/// с префиксом. `None` — адрес не разбирается: нет хоста, чужая схема, порт не из цифр.
#[must_use]
pub(crate) fn normalize_service_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let url = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    // Хост с портом — до первого `/`, `?` или `#`.
    rest.split(['/', '?', '#']).next().is_some_and(has_host).then_some(url)
}

/// В authority (`host[:port]`, возможна `userinfo@`) есть хост: не пуст и без пробелов,
/// порт — только цифры.
fn has_host(authority: &str) -> bool {
    if authority.is_empty() || authority.contains(char::is_whitespace) {
        return false;
    }
    let host_and_port = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let (host, port) = if let Some(bracketed) = host_and_port.strip_prefix('[') {
        // Адрес в квадратных скобках — `IPv6`; порт — сразу после закрывающей скобки.
        match bracketed.split_once(']') {
            Some((host, tail)) if tail.is_empty() || tail.starts_with(':') => (host, tail.strip_prefix(':')),
            _ => return false,
        }
    } else {
        host_and_port
            .rsplit_once(':')
            .map_or((host_and_port, None), |(host, port)| (host, Some(port)))
    };
    let digits_only = |port: &str| !port.is_empty() && port.chars().all(|digit| digit.is_ascii_digit());
    !host.is_empty() && port.is_none_or(digits_only)
}

/// Запрос к сервису с токеном сессии в заголовке и общим таймаутом.
///
/// Значение заголовка обязано быть видимыми ASCII, иначе ureq отклоняет запрос ещё до отправки
/// (`BadHeader`). Настоящие токены сессии — видимые ASCII и уходят как есть; мусор в
/// сохранённом токене кодируется процентами, чтобы отказ пришёл от сервиса (401), а не был
/// догадкой клиента.
fn authorized(request: ureq::Request, token: &str) -> ureq::Request {
    let mut on_the_wire = String::new();
    for byte in token.bytes() {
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

/// Отказ сервиса по статусу и телу. 5xx — сервис не ответил, тело не важно; иначе тело
/// обязано нести `{"error": код}`, а статус читается так: 401 — сессии нет, 403 и 404 —
/// доступа нет («сервера больше нет» ведёт себя как «доступа нет»: вернуться к списку и
/// перечитать), прочие 4xx — запрос отклонён.
fn status_error(status: u16, body: &str) -> ApiError {
    if status >= 500 {
        log::warn!("сервис ответил с кодом {status}");
        return ApiError::Unavailable;
    }
    let Some(code) = error_code(body) else {
        log::warn!("сервис ответил с кодом {status} без кода ошибки");
        return ApiError::BadResponse;
    };
    log::debug!("сервис отклонил запрос: {status} {code}");
    match status {
        401 => ApiError::Unauthorized,
        403 | 404 => ApiError::Forbidden,
        _ => ApiError::Rejected,
    }
}

/// Отказ на входе: 401 — неверные логин или пароль, а не «сессия закончилась»; остальное
/// читается как везде.
fn login_error(status: u16, body: &str) -> ApiError {
    match status_error(status, body) {
        ApiError::Unauthorized => ApiError::BadCredentials,
        other => other,
    }
}

/// Код ошибки из тела отказа; `None` — не `JSON` или без поля `error`.
fn error_code(body: &str) -> Option<String> {
    serde_json::from_str::<ErrorDto>(body).ok().map(|dto| dto.error)
}

/// Ключ шифрования из ответа: 32 байта в base64url без заполнения; иное — нечитаемый ответ.
fn decode_key(text: &str) -> Result<[u8; 32], ApiError> {
    let mut key = [0u8; 32];
    let decoded = B64
        .decode(text)
        .map_err(|error| unreadable(format!("ключ шифрования не в base64url: {error}")))?;
    if decoded.len() != key.len() {
        return Err(unreadable(format!(
            "ключ шифрования из {} байтов, а не 32",
            decoded.len()
        )));
    }
    key.copy_from_slice(&decoded);
    Ok(key)
}

/// Нечитаемый ответ: не `JSON`, не та форма, ключ не из 32 байтов.
fn unreadable(cause: impl std::fmt::Display) -> ApiError {
    log::warn!("сервис прислал нечитаемый ответ: {cause}");
    ApiError::BadResponse
}

/// Тело успешного ответа текстом. Отказ читается по статусу и телу (`on_status`); у 5xx
/// тело не читается — ответ понятен и без него. Транспорт и таймаут — сервис не ответил.
fn text_of(
    result: Result<ureq::Response, ureq::Error>,
    on_status: fn(u16, &str) -> ApiError,
) -> Result<String, ApiError> {
    match result {
        Ok(response) => response.into_string().map_err(unreadable),
        Err(ureq::Error::Status(code, response)) => {
            let body = if code >= 500 {
                String::new()
            } else {
                response.into_string().unwrap_or_else(|error| {
                    log::warn!("тело отказа сервиса не прочитано: {error}");
                    String::new()
                })
            };
            Err(on_status(code, &body))
        }
        Err(error) => {
            log::warn!("сервис недоступен: {error}");
            Err(ApiError::Unavailable)
        }
    }
}

/// Успешный ответ без содержимого (`200` с пустым телом): тело прочитано и выброшено.
fn unit_of(result: Result<ureq::Response, ureq::Error>) -> Result<(), ApiError> {
    text_of(result, status_error).map(|_| ())
}

/// Разбирает текст ответа в форму сервиса.
fn parse_json<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, ApiError> {
    serde_json::from_str(text).map_err(unreadable)
}

fn account_from(text: &str) -> Result<Account, ApiError> {
    Ok(parse_json::<AccountDto>(text)?.into())
}

fn login_from(text: &str) -> Result<Login, ApiError> {
    let dto: LoginResponseDto = parse_json(text)?;
    Ok(Login {
        token: dto.token,
        account: dto.account.into(),
    })
}

fn servers_from(text: &str) -> Result<Vec<ServerBrief>, ApiError> {
    let dto: MyServersResponseDto = parse_json(text)?;
    Ok(dto
        .servers
        .into_iter()
        .map(|server| ServerBrief {
            id: server.id,
            name: server.name,
        })
        .collect())
}

fn server_info_from(text: &str) -> Result<ServerInfo, ApiError> {
    let dto: ServerResponseDto = parse_json(text)?;
    Ok(ServerInfo {
        server: dto.server,
        rooms: dto.rooms,
        members: dto.members.into_iter().map(Member::from).collect(),
    })
}

fn participants_from(text: &str) -> Result<Vec<RoomMember>, ApiError> {
    let dto: ParticipantsResponseDto = parse_json(text)?;
    let mut rows: Vec<RoomMember> = dto.participants.into_iter().map(RoomMember::from).collect();
    // Сервис отдаёт участников в произвольном порядке: клиент сортирует, чтобы список
    // не прыгал от опроса к опросу (спека сервера 7).
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(rows)
}

fn room_access_from(text: &str) -> Result<RoomAccess, ApiError> {
    let dto: TokenResponseDto = parse_json(text)?;
    Ok(RoomAccess {
        url: dto.url,
        token: dto.token,
        key: decode_key(&dto.key)?,
    })
}

/// Вход: логин и пароль за токен сессии и учётную запись. Единственный вызов без
/// `Authorization: Bearer` — сессии ещё нет.
///
/// # Errors
///
/// Возвращает `ApiError`: неверные логин или пароль (401) — `BadCredentials`, сеть или
/// 5xx — `Unavailable`, нечитаемый ответ — `BadResponse`.
pub(crate) fn login(base: &str, username: &str, password: &str) -> Result<Login, ApiError> {
    let response = ureq::post(&format!("{base}/api/login"))
        .timeout(TIMEOUT)
        .send_json(serde_json::json!({ "username": username, "password": password }));
    login_from(&text_of(response, login_error)?)
}

/// Учётная запись сессии: `GET /api/me`.
///
/// # Errors
///
/// Возвращает `ApiError`: сессии нет или истекла (401) — `Unauthorized`, сеть или 5xx —
/// `Unavailable`, нечитаемый ответ — `BadResponse`.
pub(crate) fn me(base: &str, token: &str) -> Result<Account, ApiError> {
    let response = authorized(ureq::get(&format!("{base}/api/me")), token).call();
    account_from(&text_of(response, status_error)?)
}

/// Новое отображаемое имя: `PUT /api/me`; в ответ — обновлённая учётная запись.
///
/// # Errors
///
/// Возвращает `ApiError`: имя не прошло проверку сервиса (400) — `Rejected`, сессии нет
/// (401) — `Unauthorized`, сеть или 5xx — `Unavailable`, нечитаемый ответ — `BadResponse`.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "зарезервированное API: потребители — профиль в задаче 7 плана У6"
    )
)]
pub(crate) fn update_name(base: &str, token: &str, display_name: &str) -> Result<Account, ApiError> {
    let response = authorized(ureq::put(&format!("{base}/api/me")), token)
        .send_json(serde_json::json!({ "display_name": display_name }));
    account_from(&text_of(response, status_error)?)
}

/// Смена пароля: `POST /api/me/password`. Сервис отзывает все сессии учётки, включая
/// текущую, — клиент перелогинивается сам.
///
/// # Errors
///
/// Возвращает `ApiError`: старый пароль неверен или новый слаб (400) — `Rejected`,
/// сессии нет (401) — `Unauthorized`, сеть или 5xx — `Unavailable`, нечитаемый ответ —
/// `BadResponse`.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "зарезервированное API: потребители — профиль в задаче 7 плана У6"
    )
)]
pub(crate) fn change_password(base: &str, token: &str, old: &str, new: &str) -> Result<(), ApiError> {
    let response = authorized(ureq::post(&format!("{base}/api/me/password")), token)
        .send_json(serde_json::json!({ "old": old, "new": new }));
    unit_of(response)
}

/// Выход: `POST /api/logout` — токен отзывается на сервисе, клиент свой стирает.
///
/// # Errors
///
/// Возвращает `ApiError`: сессии нет (401) — `Unauthorized`, сеть или 5xx —
/// `Unavailable`, нечитаемый ответ — `BadResponse`.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "зарезервированное API: потребители — выходы в задаче 8 плана У6"
    )
)]
pub(crate) fn logout(base: &str, token: &str) -> Result<(), ApiError> {
    unit_of(authorized(ureq::post(&format!("{base}/api/logout")), token).call())
}

/// Серверы, где состоит учётка: `GET /api/my/servers`, в порядке сервиса.
///
/// # Errors
///
/// Возвращает `ApiError`: сессии нет (401) — `Unauthorized`, сеть или 5xx —
/// `Unavailable`, нечитаемый ответ — `BadResponse`.
pub(crate) fn my_servers(base: &str, token: &str) -> Result<Vec<ServerBrief>, ApiError> {
    let response = authorized(ureq::get(&format!("{base}/api/my/servers")), token).call();
    servers_from(&text_of(response, status_error)?)
}

/// Сервер: имя, комнаты и полный состав — `GET /api/servers/<id>`.
///
/// # Errors
///
/// Возвращает `ApiError`: доступа нет или сервера больше нет (403, 404) — `Forbidden`,
/// сессии нет (401) — `Unauthorized`, сеть или 5xx — `Unavailable`, нечитаемый ответ —
/// `BadResponse`.
pub(crate) fn server_view(base: &str, token: &str, server_id: &str) -> Result<ServerInfo, ApiError> {
    let response = authorized(ureq::get(&format!("{base}/api/servers/{server_id}")), token).call();
    server_info_from(&text_of(response, status_error)?)
}

/// Кто сейчас в комнате: `GET /api/servers/<id>/rooms/<комната>/participants`, по имени.
///
/// # Errors
///
/// Возвращает `ApiError`: доступа нет, сервера или комнаты нет (403, 404) — `Forbidden`,
/// сессии нет (401) — `Unauthorized`, сеть или 5xx — `Unavailable`, нечитаемый ответ —
/// `BadResponse`.
pub(crate) fn room_participants(
    base: &str,
    token: &str,
    server_id: &str,
    room_id: &str,
) -> Result<Vec<RoomMember>, ApiError> {
    let response = authorized(
        ureq::get(&format!("{base}/api/servers/{server_id}/rooms/{room_id}/participants")),
        token,
    )
    .call();
    participants_from(&text_of(response, status_error)?)
}

/// Токен связи: `POST /api/servers/<id>/rooms/<комната>/token`. Тела нет: имя и identity
/// в `LiveKit` ставит сервис, личность — сессия в заголовке.
///
/// # Errors
///
/// Возвращает `ApiError`: права на связь нет (состав, 403) или сервера и комнаты нет
/// (404) — `Forbidden`, сессии нет (401) — `Unauthorized`, сеть или 5xx — `Unavailable`,
/// нечитаемый ответ или ключ не из 32 байтов — `BadResponse`.
pub(crate) fn room_token(base: &str, token: &str, server_id: &str, room_id: &str) -> Result<RoomAccess, ApiError> {
    let response = authorized(
        ureq::post(&format!("{base}/api/servers/{server_id}/rooms/{room_id}/token")),
        token,
    )
    .call();
    room_access_from(&text_of(response, status_error)?)
}

/// Покинуть сервер: `DELETE /api/my/servers/<id>` — состава больше нет, право на связь
/// теряется.
///
/// # Errors
///
/// Возвращает `ApiError`: участия не было (404) — `Forbidden`, сессии нет (401) —
/// `Unauthorized`, сеть или 5xx — `Unavailable`, нечитаемый ответ — `BadResponse`.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "зарезервированное API: потребители — покидание сервера в задаче 8 плана У6"
    )
)]
pub(crate) fn leave_server(base: &str, token: &str, server_id: &str) -> Result<(), ApiError> {
    unit_of(authorized(ureq::delete(&format!("{base}/api/my/servers/{server_id}")), token).call())
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::mpsc,
    };

    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
    use serde_json::{Value, json};

    use super::*;

    const TOKEN: &str = "s3ss10n-t0ken-0k";
    const ACCOUNT: &str =
        r#"{"id":"019543c0-0000-7000-8000-000000000001","username":"anna","display_name":"Анна","is_admin":false}"#;

    #[test]
    fn status_error_maps_codes() {
        let cases = [
            (401, r#"{"error":"unauthorized"}"#, ApiError::Unauthorized),
            (403, r#"{"error":"forbidden"}"#, ApiError::Forbidden),
            (404, r#"{"error":"unknown_server"}"#, ApiError::Forbidden),
            (400, r#"{"error":"bad_request"}"#, ApiError::Rejected),
            (500, "", ApiError::Unavailable),
        ];
        for (status, body, expected) in cases {
            assert_eq!(status_error(status, body), expected, "{status} {body}");
        }
    }

    #[test]
    fn login_error_maps_401_to_bad_credentials() {
        assert_eq!(
            login_error(401, r#"{"error":"unauthorized"}"#),
            ApiError::BadCredentials
        );
        // Остальные отказы на входе читаются как везде.
        assert_eq!(login_error(400, r#"{"error":"bad_request"}"#), ApiError::Rejected);
        assert_eq!(login_error(503, ""), ApiError::Unavailable);
    }

    #[test]
    fn error_text_matches_spec() {
        let cases = [
            (ApiError::Unavailable, "Сервер недоступен"),
            (ApiError::BadCredentials, "Неверный логин или пароль"),
            (ApiError::Unauthorized, "Сессия закончилась. Войдите ещё раз."),
            (ApiError::Forbidden, "Доступа к этому серверу нет"),
            (ApiError::Rejected, "Сервер отклонил запрос"),
            (ApiError::BadResponse, "Сервер вернул нечитаемый ответ"),
        ];
        for (error, text) in cases {
            assert_eq!(error.text(), text, "{error:?}");
        }
        // «Повторить» — только когда сервис не ответил.
        assert!(ApiError::Unavailable.retryable());
        for error in [
            ApiError::BadCredentials,
            ApiError::Unauthorized,
            ApiError::Forbidden,
            ApiError::Rejected,
            ApiError::BadResponse,
        ] {
            assert!(!error.retryable(), "{error:?}");
        }
    }

    #[test]
    fn error_body_without_code_is_bad_response() {
        for body in ["", "not json", "{}", r#"{"detail":"…"}"#, r#"{"error":42}"#] {
            assert_eq!(status_error(403, body), ApiError::BadResponse, "тело {body:?}");
            assert_eq!(login_error(401, body), ApiError::BadResponse, "тело {body:?}");
        }
    }

    #[test]
    fn room_access_decodes_key() {
        let body = format!(
            r#"{{"url":"wss://lk.example.com","token":"a.b.c","key":"{}"}}"#,
            B64.encode([7u8; 32])
        );
        assert_eq!(
            room_access_from(&body).unwrap(),
            RoomAccess {
                url: "wss://lk.example.com".into(),
                token: "a.b.c".into(),
                key: [7; 32],
            }
        );
        // Короткий и битый ключ — тот же нечитаемый ответ.
        for key in [B64.encode([7u8; 16]), "не base64***".to_string(), String::new()] {
            let body = format!(r#"{{"url":"wss://lk.example.com","token":"a.b.c","key":"{key}"}}"#);
            assert_eq!(room_access_from(&body), Err(ApiError::BadResponse), "ключ {key:?}");
        }
        assert_eq!(room_access_from("not json"), Err(ApiError::BadResponse));
    }

    #[test]
    fn account_parses_from_login_payload() {
        let anna = Account {
            id: "019543c0-0000-7000-8000-000000000001".into(),
            username: "anna".into(),
            display_name: "Анна".into(),
            is_admin: false,
        };
        let login = login_from(&format!(r#"{{"token":"t-ok","account":{ACCOUNT}}}"#)).unwrap();
        assert_eq!(login.token, "t-ok");
        assert_eq!(login.account, anna);
        assert_eq!(login.account.display_name, "Анна", "имя — отображаемое имя учётки");
        // Тот же ответ у `GET` и `PUT /api/me`.
        assert_eq!(account_from(ACCOUNT).unwrap(), anna);
        assert!(
            account_from(r#"{"id":"i","username":"u","display_name":"У","is_admin":true}"#)
                .unwrap()
                .is_admin,
            "флаг администратора читается"
        );
        assert_eq!(login_from(r#"{"token":"t"}"#), Err(ApiError::BadResponse), "без учётки");
        assert_eq!(
            account_from(r#"{"id":"i","username":"u","display_name":"У"}"#),
            Err(ApiError::BadResponse),
            "без флага"
        );
    }

    #[test]
    fn server_info_parses_server_rooms_and_members() {
        let body = r#"{"server":{"id":"Ab3xYzQwEr12","name":"Штаб"},"rooms":[{"id":"default","name":"Default"}],"members":[
            {"id":"019543c0-0000-7000-8000-000000000002","username":"boris","display_name":"Борис","is_admin":false},
            {"id":"019543c0-0000-7000-8000-000000000001","username":"anna","display_name":"Анна","is_admin":true}]}"#;
        let info = server_info_from(body).unwrap();
        assert_eq!(
            info.server,
            ServerBrief {
                id: "Ab3xYzQwEr12".into(),
                name: "Штаб".into()
            }
        );
        assert_eq!(
            info.rooms,
            [RoomInfo {
                id: "default".into(),
                name: "Default".into()
            }]
        );
        assert_eq!(info.members.len(), 2, "полный состав, как отдал сервис");
        assert_eq!(info.members[0].id, "019543c0-0000-7000-8000-000000000002");
        assert_eq!(info.members[0].username, "boris");
        assert_eq!(info.members[0].display_name, "Борис");
        assert!(!info.members[0].is_admin);
        assert!(info.members[1].is_admin);
        assert_eq!(server_info_from("not json"), Err(ApiError::BadResponse));
    }

    #[test]
    fn participants_parse_sorted_by_name() {
        let body = r#"{"participants":[
            {"identity":"v","name":"Вера","microphone_on":true,"screen_on":false},
            {"identity":"a","name":"Анна","microphone_on":false,"screen_on":true}]}"#;
        let rows = participants_from(body).unwrap();
        assert_eq!(rows.len(), 2);
        // Сервис отдаёт произвольно: клиент сортирует, чтобы список не прыгал от опроса к опросу.
        assert_eq!(rows[0].identity, "a");
        assert_eq!(rows[0].name, "Анна");
        assert!(!rows[0].microphone_on && rows[0].screen_on);
        assert_eq!(rows[1].identity, "v");
        assert_eq!(rows[1].name, "Вера");
        assert!(rows[1].microphone_on && !rows[1].screen_on);
        assert_eq!(participants_from(r#"{"participants":[]}"#).unwrap(), Vec::new());
        assert_eq!(participants_from("not json"), Err(ApiError::BadResponse));
    }

    #[test]
    fn my_servers_keeps_ids_and_names() {
        // В элементе списка есть комнаты — клиент их не разбирает, порядок сервиса сохраняется.
        let body = r#"{"servers":[{"id":"B","name":"Бета","rooms":[]},{"id":"A","name":"Альфа","rooms":[{"id":"default","name":"Default"}]}]}"#;
        assert_eq!(
            servers_from(body).unwrap(),
            [
                ServerBrief {
                    id: "B".into(),
                    name: "Бета".into()
                },
                ServerBrief {
                    id: "A".into(),
                    name: "Альфа".into()
                },
            ]
        );
        assert_eq!(servers_from(r#"{"servers":[]}"#).unwrap(), Vec::new());
    }

    #[test]
    fn service_url_with_port_and_path_is_preserved() {
        // Порт, путь, запрос и фрагмент остаются как введены: сервис может стоять за прокси с префиксом.
        for raw in [
            "http://localhost:8080",
            "https://host/путь",
            "https://host:8443/путь?q=1#фрагмент",
        ] {
            assert_eq!(normalize_service_url(raw).as_deref(), Some(raw), "{raw}");
        }
        // Меняется только одно: пробелы по краям отбрасываются.
        assert_eq!(
            normalize_service_url(" http://localhost:8080 ").as_deref(),
            Some("http://localhost:8080")
        );
    }

    #[test]
    fn schemeless_address_becomes_https() {
        assert_eq!(
            normalize_service_url("talk.example.com").as_deref(),
            Some("https://talk.example.com")
        );
        assert_eq!(
            normalize_service_url(" talk.example.com ").as_deref(),
            Some("https://talk.example.com")
        );
        assert_eq!(
            normalize_service_url("localhost:8080").as_deref(),
            Some("https://localhost:8080")
        );
        assert_eq!(normalize_service_url("host/путь").as_deref(), Some("https://host/путь"));
        assert_eq!(
            normalize_service_url("[::1]:8080").as_deref(),
            Some("https://[::1]:8080")
        );
        for garbage in [
            "",
            "   ",
            "://",
            "http://",
            "https://",
            "ftp://talk.example.com",
            "talk example.com",
            "http://host:порт",
            "http:///path",
        ] {
            assert_eq!(normalize_service_url(garbage), None, "{garbage:?}");
        }
    }

    /// Сервер на один запрос: отвечает `status` с телом `body` и отдаёт текст запроса.
    fn serve_once(status: &str, body: &str) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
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

    /// Читает запрос до конца тела (заголовок и тело могут прийти разными пакетами).
    fn read_request(stream: &mut std::net::TcpStream) -> String {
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

    /// Запрос пришёл ровно такой: первая строка и заголовок авторизации (сравниваются в
    /// нижнем регистре — `Bearer` шлётся как есть), тело — до последнего байта.
    fn assert_request(request: &str, first_line: &str, token: Option<&str>, body: Option<Value>) {
        let (head, text) = request.split_once("\r\n\r\n").unwrap();
        let head = head.to_lowercase();
        assert!(head.starts_with(&format!("{first_line} http/1.1")), "{head}");
        match token {
            Some(token) => assert!(head.contains(&format!("authorization: bearer {token}")), "{head}"),
            None => assert!(!head.contains("authorization:"), "{head}"),
        }
        match body {
            Some(body) => assert_eq!(serde_json::from_str::<Value>(text).unwrap(), body, "тело запроса"),
            None => assert!(text.is_empty(), "тела нет: {text:?}"),
        }
    }

    #[test]
    fn login_sends_credentials_without_a_bearer() {
        let (base, request) = serve_once("200 OK", &format!(r#"{{"token":"t-ok","account":{ACCOUNT}}}"#));
        let login = login(&base, "anna", "parol").unwrap();
        assert_eq!(login.token, "t-ok");
        assert_eq!(login.account.username, "anna");
        assert_request(
            &request.recv().unwrap(),
            "post /api/login",
            None,
            Some(json!({ "username": "anna", "password": "parol" })),
        );
    }

    #[test]
    fn session_calls_carry_the_bearer_token_and_their_routes() {
        let (base, request) = serve_once("200 OK", ACCOUNT);
        me(&base, TOKEN).unwrap();
        assert_request(&request.recv().unwrap(), "get /api/me", Some(TOKEN), None);

        let (base, request) = serve_once("200 OK", ACCOUNT);
        update_name(&base, TOKEN, "Анна Петрова").unwrap();
        assert_request(
            &request.recv().unwrap(),
            "put /api/me",
            Some(TOKEN),
            Some(json!({ "display_name": "Анна Петрова" })),
        );

        let (base, request) = serve_once("200 OK", "");
        change_password(&base, TOKEN, "старый", "новый").unwrap();
        assert_request(
            &request.recv().unwrap(),
            "post /api/me/password",
            Some(TOKEN),
            Some(json!({ "old": "старый", "new": "новый" })),
        );

        let (base, request) = serve_once("200 OK", "");
        logout(&base, TOKEN).unwrap();
        assert_request(&request.recv().unwrap(), "post /api/logout", Some(TOKEN), None);

        let (base, request) = serve_once("200 OK", r#"{"servers":[{"id":"A","name":"Альфа","rooms":[]}]}"#);
        let servers = my_servers(&base, TOKEN).unwrap();
        assert_eq!(
            servers,
            [ServerBrief {
                id: "A".into(),
                name: "Альфа".into()
            }]
        );
        assert_request(&request.recv().unwrap(), "get /api/my/servers", Some(TOKEN), None);

        let (base, request) = serve_once(
            "200 OK",
            r#"{"server":{"id":"A","name":"Альфа"},"rooms":[],"members":[]}"#,
        );
        let info = server_view(&base, TOKEN, "A").unwrap();
        assert_eq!(info.server.name, "Альфа");
        assert_request(&request.recv().unwrap(), "get /api/servers/a", Some(TOKEN), None);

        let (base, request) = serve_once("200 OK", r#"{"participants":[]}"#);
        room_participants(&base, TOKEN, "A", "default").unwrap();
        assert_request(
            &request.recv().unwrap(),
            "get /api/servers/a/rooms/default/participants",
            Some(TOKEN),
            None,
        );

        let (base, request) = serve_once(
            "200 OK",
            &format!(
                r#"{{"url":"wss://lk","token":"a.b.c","key":"{}"}}"#,
                B64.encode([9u8; 32])
            ),
        );
        let access = room_token(&base, TOKEN, "A", "default").unwrap();
        assert_eq!(access.key, [9; 32]);
        // Тела нет: имя и identity в `LiveKit` ставит сервис.
        assert_request(
            &request.recv().unwrap(),
            "post /api/servers/a/rooms/default/token",
            Some(TOKEN),
            None,
        );

        let (base, request) = serve_once("200 OK", "");
        leave_server(&base, TOKEN, "A").unwrap();
        assert_request(&request.recv().unwrap(), "delete /api/my/servers/a", Some(TOKEN), None);
    }

    #[test]
    fn refusals_over_the_wire_follow_the_status_and_body() {
        let (base, _) = serve_once("401 Unauthorized", r#"{"error":"unauthorized"}"#);
        assert_eq!(me(&base, TOKEN), Err(ApiError::Unauthorized));
        let (base, _) = serve_once("401 Unauthorized", r#"{"error":"unauthorized"}"#);
        assert_eq!(login(&base, "anna", "wrong"), Err(ApiError::BadCredentials));
        let (base, _) = serve_once("404 Not Found", r#"{"error":"unknown_server"}"#);
        assert_eq!(server_view(&base, TOKEN, "gone"), Err(ApiError::Forbidden));
        let (base, _) = serve_once("400 Bad Request", r#"{"error":"bad_request"}"#);
        assert_eq!(update_name(&base, TOKEN, "  "), Err(ApiError::Rejected));
        let (base, _) = serve_once(
            "503 Service Unavailable",
            r#"{"error":"room_unavailable","detail":"…"}"#,
        );
        assert_eq!(my_servers(&base, TOKEN), Err(ApiError::Unavailable));
        let (base, _) = serve_once("403 Forbidden", "not json");
        assert_eq!(
            room_participants(&base, TOKEN, "A", "default"),
            Err(ApiError::BadResponse),
            "отказ без кода ошибки — нечитаемый ответ"
        );
        let (base, _) = serve_once("200 OK", r#"{"url":"wss://lk","token":"a.b.c","key":"short"}"#);
        assert_eq!(room_token(&base, TOKEN, "A", "default"), Err(ApiError::BadResponse));
        // Порт закрыт: сервис не ответил.
        let base = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", listener.local_addr().unwrap())
        };
        assert_eq!(change_password(&base, TOKEN, "old", "new"), Err(ApiError::Unavailable));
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
