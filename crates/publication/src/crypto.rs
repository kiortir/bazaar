//! Заголовок связывает попытку и текст. Каждый адресный конверт подписан отдельно,
//! поэтому получателю не требуется список других устройств.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use crypto_box::{PublicKey, SecretKey};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use kiotalk_core::transcript::Transcript;
use rand::{RngCore, rngs::OsRng};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::{
    Assignment, Envelope, Error, Header, MAX_BYTES, PublicDevice, Publication, Roster, canonical, decode, digest,
};

fn domain(prefix: &[u8], value: &impl Serialize) -> Result<Vec<u8>, Error> {
    let mut bytes = prefix.to_vec();
    bytes.extend(canonical(value)?);
    Ok(bytes)
}

fn verify(signer: &PublicDevice, message: &[u8], signature: &str) -> Result<(), Error> {
    let key = VerifyingKey::from_bytes(&signer.signing).map_err(|_| Error::Invalid)?;
    let signature = Signature::from_bytes(&decode(signature)?);
    key.verify_strict(message, &signature).map_err(|_| Error::Invalid)
}

impl Publication {
    fn signed(&self) -> Result<Vec<u8>, Error> {
        domain(
            b"kiotalk/result/v1",
            &json!({
                "header": self.header, "nonce":self.nonce, "digest":self.digest,
            }),
        )
    }

    pub(super) fn verify_result(&self, expected: &Assignment) -> Result<Vec<u8>, Error> {
        expected.validate()?;
        if self.header != expected.header || self.ciphertext.len() > (MAX_BYTES + 16).div_ceil(3) * 4 {
            return Err(Error::Invalid);
        }
        decode::<24>(&self.nonce)?;
        verify(&expected.performer, &self.signed()?, &self.signature)?;
        let bytes = STANDARD.decode(&self.ciphertext).map_err(|_| Error::Invalid)?;
        if !(17..=MAX_BYTES + 16).contains(&bytes.len()) || digest(&bytes) != self.digest {
            return Err(Error::Invalid);
        }
        Ok(bytes)
    }
}

impl Envelope {
    fn signed(&self) -> Result<Vec<u8>, Error> {
        domain(
            b"kiotalk/box/v1",
            &json!({
                "account_id":self.account_id, "device_id":self.device_id, "key_id":self.key_id,
                "sender_key_id":self.sender_key_id,"header_hash":self.header_hash,"sealed_key":self.sealed_key,
            }),
        )
    }

    pub(super) fn verify(
        &self,
        header: &Header,
        receiver: &PublicDevice,
        sender: &PublicDevice,
    ) -> Result<[u8; 112], Error> {
        if self.account_id != receiver.account_id
            || self.device_id != receiver.device_id
            || self.key_id != receiver.key_id()
            || self.sender_key_id != sender.signing_key_id()
            || self.header_hash != digest(&canonical(header)?)
            || receiver.server_id != header.server_id
            || sender.server_id != header.server_id
        {
            return Err(Error::Invalid);
        }
        let sealed = decode(&self.sealed_key)?;
        verify(sender, &self.signed()?, &self.signature)?;
        Ok(sealed)
    }
}

/// Закрытые ключи живут в памяти, не сериализуются в публикацию и не выводятся в Debug.
pub struct Device {
    public: PublicDevice,
    signing: SigningKey,
    encryption: SecretKey,
}

impl Device {
    #[must_use]
    pub fn generate(server_id: String, account_id: String, device_id: String) -> Self {
        let signing = SigningKey::generate(&mut OsRng);
        let encryption = SecretKey::generate(&mut OsRng);
        Self::from_keys(server_id, account_id, device_id, signing, encryption)
    }

    pub(super) fn from_keys(
        server_id: String,
        account_id: String,
        device_id: String,
        signing: SigningKey,
        encryption: SecretKey,
    ) -> Self {
        let public = PublicDevice {
            server_id,
            account_id,
            device_id,
            signing: signing.verifying_key().to_bytes(),
            encryption: *encryption.public_key().as_bytes(),
        };
        Self {
            public,
            signing,
            encryption,
        }
    }

    #[must_use]
    pub fn public(&self) -> &PublicDevice {
        &self.public
    }

    fn envelope(&self, header: &Header, receiver: &PublicDevice, key: &[u8]) -> Result<Envelope, Error> {
        let bytes = canonical(header)?;
        let mut payload = Zeroizing::new([0u8; 64]);
        payload[..32].copy_from_slice(key);
        payload[32..].copy_from_slice(&Sha256::digest(&bytes));
        let sealed = PublicKey::from(receiver.encryption)
            .seal(&mut OsRng, payload.as_slice())
            .map_err(|_| Error::Invalid)?;
        let mut envelope = Envelope {
            account_id: receiver.account_id.clone(),
            device_id: receiver.device_id.clone(),
            key_id: receiver.key_id(),
            sender_key_id: self.public.signing_key_id(),
            header_hash: digest(&bytes),
            sealed_key: STANDARD.encode(sealed),
            signature: String::new(),
        };
        envelope.signature = STANDARD.encode(self.signing.sign(&envelope.signed()?).to_bytes());
        Ok(envelope)
    }

    /// Шифрует одну проверенную ревизию для текущего состава. Сетевой повтор
    /// использует прежние байты публикации, новый вызов создаст новый ключ.
    ///
    /// # Errors
    /// Чужая попытка, изменение получателей, отсутствие ключей или неверный текст.
    pub fn publish(&self, expected: &Assignment, roster: &Roster, text: &Transcript) -> Result<Publication, Error> {
        if self.public != expected.performer {
            return Err(Error::Unavailable);
        }
        let recipients = roster.recipients(expected)?;
        expected.validate_body(text)?;
        let plaintext = Zeroizing::new(serde_json::to_vec(text).map_err(|_| Error::Invalid)?);
        if plaintext.len() > MAX_BYTES {
            return Err(Error::Invalid);
        }
        let mut key = Zeroizing::new([0u8; 32]);
        let mut nonce = [0u8; 24];
        OsRng.fill_bytes(key.as_mut());
        OsRng.fill_bytes(&mut nonce);
        let header = &expected.header;
        let cipher = XChaCha20Poly1305::new((&*key).into());
        let bytes = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &plaintext,
                    aad: &domain(b"kiotalk/transcript/v1", header)?,
                },
            )
            .map_err(|_| Error::Invalid)?;
        let mut boxes = recipients
            .values()
            .map(|receiver| self.envelope(header, receiver, key.as_slice()))
            .collect::<Result<Vec<_>, _>>()?;
        boxes.sort_unstable_by(|a, b| a.device_id.cmp(&b.device_id));
        let mut result = Publication {
            header: header.clone(),
            nonce: STANDARD.encode(nonce),
            digest: digest(&bytes),
            ciphertext: STANDARD.encode(bytes),
            signature: String::new(),
            boxes,
        };
        result.signature = STANDARD.encode(self.signing.sign(&result.signed()?).to_bytes());
        Ok(result)
    }

    /// Читает адресную выдачу с одним конвертом. Назначение берётся из доверенной
    /// записи встречи, а не из самого ответа.
    ///
    /// # Errors
    /// Чужое устройство, подмена заголовка, подписи, конверта или тела.
    pub fn open(&self, expected: &Assignment, delivery: &Publication) -> Result<Transcript, Error> {
        self.open_from(expected, delivery, &expected.performer)
    }

    /// Для дополнительного конверта подпись текста принадлежит исполнителю,
    /// а подпись конверта проверяется по ключу получателя, выдавшего доступ.
    /// Служба подтверждает этот ключ на момент выдачи конверта.
    ///
    /// # Errors
    /// Подмена результата, отправителя, конверта или тела.
    pub fn open_from(
        &self,
        expected: &Assignment,
        delivery: &Publication,
        sender: &PublicDevice,
    ) -> Result<Transcript, Error> {
        Ok(self.decrypt(expected, delivery, sender)?.0)
    }

    /// Выдаёт новый конверт после явной сверки отпечатка. Исходный текст,
    /// авторская подпись и зашифрованное тело не меняются.
    ///
    /// # Errors
    /// Нет доступа у одной из сторон, неверный отпечаток или подмена публикации.
    pub fn reissue(
        &self,
        expected: &Assignment,
        delivery: &Publication,
        original_sender: &PublicDevice,
        current: &Roster,
        receiver: &PublicDevice,
        confirmed_fingerprint: &str,
    ) -> Result<Envelope, Error> {
        current.check_reissue(&expected.header, &self.public, receiver)?;
        if confirmed_fingerprint != receiver.fingerprint() {
            return Err(Error::Unavailable);
        }
        let (_, key) = self.decrypt(expected, delivery, original_sender)?;
        self.envelope(&expected.header, receiver, key.as_slice())
    }

    fn decrypt(
        &self,
        expected: &Assignment,
        delivery: &Publication,
        sender: &PublicDevice,
    ) -> Result<(Transcript, Zeroizing<[u8; 32]>), Error> {
        let [envelope] = delivery.boxes.as_slice() else {
            return Err(Error::Invalid);
        };
        let ciphertext = delivery.verify_result(expected)?;
        let sealed = envelope.verify(&expected.header, &self.public, sender)?;
        let payload = Zeroizing::new(self.encryption.unseal(&sealed).map_err(|_| Error::Invalid)?);
        if payload.len() != 64 || payload[32..] != Sha256::digest(canonical(&expected.header)?)[..] {
            return Err(Error::Invalid);
        }
        let cipher = XChaCha20Poly1305::new_from_slice(&payload[..32]).map_err(|_| Error::Invalid)?;
        let nonce = decode::<24>(&delivery.nonce)?;
        let plaintext = Zeroizing::new(
            cipher
                .decrypt(
                    XNonce::from_slice(&nonce),
                    Payload {
                        msg: &ciphertext,
                        aad: &domain(b"kiotalk/transcript/v1", &expected.header)?,
                    },
                )
                .map_err(|_| Error::Invalid)?,
        );
        let text = serde_json::from_slice(&plaintext).map_err(|_| Error::Invalid)?;
        expected.validate_body(&text)?;
        let mut key = Zeroizing::new([0; 32]);
        key.copy_from_slice(&payload[..32]);
        Ok((text, key))
    }
}
