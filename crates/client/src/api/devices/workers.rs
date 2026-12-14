//! Чтение своих назначений и минимального предупреждения для комнаты.
use super::{ApiError, Client, Error, TIMEOUT, authorized, decode, supported};
use kiotalk_publication::worker::{Notice, Offer};
use serde::Deserialize;

#[derive(Deserialize)]
struct Page {
    items: Vec<Offer>,
    next_cursor: Option<String>,
}

impl Client<'_> {
    pub(super) fn offers(&self, device: &str) -> Result<Vec<Offer>, Error> {
        let mut cursor = String::new();
        let mut offers = Vec::new();
        loop {
            let path = format!("/api/v1/devices/{device}/workers");
            let page: Page = decode(self.request("GET", &path)?.query("cursor", &cursor).call())?;
            let empty = page.items.is_empty();
            for item in page.items {
                if !valid_id(&item.server_id) || item.server_id <= cursor || item.generation == 0 {
                    return Err(Error::Api(ApiError::BadResponse));
                }
                cursor.clone_from(&item.server_id);
                offers.push(item);
            }
            let Some(next) = page.next_cursor else {
                return Ok(offers);
            };
            if empty || next != cursor {
                return Err(Error::Api(ApiError::BadResponse));
            }
        }
    }
}

pub(super) fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Список для предупреждения в комнате. Отдельный запрос без открытия ключей.
/// # Errors
/// Небезопасный адрес, сбой связи или отказ службы.
pub fn notice(base: &str, token: &str, server: &str, room: &str) -> Result<Notice, Error> {
    let base = base.trim_end_matches('/');
    if !supported(base) || !valid_id(server) || !valid_id(room) {
        return Err(Error::Api(ApiError::Rejected));
    }
    let agent = ureq::AgentBuilder::new().timeout(TIMEOUT).redirects(0).build();
    let req = agent
        .get(&format!("{base}/api/v1/servers/{server}/workers"))
        .query("view", "notice")
        .query("room_id", room);
    decode(authorized(req, token).call())
}
