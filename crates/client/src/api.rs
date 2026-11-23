use kiotalk_core::invite::Invite;
use serde::Serialize;

#[derive(Serialize)]
struct TokenRequest<'a> {
    room: &'a str,
    exp: u64,
    sig: &'a str,
    name: &'a str,
}

#[derive(serde::Deserialize)]
pub struct Fetched {
    pub url: String,
    pub token: String,
}

/// Меняет ссылку на токен LiveKit. Ключ шифрования в запрос не попадает.
pub fn fetch_token(service_base: &str, invite: &Invite, name: &str) -> Result<Fetched, String> {
    let request = TokenRequest {
        room: &invite.room,
        exp: invite.expires_at,
        sig: &invite.sig_b64(),
        name,
    };
    let body = serde_json::to_value(request).map_err(|error| error.to_string())?;
    let response = ureq::post(&format!("{service_base}/api/token"))
        .timeout(std::time::Duration::from_secs(10))
        .send_json(body);
    match response {
        Ok(response) => response
            .into_json::<Fetched>()
            .map_err(|error| format!("сервис вернул нечитаемый ответ: {error}")),
        Err(ureq::Error::Status(403, _)) => Err("Ссылка устарела или неверна".to_string()),
        Err(ureq::Error::Status(code, _)) => Err(format!("сервис вернул код {code}")),
        Err(error) => Err(format!("сервис ссылок недоступен: {error}")),
    }
}
