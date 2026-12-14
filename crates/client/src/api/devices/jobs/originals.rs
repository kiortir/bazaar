//! Разрешить получение оригинала можно только с исходного устройства.
//! Отозвать разрешение можно и когда на этом ПК уже нет записи.
use super::{ApiError, Bundle, Command, Error, decode, remote::Peer, valid_segment};
use crate::api::devices::inputs::stamp;
use crate::{meetings::journal::Journal, transfer::payload::wav};
use kiotalk_core::{
    recording::{manifest::Manifest, original, seal},
    transcript::Transcript,
};
use kiotalk_publication::meeting::{AudioGrant, AudioPermit, Original};
use std::path::{Path, PathBuf};

/// Для прослушивания достаточно идентификаторов проверенной расшифровки.
/// Пути с сервера или из текста не принимаются.
pub struct Local {
    meeting: String,
    server: String,
    recording: String,
    hash: String,
    author: String,
    duration: u64,
}

impl Local {
    #[must_use]
    pub fn from_text(text: &Transcript) -> Self {
        let v = &text.revision;
        Self {
            meeting: v.meeting_id.clone(),
            server: v.server_id.clone(),
            recording: text.recording_id.clone(),
            hash: v.input_hash.clone(),
            author: v.author_id.clone(),
            duration: text.duration_ms,
        }
    }

    /// # Errors
    /// Копия отсутствует в профиле или не соответствует текущей встрече.
    pub fn open(&self, root: &Path, base: &str, account: &str) -> Result<(PathBuf, Manifest), Error> {
        let (folder, manifest) = if account == self.author {
            let entry = Journal::new(&root.join("meetings"), base, account)
                .originals(account)
                .map_err(|_| Error::Local)?
                .into_iter()
                .find(|e| e.meeting == self.meeting && e.server() == self.server && e.id() == self.recording)
                .ok_or(Error::Local)?;
            let marker = entry.marker.as_ref().ok_or(Error::Local)?;
            let (manifest, current) = stamp(&entry).map_err(|_| Error::Conflict)?;
            if marker.input.input_hash != self.hash || marker.stamp != current {
                return Err(Error::Conflict);
            }
            (entry.folder().to_owned(), manifest)
        } else {
            let folder = wav::location(root, base, account, &self.meeting);
            let manifest = seal::open(&folder).map_err(|_| Error::Local)?;
            (folder, manifest)
        };
        if manifest.recording_id != self.recording || manifest.duration_ms != self.duration {
            return Err(Error::Conflict);
        }
        Ok((folder, manifest))
    }
}

fn checked(meeting: &str, items: Vec<AudioPermit>) -> Result<Vec<AudioPermit>, Error> {
    let hex = |value: &str| value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'));
    let mut seen = std::collections::HashSet::new();
    if items.iter().any(|p| {
        p.meeting_id != meeting
            || !hex(&p.grant_id)
            || p.source_permission.as_ref().is_some_and(|id| !hex(id) || !p.saved)
            || !hex(&p.original.wav_sha256)
            || p.original.bytes < 46
            || !valid_segment(&p.original.recording_id)
            || !valid_segment(&p.account_id)
            || !valid_segment(&p.source_device_id)
            || !seen.insert(&p.account_id)
    }) {
        return Err(Error::Api(ApiError::BadResponse));
    }
    Ok(items)
}

impl Peer<'_> {
    /// # Errors
    /// Встреча недоступна или ответ не соответствует запросу.
    pub fn originals(&self, meeting: &str) -> Result<Vec<AudioPermit>, Error> {
        if !valid_segment(meeting) {
            return Err(Error::Local);
        }
        let api = self.session()?;
        checked(
            meeting,
            decode(
                api.signed(Command::AudioGrants {
                    meeting_id: meeting.into(),
                })?
                .call(),
            )?,
        )
    }
    /// # Errors
    /// Нет прав, изменена запись, потерян доступ к службе или прервана проверка.
    pub fn allow_original(&self, meeting: &str, account: &str) -> Result<Vec<AudioPermit>, Error> {
        if !valid_segment(meeting) || !valid_segment(account) {
            return Err(Error::Local);
        }
        let api = self.session()?;
        let entry = api
            .journal
            .originals(api.client.account)
            .map_err(|_| Error::Local)?
            .into_iter()
            .find(|e| e.meeting == meeting)
            .ok_or(Error::Local)?;
        let marker = entry.marker.as_ref().ok_or(Error::Local)?;
        let (manifest, before) = stamp(&entry)?;
        if before != marker.stamp || marker.job_id.is_none() {
            return Err(Error::Conflict);
        }
        let cancel = api.control.cancelled();
        let accounts = manifest.participants.iter().map(|t| t.identity.clone()).collect();
        let (_, input) = Bundle::describe(entry.folder(), &accounts, cancel)
            .map_err(|_| api.client.check().err().unwrap_or(Error::Local))?;
        if input.input_hash().map_err(|_| Error::Local)? != marker.input.input_hash {
            return Err(Error::Conflict);
        }
        let bytes = original::fingerprint(entry.folder(), entry.id(), cancel)
            .map_err(|_| api.client.check().err().unwrap_or(Error::Local))?;
        if stamp(&entry)?.1 != before {
            return Err(Error::Conflict);
        }
        let original = Original {
            recording_id: entry.id().into(),
            wav_sha256: bytes.sha256,
            bytes: bytes.bytes,
        };
        let cmd = Command::AudioGrant(AudioGrant {
            meeting_id: meeting.into(),
            account_id: account.into(),
            original: Some(original.clone()),
        });
        let items = checked(meeting, api.client.change(api.dir, cmd)?)?;
        if !items
            .iter()
            .any(|p| p.account_id == account && p.source_device_id == api.device && p.original == original)
        {
            return Err(Error::Conflict);
        }
        Ok(items)
    }
    /// # Errors
    /// Нет доступа или служба не подтвердила отзыв.
    pub fn revoke_original(&self, meeting: &str, account: &str) -> Result<Vec<AudioPermit>, Error> {
        if !valid_segment(meeting) || !valid_segment(account) {
            return Err(Error::Local);
        }
        let api = self.session()?;
        let cmd = Command::AudioGrant(AudioGrant {
            meeting_id: meeting.into(),
            account_id: account.into(),
            original: None,
        });
        let items = checked(meeting, api.client.change(api.dir, cmd)?)?;
        if items.iter().any(|p| p.account_id == account) {
            return Err(Error::Conflict);
        }
        Ok(items)
    }
}
