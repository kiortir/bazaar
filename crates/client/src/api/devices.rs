//! Регистрация без установленного распознавателя. Закрытый ключ живёт только
//! во время локальной операции, никогда во время ожидания ответа службы.

use std::{
    collections::HashSet,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use kiotalk_publication::registration::{Challenge, Command, PublicKeys, Registered};
use serde::{Deserialize, de::DeserializeOwned};

use super::{ApiError, TIMEOUT, authorized};
use crate::meetings::keys;

#[derive(Deserialize)]
struct Capabilities {
    api_version: u32,
    #[serde(default)]
    input_version: u32,
    features: Features,
}

#[derive(Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "служба включает функции протокола независимо"
)]
struct Features {
    #[serde(default)]
    agents: bool,
    #[serde(default)]
    queue: bool,
    #[serde(default)]
    audio_grants: bool,
    #[serde(default)]
    original_transfer: bool,
    #[serde(default)]
    revision_retry: bool,
    #[serde(default)]
    direct_transfer: bool,
    #[serde(default)]
    jobs: bool,
    #[serde(default)]
    publication: bool,
    #[serde(default)]
    recent: bool,
    #[serde(default)]
    history: bool,
    #[serde(default)]
    inputs: bool,
    #[serde(default)]
    workers: bool,
    #[serde(default)]
    devices: bool,
    #[serde(default)]
    meetings: bool,
}

#[expect(clippy::struct_excessive_bools, reason = "независимые функции службы")]
pub struct View {
    pub agents: bool,
    pub queue: bool,
    pub audio_grants: bool,
    pub original_transfer: bool,
    pub revision_retry: bool,
    pub direct_transfer: bool,
    pub recent: bool,
    pub history: bool,
    pub processing: bool,
    pub inputs: bool,
    pub workers: bool,
    pub offers: Vec<kiotalk_publication::worker::Offer>,
    pub local: PublicKeys,
    pub items: Vec<Registered>,
    pub meetings: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Api(ApiError),
    Local,
    Conflict,
    Canceled,
}

pub type Outcome = Result<Option<View>, Error>;

fn supported(base: &str) -> bool {
    if base.contains(['@', '?', '#', '\\']) {
        return false;
    }
    url::Url::parse(base).is_ok_and(|url| {
        url.scheme() == "https"
            || (url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")))
    })
}

fn decode<T: DeserializeOwned>(result: Result<ureq::Response, ureq::Error>) -> Result<T, Error> {
    match result {
        Ok(r) if r.status() == 200 => r.into_json().map_err(|_| Error::Api(ApiError::BadResponse)),
        Err(ureq::Error::Status(401, _)) => Err(Error::Api(ApiError::Unauthorized)),
        Err(ureq::Error::Status(409, _)) => Err(Error::Conflict),
        Err(ureq::Error::Status(408 | 429, _)) => Err(Error::Api(ApiError::Unavailable)),
        Err(ureq::Error::Status(400..=499, _)) => Err(Error::Api(ApiError::Rejected)),
        _ => Err(Error::Api(ApiError::Unavailable)),
    }
}

struct Client<'a> {
    agent: ureq::Agent,
    base: &'a str,
    account: &'a str,
    token: &'a str,
    canceled: &'a AtomicBool,
}

impl Client<'_> {
    fn check(&self) -> Result<(), Error> {
        if self.canceled.load(Ordering::Acquire) {
            Err(Error::Canceled)
        } else {
            Ok(())
        }
    }

    fn request(&self, method: &str, path: &str) -> Result<ureq::Request, Error> {
        self.check()?;
        Ok(authorized(
            self.agent.request(method, &format!("{}{path}", self.base)),
            self.token,
        ))
    }

    fn list(&self) -> Result<Vec<Registered>, Error> {
        let items: Vec<Registered> = decode(self.request("GET", "/api/v1/devices")?.call())?;
        let mut ids = HashSet::new();
        for item in &items {
            if item.device_id != item.keys.device_id()
                || item.version == 0
                || item.keys.checked(self.base, self.account).is_err()
                || !ids.insert(&item.device_id)
            {
                return Err(Error::Api(ApiError::BadResponse));
            }
        }
        Ok(items)
    }

    fn change<T: DeserializeOwned>(&self, dir: &Path, command: Command) -> Result<T, Error> {
        if let Command::Approve { target, .. } | Command::Revoke { target, .. } = &command {
            if target.len() != 32 || !target.bytes().all(|c| c.is_ascii_hexdigit()) {
                return Err(Error::Api(ApiError::Rejected));
            }
        }
        let challenge: Challenge = decode(self.request("POST", "/api/v1/devices/challenges")?.call())?;
        self.check()?;
        let signed = keys::open(dir, self.base, self.account, false)
            .map_err(|_| Error::Local)?
            .sign(self.base, self.account, challenge, command)
            .map_err(|_| Error::Api(ApiError::BadResponse))?;
        let (method, path) = signed.command.route();
        let mut request = self.request(method, &path)?;
        if let Command::Retry(retry) = &signed.command {
            request = request.set("Idempotency-Key", &retry.command_id);
        }
        if let Command::Restore(finish) = &signed.command {
            request = request.set("Idempotency-Key", &finish.recording_id);
        }
        decode(request.send_json(&signed))
    }

    fn capabilities(&self) -> Result<Option<Capabilities>, Error> {
        let response = self.request("GET", "/api/v1/capabilities")?.call();
        if matches!(response, Err(ureq::Error::Status(404, _))) {
            return Ok(None);
        }
        let caps: Capabilities = decode(response)?;
        if caps.api_version != 1 || !caps.features.devices {
            return Ok(None);
        }
        self.check()?;
        Ok(Some(caps))
    }

    fn update(&self, dir: &Path, command: Option<Command>) -> Outcome {
        let Some(caps) = self.capabilities()? else {
            return Ok(None);
        };
        let local = keys::open(dir, self.base, self.account, command.is_none())
            .map_err(|_| Error::Local)?
            .public();
        match command {
            Some(Command::Consent(cmd))
                if caps.features.workers && cmd.device_id == local.device_id() && workers::valid_id(&cmd.server_id) =>
            {
                let _: kiotalk_publication::worker::Offer = self.change(dir, Command::Consent(cmd))?;
            }
            Some(change @ (Command::Approve { .. } | Command::Revoke { .. })) => {
                let _: Registered = self.change(dir, change)?;
            }
            Some(_) => return Err(Error::Api(ApiError::Rejected)),
            None => {}
        }
        let mut items = self.list()?;
        if !items.iter().any(|d| d.keys == local) {
            let _: Registered = self.change(dir, Command::Register { keys: local.clone() })?;
            items = self.list()?;
            if !items.iter().any(|d| d.keys == local) {
                return Err(Error::Api(ApiError::BadResponse));
            }
        }
        self.check()?;
        if items
            .iter()
            .any(|d| d.keys == local && d.status == kiotalk_publication::registration::Status::Revoked)
            && let Some(root) = dir.parent()
        {
            crate::meetings::cache::Cache::new(root, self.base, self.account, &local.device_id())
                .clear()
                .map_err(|_| Error::Local)?;
        }
        Ok(Some(View {
            agents: caps.features.agents && caps.features.history,
            queue: caps.features.queue,
            audio_grants: caps.features.audio_grants,
            original_transfer: caps.features.original_transfer,
            revision_retry: caps.features.revision_retry,
            direct_transfer: caps.features.direct_transfer,
            workers: caps.features.workers,
            offers: if caps.features.workers {
                self.offers(&local.device_id())?
            } else {
                Vec::new()
            },
            local,
            items,
            meetings: caps.features.meetings,
            inputs: caps.features.inputs && caps.input_version == 1,
            recent: caps.features.recent,
            history: caps.features.history,
            processing: caps.features.jobs
                && caps.features.publication
                && caps.features.inputs
                && caps.input_version == 1,
        }))
    }
}

pub(crate) fn update(
    base: &str,
    token: &str,
    account: &str,
    command: Option<Command>,
    canceled: &AtomicBool,
) -> Outcome {
    let dir = dirs::data_local_dir()
        .ok_or(Error::Local)?
        .join(kiotalk_core::APP_NAME)
        .join("meeting-keys");
    update_in(&dir, base, token, account, command, canceled)
}

/// Синхронизация в отдельном каталоге профилей. Приёмка использует временный каталог.
///
/// # Errors
/// Сбой локальной защиты ключа, отказ службы или завершение сессии.
pub fn update_in(
    dir: &Path,
    base: &str,
    token: &str,
    account: &str,
    command: Option<Command>,
    canceled: &AtomicBool,
) -> Outcome {
    let base = base.trim_end_matches('/');
    if !supported(base) {
        return Ok(None);
    }
    Client {
        agent: ureq::AgentBuilder::new().timeout(TIMEOUT).redirects(0).build(),
        base,
        account,
        token,
        canceled,
    }
    .update(dir, command)
}

pub mod inputs;
pub mod jobs;
pub mod sync;
mod workers;
pub use workers::notice;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registration_requires_https_except_on_this_computer() {
        assert!(supported("https://talk.example.org"));
        assert!(supported("http://127.0.0.1:8080"));
        for url in [
            "http://localhost.example.org",
            "http://127.0.0.1@evil.example",
            "https://a?b",
            "https://a#b",
            "http://10.0.0.1",
        ] {
            assert!(!supported(url));
        }
    }
}
