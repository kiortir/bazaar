use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    pub room: String,
    pub expires_at: u64,
    pub sig: [u8; 32],
    pub key: Option<[u8; 32]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InviteError {
    NotInvite,
    MissingField(&'static str),
    InvalidField(&'static str),
    InvalidSignature,
    Expired,
    MissingKey,
}

impl std::fmt::Display for InviteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotInvite => f.write_str("это не ссылка на встречу"),
            Self::MissingField(name) => write!(f, "в ссылке нет поля {name}"),
            Self::InvalidField(name) => write!(f, "поле {name} в ссылке испорчено"),
            Self::InvalidSignature => f.write_str("подпись ссылки неверна"),
            Self::Expired => f.write_str("ссылка устарела"),
            Self::MissingKey => f.write_str("в ссылке нет ключа шифрования"),
        }
    }
}

fn signing_input(room: &str, expires_at: u64) -> Vec<u8> {
    format!("{room}|{expires_at}").into_bytes()
}

fn sign(room: &str, expires_at: u64, link_secret: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(link_secret).expect("HMAC принимает ключ любой длины");
    mac.update(&signing_input(room, expires_at));
    let mut sig = [0u8; 32];
    sig.copy_from_slice(&mac.finalize().into_bytes());
    sig
}

/// Проверяет подпись за постоянное время: по длительности проверки нельзя восстановить подпись.
fn signature_is_valid(room: &str, expires_at: u64, sig: &[u8; 32], link_secret: &[u8]) -> bool {
    let mut mac = HmacSha256::new_from_slice(link_secret).expect("HMAC принимает ключ любой длины");
    mac.update(&signing_input(room, expires_at));
    mac.verify_slice(sig).is_ok()
}

fn decode32(value: &str) -> Option<[u8; 32]> {
    let bytes = B64.decode(value).ok()?;
    let mut out = [0u8; 32];
    if bytes.len() != out.len() {
        return None;
    }
    out.copy_from_slice(&bytes);
    Some(out)
}

impl Invite {
    /// Создаёт ссылку с ключом шифрования: так делает создатель встречи.
    pub fn create(room: &str, expires_at: u64, key: [u8; 32], link_secret: &[u8]) -> Self {
        Self { room: room.to_string(), expires_at, sig: sign(room, expires_at, link_secret), key: Some(key) }
    }

    /// Собирает ссылку без ключа: так делает сервис токенов, которому ключ не передают.
    pub fn from_parts(room: &str, expires_at: u64, sig: &str) -> Result<Self, InviteError> {
        if room.is_empty() {
            return Err(InviteError::MissingField("r"));
        }
        let sig = decode32(sig).ok_or(InviteError::InvalidField("s"))?;
        Ok(Self { room: room.to_string(), expires_at, sig, key: None })
    }

    pub fn verify(&self, link_secret: &[u8], now: u64) -> Result<(), InviteError> {
        if !signature_is_valid(&self.room, self.expires_at, &self.sig, link_secret) {
            return Err(InviteError::InvalidSignature);
        }
        if now >= self.expires_at {
            return Err(InviteError::Expired);
        }
        Ok(())
    }

    pub fn key(&self) -> Result<[u8; 32], InviteError> {
        self.key.ok_or(InviteError::MissingKey)
    }

    pub fn sig_b64(&self) -> String {
        B64.encode(self.sig)
    }

    pub fn to_url(&self, service_base: &str) -> Result<String, InviteError> {
        let key = self.key()?;
        Ok(format!(
            "{}/j#r={}&e={}&s={}&k={}",
            service_base.trim_end_matches('/'),
            self.room,
            self.expires_at,
            self.sig_b64(),
            B64.encode(key),
        ))
    }
}

/// Разбирает полную ссылку с ключом. Так делает клиент.
pub fn parse(url: &str) -> Result<Invite, InviteError> {
    let (before_hash, fragment) = url.trim().split_once('#').ok_or(InviteError::NotInvite)?;
    if !before_hash.ends_with("/j") {
        return Err(InviteError::NotInvite);
    }

    let mut room = None;
    let mut expires_at = None;
    let mut sig: Option<[u8; 32]> = None;
    let mut key: Option<[u8; 32]> = None;
    for pair in fragment.split('&') {
        let (name, value) = pair.split_once('=').ok_or(InviteError::NotInvite)?;
        match name {
            "r" => room = Some(value),
            "e" => expires_at = Some(value.parse::<u64>().map_err(|_| InviteError::InvalidField("e"))?),
            "s" => sig = Some(decode32(value).ok_or(InviteError::InvalidField("s"))?),
            "k" => key = Some(decode32(value).ok_or(InviteError::InvalidField("k"))?),
            _ => {}
        }
    }

    let room = room.filter(|value| !value.is_empty()).ok_or(InviteError::MissingField("r"))?.to_string();
    let expires_at = expires_at.ok_or(InviteError::MissingField("e"))?;
    let sig = sig.ok_or(InviteError::MissingField("s"))?;
    let key = key.ok_or(InviteError::MissingField("k"))?;
    Ok(Invite { room, expires_at, sig, key: Some(key) })
}

/// Адрес сервиса ссылок: схема и хвост до первого `/`, `#` или `?`.
pub fn service_base(url: &str) -> Option<String> {
    let (scheme, rest) = url.trim().split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.split(['/', '#', '?']).next().filter(|value| !value.is_empty())?;
    Some(format!("{scheme}://{authority}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &[u8] = b"link-secret-for-tests";

    fn key(n: u8) -> [u8; 32] {
        [n; 32]
    }

    #[test]
    fn create_then_verify_ok() {
        let invite = Invite::create("room1", 1_000, key(7), SECRET);
        assert_eq!(invite.verify(SECRET, 999), Ok(()));
    }

    #[test]
    fn verify_rejects_tampered_room() {
        let mut invite = Invite::create("room1", 1_000, key(7), SECRET);
        invite.room = "room2".to_string();
        assert_eq!(invite.verify(SECRET, 999), Err(InviteError::InvalidSignature));
    }

    #[test]
    fn verify_rejects_expired() {
        let invite = Invite::create("room1", 1_000, key(7), SECRET);
        assert_eq!(invite.verify(SECRET, 1_000), Err(InviteError::Expired));
    }

    #[test]
    fn url_round_trip_preserves_fields() {
        let invite = Invite::create("room1", 1_000, key(7), SECRET);
        let url = invite.to_url("https://voice.example.com").unwrap();
        let parsed = parse(&url).unwrap();
        assert_eq!(parsed.room, "room1");
        assert_eq!(parsed.expires_at, 1_000);
        assert_eq!(parsed.sig, invite.sig);
        assert_eq!(parsed.key(), Ok(key(7)));
        assert_eq!(service_base(&url).as_deref(), Some("https://voice.example.com"));
    }

    #[test]
    fn parse_requires_all_four_fields() {
        let url = Invite::create("room1", 1_000, key(7), SECRET).to_url("https://x.example").unwrap();
        for field in ["r", "e", "s", "k"] {
            let cut = url.replace(&format!("{field}="), "z=");
            assert_eq!(parse(&cut), Err(InviteError::MissingField(field)), "поле {field}");
        }
    }

    #[test]
    fn parse_rejects_foreign_url() {
        assert_eq!(parse("https://x.example/other#r=1"), Err(InviteError::NotInvite));
        assert_eq!(parse("не ссылка"), Err(InviteError::NotInvite));
    }

    #[test]
    fn from_parts_has_no_key() {
        let invite = Invite::create("room1", 1_000, key(7), SECRET);
        let parts = Invite::from_parts("room1", 1_000, &invite.sig_b64()).unwrap();
        assert_eq!(parts.verify(SECRET, 0), Ok(()));
        assert_eq!(parts.key(), Err(InviteError::MissingKey));
    }
}
