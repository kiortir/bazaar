//! Пересечение подтверждённого присутствия с текущим членством.
//! На входе только проверенные службой данные, без списка от исполнителя.

use std::collections::{HashMap, HashSet};

use curve25519_dalek::montgomery::MontgomeryPoint;
use ed25519_dalek::VerifyingKey;

use super::{Assignment, Error, Header, digest, valid};

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicDevice {
    pub server_id: String,
    pub account_id: String,
    pub device_id: String,
    pub signing: [u8; 32],
    pub encryption: [u8; 32],
}

impl PublicDevice {
    /// Отпечаток обеих пар ключей для сверки перед выдачей доступа.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        crate::registration::PublicKeys {
            signing_key: STANDARD.encode(self.signing),
            encryption_key: STANDARD.encode(self.encryption),
        }
        .fingerprint()
    }

    #[must_use]
    pub fn key_id(&self) -> String {
        digest(&self.encryption)
    }

    #[must_use]
    pub fn signing_key_id(&self) -> String {
        digest(&self.signing)
    }

    pub(super) fn validate(&self) -> Result<(), Error> {
        let signing = VerifyingKey::from_bytes(&self.signing).map_err(|_| Error::Invalid)?;
        // Умножение на фиксированный кратный восьми отсекает точки малого порядка.
        if !valid(&self.account_id)
            || !valid(&self.device_id)
            || signing.is_weak()
            || MontgomeryPoint(self.encryption).mul_clamped([0; 32]).to_bytes() == [0; 32]
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Roster {
    pub server_id: String,
    pub meeting_id: String,
    pub version: u64,
    /// Только подтверждённые входы в эту встречу.
    pub present: HashSet<String>,
    /// Действующее членство на момент операции.
    pub members: HashSet<String>,
    /// Подтверждённые и ещё не отозванные устройства.
    pub active: Vec<PublicDevice>,
}

impl Roster {
    pub(super) fn check_reissue(
        &self,
        header: &Header,
        sender: &PublicDevice,
        receiver: &PublicDevice,
    ) -> Result<(), Error> {
        if self.version < header.roster_version
            || !self.allows(header, sender)
            || !self.allows(header, receiver)
            || sender.device_id == receiver.device_id
            || sender.encryption == receiver.encryption
            || sender.signing == receiver.signing
        {
            return Err(Error::Unavailable);
        }
        sender.validate()?;
        receiver.validate()
    }

    fn includes(&self, header: &Header, account: &str) -> bool {
        self.server_id == header.server_id
            && self.meeting_id == header.meeting_id
            && self.present.contains(account)
            && self.members.contains(account)
    }

    pub(super) fn allows(&self, header: &Header, device: &PublicDevice) -> bool {
        self.includes(header, &device.account_id)
            && device.server_id == header.server_id
            && self.active.contains(device)
    }

    pub(super) fn recipients(&self, expected: &Assignment) -> Result<HashMap<String, &PublicDevice>, Error> {
        expected.validate()?;
        let header = &expected.header;
        if !self.includes(header, &expected.author_id)
            || !self.active.contains(&expected.performer)
            || !self.members.contains(&header.performer_id)
        {
            return Err(Error::Unavailable);
        }
        if self.version != header.roster_version {
            return Err(Error::RecipientsChanged);
        }
        let mut pending = HashMap::new();
        let mut keys = HashSet::new();
        let mut signers = HashSet::new();
        let mut ids = HashSet::new();
        for device in &self.active {
            if device.server_id != self.server_id
                || !keys.insert(device.encryption)
                || !signers.insert(device.signing)
                || !ids.insert(&device.device_id)
            {
                return Err(Error::Invalid);
            }
            if self.includes(header, &device.account_id) {
                device.validate()?;
                pending.insert(device.device_id.clone(), device);
            }
        }
        if pending.is_empty() {
            return Err(Error::KeyPending);
        }
        Ok(pending)
    }
}
