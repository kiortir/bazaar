//! Обе стороны получают привязку независимо от службы. В сигналах нет
//! произвольных вложений, открытых ключей или адреса службы.
mod description;
#[cfg(test)]
mod tests;

use crate::{
    Error, MAX_INTEGER, canonical, decode, digest,
    registration::{Keys, PublicKeys},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, Signer, VerifyingKey};
use serde::{Deserialize, Serialize};

pub const TTL_MS: u64 = 60_000;
pub const CANDIDATES: usize = 64;

#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Purpose {
    #[default]
    Processing,
    Original {
        grant_id: String,
        download_id: String,
    },
}

impl Purpose {
    #[must_use]
    pub fn processing(&self) -> bool {
        matches!(self, Self::Processing)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Download {
    Begin,
    Saved {
        download_id: String,
    },
    Cancel {
        download_id: String,
    },
    AllowSource {
        allowed: bool,
    },
    OfferSource {
        permission_id: String,
        wav_sha256: String,
        input_hash: String,
    },
    WithdrawSource {
        permission_id: String,
    },
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde передаёт поле по ссылке в skip_serializing_if"
)]
fn zero(n: &u64) -> bool {
    *n == 0
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Request {
    #[serde(default, skip_serializing_if = "Purpose::processing")]
    pub purpose: Purpose,
    pub meeting_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub job_id: String,
    #[serde(default, skip_serializing_if = "zero")]
    pub fence: u64,
    #[serde(default, skip_serializing_if = "zero")]
    pub revision: u64,
    pub input_hash: String,
    pub source_device_id: String,
    pub target_device_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Open,
    Send { transfer_id: String, body_sha256: String },
    Read { transfer_id: String, after_seq: u8 },
    Close { transfer_id: String },
}

impl Operation {
    #[must_use]
    pub fn route(&self, request: &Request) -> (&'static str, String) {
        match self {
            Self::Open => ("POST", format!("/api/v1/meetings/{}/transfers", request.meeting_id)),
            Self::Send { transfer_id, .. } => ("POST", format!("/api/v1/transfers/{transfer_id}/signals")),
            Self::Read { transfer_id, after_seq } => (
                "GET",
                format!("/api/v1/transfers/{transfer_id}/signals?after_seq={after_seq}"),
            ),
            Self::Close { transfer_id } => ("DELETE", format!("/api/v1/transfers/{transfer_id}/signals")),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub binding: Binding,
    pub remaining_ms: u64,
    pub sequence: u8,
    pub signal: Option<Signal>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Party {
    pub account_id: String,
    pub keys: PublicKeys,
}

/// Неизменяемые поля разрешения передачи комплекта. Новый обмен ICE
/// требует другого вызова и новой пары описаний.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    #[serde(default, skip_serializing_if = "Purpose::processing")]
    pub purpose: Purpose,
    pub service: String,
    pub server_id: String,
    pub meeting_id: String,
    pub transfer_id: String,
    pub challenge: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub job_id: String,
    #[serde(default, skip_serializing_if = "zero")]
    pub revision: u64,
    #[serde(default, skip_serializing_if = "zero")]
    pub fence: u64,
    pub input_hash: String,
    pub recording_id: String,
    pub duration_ms: u64,
    pub bytes: u64,
    pub tracks: u32,
    pub source: Party,
    pub target: Party,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Source,
    Target,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Description {
    pub sdp: String,
    pub candidates: Vec<String>,
}

/// Адреса не попадают в сообщения об ошибках или отладочный вывод.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signal {
    pub side: Side,
    pub description: Description,
    pub signature: String,
}

fn id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl Binding {
    /// Смена прямого соединения обновляет вызов и идентификатор передачи.
    /// Все остальные поля назначения и оба ключа должны совпасть.
    #[must_use]
    pub fn same_attempt(&self, other: &Self) -> bool {
        let mut refreshed = self.clone();
        refreshed.challenge.clone_from(&other.challenge);
        refreshed.transfer_id.clone_from(&other.transfer_id);
        refreshed == *other
    }

    fn inventory(&self, description: &[u8]) -> Result<Vec<u8>, Error> {
        self.validate()?;
        if !self.purpose.processing() {
            return canonical(&("kiotalk/transfer/wav/v1", self, digest(description)));
        }
        if digest(description) != self.input_hash {
            return Err(Error::Invalid);
        }
        canonical(&("kiotalk/transfer/manifest/v1", self))
    }

    /// Подпись включает хеш канонического описания со всеми хешами блоков.
    /// # Errors
    /// Другой источник или несоответствие зарегистрированному комплекту.
    pub fn sign_inventory(&self, keys: &Keys, description: &[u8]) -> Result<[u8; 64], Error> {
        if keys.public() != self.source.keys {
            return Err(Error::Invalid);
        }
        Ok(keys.signing().sign(&self.inventory(description)?).to_bytes())
    }

    /// # Errors
    /// Изменилось содержимое, назначение или подпись отправителя.
    pub fn verify_inventory(&self, description: &[u8], signature: &[u8; 64]) -> Result<(), Error> {
        let key = VerifyingKey::from_bytes(&decode(&self.source.keys.signing_key)?).map_err(|_| Error::Invalid)?;
        key.verify_strict(&self.inventory(description)?, &Signature::from_bytes(signature))
            .map_err(|_| Error::Invalid)
    }

    /// # Errors
    /// Некорректные ключи, неточное назначение или попытка соединения с собой.
    pub fn validate(&self) -> Result<(), Error> {
        let valid_purpose = match &self.purpose {
            Purpose::Processing => {
                id(&self.job_id)
                    && (1..=MAX_INTEGER).contains(&self.revision)
                    && (1..=MAX_INTEGER).contains(&self.fence)
            }
            Purpose::Original { grant_id, download_id } => {
                hash(grant_id)
                    && hash(download_id)
                    && self.job_id.is_empty()
                    && self.revision == 0
                    && self.fence == 0
                    && self.source.account_id != self.target.account_id
            }
        };
        if self.service.is_empty()
            || self.service.len() > 2048
            || self.service.chars().any(char::is_control)
            || ![
                &self.server_id,
                &self.meeting_id,
                &self.transfer_id,
                &self.recording_id,
                &self.source.account_id,
                &self.target.account_id,
            ]
            .into_iter()
            .all(|s| id(s))
            || !hash(&self.challenge)
            || !hash(&self.input_hash)
            || self.tracks == 0
            || !(1..=MAX_INTEGER).contains(&self.duration_ms)
            || !(42 * u64::from(self.tracks)..=MAX_INTEGER).contains(&self.bytes)
            || !valid_purpose
            || self.source.keys.signing_key == self.target.keys.signing_key
        {
            return Err(Error::Invalid);
        }
        for party in [&self.source, &self.target] {
            party.keys.checked(&self.service, &party.account_id)?;
        }
        Ok(())
    }

    fn party(&self, which: Side) -> &Party {
        match which {
            Side::Source => &self.source,
            Side::Target => &self.target,
        }
    }

    fn bytes(&self, side: Side, desc: &Description, offer: Option<&Signal>) -> Result<Vec<u8>, Error> {
        self.validate()?;
        desc.validate(side)?;
        let previous = match (side, offer) {
            (Side::Source, None) => None,
            (Side::Target, Some(signal)) => {
                self.verify(Side::Source, signal, None)?;
                Some(digest(&canonical(signal)?))
            }
            _ => return Err(Error::Invalid),
        };
        canonical(&("kiotalk/transfer/input/v1", self, side, desc, previous))
    }

    /// Ответ подписывается вместе с хешем проверенного предложения.
    /// # Errors
    /// Неверная сторона, ключ, параметры канала или исходное предложение.
    pub fn sign(
        &self,
        keys: &Keys,
        side: Side,
        description: Description,
        offer: Option<&Signal>,
    ) -> Result<Signal, Error> {
        if keys.public() != self.party(side).keys {
            return Err(Error::Invalid);
        }
        let bytes = self.bytes(side, &description, offer)?;
        let signature = STANDARD.encode(keys.signing().sign(&bytes).to_bytes());
        Ok(Signal {
            side,
            description,
            signature,
        })
    }

    /// # Errors
    /// Подмена устройства, канала, попытки, вызова или отпечатка DTLS.
    pub fn verify(&self, expected: Side, signal: &Signal, offer: Option<&Signal>) -> Result<(), Error> {
        if signal.side != expected {
            return Err(Error::Invalid);
        }
        let input = self.bytes(expected, &signal.description, offer)?;
        let key =
            VerifyingKey::from_bytes(&decode(&self.party(expected).keys.signing_key)?).map_err(|_| Error::Invalid)?;
        let signature = Signature::from_bytes(&decode(&signal.signature)?);
        key.verify_strict(&input, &signature).map_err(|_| Error::Invalid)
    }
}
