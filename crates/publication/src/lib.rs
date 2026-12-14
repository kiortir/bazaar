//! Адресная выдача расшифровок и добавление конверта после публикации.
//! Состав и назначение поступают из доверенного состояния встречи.
//! В самой публикации нет ни прав доступа, ни доверенных открытых ключей.

mod crypto;
pub mod history;
pub mod job;
pub mod meeting;
pub mod registration;
mod roster;
#[cfg(test)]
mod tests;
pub mod transfer;
pub mod worker;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use kiotalk_core::transcript::Transcript;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use crypto::Device;
pub use roster::{PublicDevice, Roster};

const MAX_INTEGER: u64 = (1 << 53) - 1;
const MAX_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("Публикация недоступна")]
    Unavailable,
    #[error("Ожидается ключ участника")]
    KeyPending,
    #[error("Изменился список получателей")]
    RecipientsChanged,
    #[error("Не пройдена проверка публикации")]
    Invalid,
}

fn valid(id: &str) -> bool {
    !id.trim().is_empty() && id.chars().count() <= 256 && !id.chars().any(char::is_control)
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn decode<const N: usize>(encoded: &str) -> Result<[u8; N], Error> {
    if encoded.len() != N.div_ceil(3) * 4 {
        return Err(Error::Invalid);
    }
    STANDARD
        .decode(encoded)
        .map_err(|_| Error::Invalid)?
        .try_into()
        .map_err(|_| Error::Invalid)
}

fn canonical(value: &impl Serialize) -> Result<Vec<u8>, Error> {
    serde_json_canonicalizer::to_vec(value).map_err(|_| Error::Invalid)
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub format_version: u32,
    pub meeting_id: String,
    pub revision: u64,
    pub input_hash: String,
    pub job_id: String,
    pub fence: u64,
    pub device_id: String,
    pub server_id: String,
    pub recording_id: String,
    pub performer_id: String,
    pub signing_key_id: String,
    pub roster_version: u64,
}

/// Ожидаемая попытка и ключ исполнителя, закреплённый при назначении.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assignment {
    pub header: Header,
    pub performer: PublicDevice,
    pub author_id: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipients {
    pub assignment: Assignment,
    pub roster: Roster,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recent {
    pub meeting_id: String,
    pub server_id: String,
    pub server: String,
    pub room: String,
    pub started_utc: String,
    pub revision: u32,
    pub digest: String,
    pub has_key: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delivery {
    pub assignment: Assignment,
    pub publication: Publication,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub meeting_id: String,
    pub revision: u64,
    pub published_at_ms: i64,
    pub digest: String,
}

impl Assignment {
    fn validate(&self) -> Result<(), Error> {
        let h = &self.header;
        let signer = &self.performer;
        if h.format_version != 1
            || ![
                &h.meeting_id,
                &h.job_id,
                &h.device_id,
                &h.server_id,
                &h.recording_id,
                &h.performer_id,
                &h.signing_key_id,
                &self.author_id,
            ]
            .iter()
            .all(|v| valid(v))
            || ![h.revision, h.fence, h.roster_version]
                .iter()
                .all(|v| (1..=MAX_INTEGER).contains(v))
            || h.input_hash.len() != 64
            || !h
                .input_hash
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || signer.server_id != h.server_id
            || signer.account_id != h.performer_id
            || signer.device_id != h.device_id
            || signer.signing_key_id() != h.signing_key_id
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    fn validate_body(&self, text: &Transcript) -> Result<(), Error> {
        text.validate().map_err(|_| Error::Invalid)?;
        let rev = &text.revision;
        let h = &self.header;
        if rev.server_id != h.server_id
            || rev.meeting_id != h.meeting_id
            || rev.revision != h.revision
            || rev.input_hash != h.input_hash
            || rev.performer_id != h.performer_id
            || rev.author_id != self.author_id
            || text.recording_id != h.recording_id
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub account_id: String,
    pub device_id: String,
    pub key_id: String,
    pub sender_key_id: String,
    pub header_hash: String,
    pub sealed_key: String,
    pub signature: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Publication {
    pub header: Header,
    pub nonce: String,
    pub ciphertext: String,
    pub digest: String,
    pub signature: String,
    pub boxes: Vec<Envelope>,
}

impl Publication {
    /// Добавляет только недостающий конверт к уже принятой версии. Ключ
    /// отправителя и состав берутся из доверенной записи службы.
    ///
    /// # Errors
    /// Отправитель не получал ключ, доступ утрачен, подмена привязки или
    /// попытка заменить уже выданный конверт.
    pub fn add_envelope(
        &mut self,
        expected: &Assignment,
        current: &Roster,
        sender: &PublicDevice,
        receiver: &PublicDevice,
        envelope: Envelope,
    ) -> Result<(), Error> {
        self.verify_result(expected)?;
        current.check_reissue(&self.header, sender, receiver)?;
        if !self.boxes.iter().any(|b| {
            b.account_id == sender.account_id && b.device_id == sender.device_id && b.key_id == sender.key_id()
        }) {
            return Err(Error::KeyPending);
        }
        envelope.verify(&self.header, receiver, sender)?;
        if let Some(prior) = self
            .boxes
            .iter()
            .find(|b| b.key_id == envelope.key_id || b.device_id == envelope.device_id)
        {
            return if prior.signature == envelope.signature {
                Ok(())
            } else {
                Err(Error::RecipientsChanged)
            };
        }
        self.boxes.push(envelope);
        Ok(())
    }

    /// Проверка на стороне службы до сохранения. Не требует секретных ключей.
    ///
    /// # Errors
    /// Подмена попытки, подписи или состава получателей.
    pub fn verify(&self, assignment: &Assignment, roster: &Roster) -> Result<(), Error> {
        let recipients = roster.recipients(assignment)?;
        if self.boxes.len() != recipients.len() {
            return Err(Error::RecipientsChanged);
        }
        self.verify_result(assignment)?;
        let mut pending = recipients;
        for envelope in &self.boxes {
            let receiver = pending.remove(&envelope.device_id).ok_or(Error::RecipientsChanged)?;
            envelope.verify(&self.header, receiver, &assignment.performer)?;
        }
        Ok(())
    }

    /// Выдаёт только один конверт текущему устройству. Служба должна брать
    /// аккаунт и устройство из проверенной сессии.
    ///
    /// # Errors
    /// Устройство больше не имеет доступа либо ещё ждёт конверт.
    pub fn for_device(&self, current: &Roster, receiver: &PublicDevice) -> Result<Self, Error> {
        if !current.allows(&self.header, receiver) {
            return Err(Error::Unavailable);
        }
        let envelope = self
            .boxes
            .iter()
            .find(|e| {
                e.account_id == receiver.account_id
                    && e.device_id == receiver.device_id
                    && e.key_id == receiver.key_id()
            })
            .ok_or(Error::KeyPending)?;
        Ok(Self {
            header: self.header.clone(),
            nonce: self.nonce.clone(),
            ciphertext: self.ciphertext.clone(),
            digest: self.digest.clone(),
            signature: self.signature.clone(),
            boxes: vec![envelope.clone()],
        })
    }
}
