//! Общий протокол привязки устройства. Секретные данные не реализуют Debug или Serialize.
//! Контекст подписи восстанавливается на службе из сессии и одноразового вызова.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use crypto_box::SecretKey;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::{Device, Error, PublicDevice, canonical, decode, digest, valid};

pub const LIFETIME_MS: u64 = 120_000;

/// Секрет текущего пользователя. Первые 32 байта для подписи, вторые для получения конвертов.
pub struct Keys(Zeroizing<[u8; 64]>);

impl Keys {
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = Zeroizing::new([0; 64]);
        OsRng.fill_bytes(bytes.as_mut());
        Self(bytes)
    }

    /// Читает только результат расшифровки защищённого локального хранилища.
    ///
    /// # Errors
    /// Неверная длина или повреждённый ключ.
    pub fn restore(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() != 64 || bytes[..32] == bytes[32..] {
            return Err(Error::Invalid);
        }
        let mut secret = Zeroizing::new([0; 64]);
        secret.copy_from_slice(bytes);
        Ok(Self(secret))
    }

    #[must_use]
    pub fn for_local_protection(&self) -> &[u8] {
        self.0.as_slice()
    }

    pub(super) fn signing(&self) -> SigningKey {
        let (seed, _) = self.0.split_at(32);
        let mut key = Zeroizing::new([0; 32]);
        key.copy_from_slice(seed);
        SigningKey::from_bytes(&key)
    }

    fn encryption(&self) -> SecretKey {
        let mut key = Zeroizing::new([0; 32]);
        key.copy_from_slice(&self.0[32..]);
        SecretKey::from(*key)
    }

    #[must_use]
    pub fn public(&self) -> PublicKeys {
        PublicKeys {
            signing_key: STANDARD.encode(self.signing().verifying_key().as_bytes()),
            encryption_key: STANDARD.encode(self.encryption().public_key().as_bytes()),
        }
    }

    /// Создаёт экземпляр для публикации в конкретной команде.
    #[must_use]
    pub fn for_team(&self, server_id: String, account_id: String) -> Device {
        Device::from_keys(
            server_id,
            account_id,
            self.public().device_id(),
            self.signing(),
            self.encryption(),
        )
    }

    /// # Errors
    /// Несовпадение профиля службы либо подмена собственных ключей при регистрации.
    pub fn sign(&self, service: &str, account: &str, challenge: Challenge, command: Command) -> Result<Signed, Error> {
        let keys = self.public();
        if service != challenge.service_url
            || account != challenge.account_id
            || matches!(&command,Command::Register{keys:other} if other!=&keys)
        {
            return Err(Error::Invalid);
        }
        let mut request = Signed {
            device_id: keys.device_id(),
            challenge,
            command,
            signature: String::new(),
        };
        request.signature = STANDARD.encode(self.signing().sign(&request.message()?).to_bytes());
        Ok(request)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PublicKeys {
    pub signing_key: String,
    pub encryption_key: String,
}

impl PublicKeys {
    /// # Errors
    /// Неизвестный формат, слабый ключ либо один ключ для разных назначений.
    pub fn checked(&self, service: &str, account: &str) -> Result<PublicDevice, Error> {
        let signing = decode(&self.signing_key)?;
        let encryption = decode(&self.encryption_key)?;
        if signing == encryption {
            return Err(Error::Invalid);
        }
        let device = PublicDevice {
            server_id: service.into(),
            account_id: account.into(),
            device_id: self.device_id(),
            signing,
            encryption,
        };
        device.validate()?;
        Ok(device)
    }

    fn hash(&self) -> [u8; 32] {
        Sha256::new()
            .chain_update(b"kiotalk/device/v1")
            .chain_update(self.signing_key.as_bytes())
            .chain_update([0])
            .chain_update(self.encryption_key.as_bytes())
            .finalize()
            .into()
    }

    #[must_use]
    pub fn fingerprint(&self) -> String {
        self.hash().iter().fold(String::with_capacity(64), |mut s, b| {
            use std::fmt::Write as _;
            let _ = write!(s, "{b:02x}");
            s
        })
    }

    #[must_use]
    pub fn device_id(&self) -> String {
        self.fingerprint()[..32].to_owned()
    }

    #[must_use]
    pub fn code(&self) -> String {
        let [a, b, c, d, ..] = self.hash();
        format!("{:06}", u32::from_be_bytes([a, b, c, d]) % 1_000_000)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Challenge {
    pub id: String,
    pub service_url: String,
    pub account_id: String,
    pub issued_at_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Transfer {
        request: Box<crate::transfer::Request>,
        operation: crate::transfer::Operation,
    },
    Consent(crate::worker::Consent),
    Start(crate::meeting::Start),
    Finish(crate::meeting::Finish),
    Input(crate::meeting::Input),
    Retry(crate::meeting::Retry),
    Restore(crate::meeting::Finish),
    Source(crate::meeting::Source),
    AudioGrant(crate::meeting::AudioGrant),
    Downloads,
    Download {
        meeting_id: String,
        grant_id: String,
        operation: crate::transfer::Download,
    },
    AudioGrants {
        meeting_id: String,
    },
    Presence(crate::job::Presence),
    Claim(crate::job::Claim),
    Heartbeat(crate::job::Heartbeat),
    Release(crate::job::Release),
    Recent,
    History {
        cursor: Option<String>,
        limit: u32,
    },
    Changes {
        cursor: String,
    },
    Detail {
        meeting_id: String,
    },
    ReadVersion {
        meeting_id: String,
        revision: u32,
    },
    Recipients {
        job_id: String,
        fence: i64,
    },
    Publish {
        job_id: String,
        command_id: String,
        body_sha256: String,
    },
    Register {
        keys: PublicKeys,
    },
    Approve {
        target: String,
        fingerprint: String,
        version: u64,
    },
    Revoke {
        target: String,
        version: u64,
    },
}

impl Command {
    #[must_use]
    pub fn route(&self) -> (&'static str, String) {
        match self {
            Self::Transfer { request, operation } => operation.route(request),
            Self::Downloads => ("GET", "/api/v1/downloads".into()),
            Self::Download {
                meeting_id, grant_id, ..
            } => ("POST", format!("/api/v1/meetings/{meeting_id}/downloads/{grant_id}")),
            Self::AudioGrant(access) => (
                if access.original.is_some() { "PUT" } else { "DELETE" },
                format!(
                    "/api/v1/meetings/{}/audio-grants/{}",
                    access.meeting_id, access.account_id
                ),
            ),
            Self::AudioGrants { meeting_id } => ("GET", format!("/api/v1/meetings/{meeting_id}/audio-grants")),
            Self::Consent(c) => (
                if c.decision == crate::worker::Decision::Withdraw {
                    "DELETE"
                } else {
                    "PUT"
                },
                format!("/api/v1/servers/{}/workers/me/devices/{}", c.server_id, c.device_id),
            ),
            Self::Start(start) => ("POST", format!("/api/v1/servers/{}/meetings", start.server_id)),
            Self::Finish(finish) => ("POST", format!("/api/v1/meetings/{}/finish", finish.meeting_id)),
            Self::Restore(finish) => ("POST", format!("/api/v1/meetings/{}/retry", finish.meeting_id)),
            Self::Input(input) => ("PUT", format!("/api/v1/meetings/{}/input", input.meeting_id)),
            Self::Retry(r) => ("POST", format!("/api/v1/meetings/{}/retry", r.meeting_id)),
            Self::Presence(p) => ("PUT", format!("/api/v1/presence/{}", p.device_id)),
            Self::Claim(c) => ("POST", format!("/api/v1/jobs/{}/claim", c.job_id)),
            Self::Heartbeat(h) => ("POST", format!("/api/v1/jobs/{}/heartbeat", h.job_id)),
            Self::Release(r) => ("POST", format!("/api/v1/jobs/{}/release", r.job_id)),
            Self::Recipients { job_id, .. } => ("GET", format!("/api/v1/jobs/{job_id}/recipients")),
            Self::Recent => ("GET", "/api/v1/meetings".into()),
            Self::History { cursor, limit } => (
                "GET",
                format!(
                    "/api/v1/meetings?limit={limit}{}",
                    cursor.as_ref().map(|v| format!("&cursor={v}")).unwrap_or_default()
                ),
            ),
            Self::Changes { cursor } => ("GET", format!("/api/v1/changes?cursor={cursor}")),
            Self::Detail { meeting_id } => ("GET", format!("/api/v1/meetings/{meeting_id}")),
            Self::ReadVersion { meeting_id, revision } => {
                ("GET", format!("/api/v1/meetings/{meeting_id}/versions/{revision}"))
            }
            Self::Publish { job_id, .. } => ("PUT", format!("/api/v1/jobs/{job_id}/result")),
            Self::Source(source) => (
                if source.available { "PUT" } else { "DELETE" },
                format!("/api/v1/meetings/{}/sources/{}", source.meeting_id, source.device_id),
            ),
            Self::Register { .. } => ("POST", "/api/v1/devices".into()),
            Self::Approve { target, .. } => ("POST", format!("/api/v1/devices/{target}/approve")),
            Self::Revoke { target, .. } => ("DELETE", format!("/api/v1/devices/{target}")),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signed {
    pub device_id: String,
    pub challenge: Challenge,
    pub command: Command,
    pub signature: String,
}

impl Signed {
    fn message(&self) -> Result<Vec<u8>, Error> {
        let (method, path) = self.command.route();
        let mut bytes = b"kiotalk/device-command/v1".to_vec();
        bytes.extend(canonical(&json!({
            "service_url": self.challenge.service_url, "account_id": self.challenge.account_id,
            "device_id": self.device_id,"method":method,"path":path,"challenge_id":self.challenge.id,
            "issued_at_ms":self.challenge.issued_at_ms,"body_hash": digest(&canonical(&self.command)?)
        }))?);
        Ok(bytes)
    }

    /// Вызывающий код дополнительно проверяет одноразовость, сессию и права подписанта.
    ///
    /// # Errors
    /// Неверный подписант, подпись, адрес, время или содержимое запроса.
    pub fn verify(&self, keys: &PublicKeys, service: &str, account: &str, now_ms: u64) -> Result<(), Error> {
        let c = &self.challenge;
        if !valid(&c.id)
            || c.service_url != service
            || c.account_id != account
            || now_ms.checked_sub(c.issued_at_ms).is_none_or(|age| age >= LIFETIME_MS)
            || self.device_id != keys.device_id()
            || matches!(&self.command,Command::Register{keys:other} if other!=keys)
        {
            return Err(Error::Invalid);
        }
        let signer = keys.checked(service, account)?;
        let key = VerifyingKey::from_bytes(&signer.signing).map_err(|_| Error::Invalid)?;
        key.verify_strict(&self.message()?, &Signature::from_bytes(&decode(&self.signature)?))
            .map_err(|_| Error::Invalid)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Active,
    Revoked,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Registered {
    pub device_id: String,
    pub version: u64,
    pub status: Status,
    pub keys: PublicKeys,
}
