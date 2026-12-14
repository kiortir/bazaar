//! Курсор относится только к этой базе, паре аккаунт/устройство и виду выдачи.
//! Даже корректный курсор не заменяет проверку прав.
use super::{Connection, Failure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

#[derive(Serialize, Deserialize)]
pub(super) enum Position {
    Events(i64),
    Page { at: i64, id: String, watermark: i64 },
}

pub(super) struct Clock {
    pub high: i64,
    floor: i64,
    mac: Hmac<Sha256>,
}

impl Clock {
    pub fn load(db: &Connection, user: &str, device: &str) -> Result<Self, Failure> {
        let (key, floor, high) = db.query_row(
            "SELECT secret,floor,MAX(floor,COALESCE((SELECT MAX(sequence) FROM changes),0))
            FROM history_clock WHERE id=1",
            [],
            |r| Ok((r.get::<_, [u8; 32]>(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let mut mac = Hmac::<Sha256>::new_from_slice(&key).map_err(|_| Failure::Storage)?;
        mac.update(b"kiotalk/history/v1");
        mac.update(&serde_json::to_vec(&(user, device)).map_err(|_| Failure::Storage)?);
        Ok(Self { high, floor, mac })
    }
    pub fn encode(&self, pos: &Position) -> Result<String, Failure> {
        let mut bytes = serde_json::to_vec(pos).map_err(|_| Failure::Storage)?;
        let mut mac = self.mac.clone();
        mac.update(&bytes);
        bytes.extend(mac.finalize().into_bytes());
        Ok(URL_SAFE_NO_PAD.encode(bytes))
    }
    pub fn decode(&self, token: &str) -> Result<Position, Failure> {
        let bytes = URL_SAFE_NO_PAD.decode(token).map_err(|_| Failure::CursorExpired)?;
        let (data, sig) = bytes.split_at(bytes.len().checked_sub(32).ok_or(Failure::CursorExpired)?);
        let mut mac = self.mac.clone();
        mac.update(data);
        mac.verify_slice(sig).map_err(|_| Failure::CursorExpired)?;
        let position = serde_json::from_slice(data).map_err(|_| Failure::CursorExpired)?;
        let watermark = match position {
            Position::Events(after) => after,
            Position::Page { watermark, .. } => watermark,
        };
        if !(self.floor..=self.high).contains(&watermark) {
            return Err(Failure::CursorExpired);
        }
        Ok(position)
    }
}
