//! Чтение для локального агента. Срок действия ограничен текущим сеансом
//! клиента. Разрешение и все закреплённые страницы удаляются вместе.
pub mod mcp;
mod query;
#[cfg(test)]
mod tests;
mod transport;

use crate::api::devices::jobs::history::{History, Snapshot};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{RngCore, rngs::OsRng};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, VecDeque},
    io,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const MAX_GRANTS: usize = 16;
const PER_MINUTE: usize = 60;

#[derive(Default, Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "четыре права в протоколе и четыре флажка в диалоге"
)]
pub struct Rights {
    pub list: bool,
    pub read: bool,
    pub search: bool,
    pub export: bool,
}

#[derive(Clone)]
pub struct Scope {
    pub name: String,
    pub servers: BTreeSet<String>,
    pub rights: Rights,
    pub lifetime: Duration,
}

#[derive(Clone)]
pub struct Access {
    pub id: String,
    pub scope: Scope,
    pub until: Instant,
    pub last_call: Option<i64>,
}

pub struct Issued {
    pub id: String,
    pub address: SocketAddr,
    pub secret: Zeroizing<String>,
}

struct Grant {
    connection: Option<mcp::Descriptor>,
    info: Access,
    digest: [u8; 32],
    visits: VecDeque<Instant>,
    pages: VecDeque<query::Page>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Error {
    BadRequest,
    Unauthorized,
    Forbidden,
    NotFound,
    Unverified,
    Limited,
    Expired,
    TooLarge,
    Revision,
}

type Lookup = dyn Fn(&BTreeSet<String>, Option<&str>) -> Result<Snapshot, Error> + Send + Sync;

struct Shared {
    host: String,
    grants: Mutex<Vec<Grant>>,
    lookup: Box<Lookup>,
    slots: Arc<tokio::sync::Semaphore>,
}

pub struct Server {
    shared: Arc<Shared>,
    address: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

fn random() -> String {
    let mut bytes = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(&mut *bytes);
    URL_SAFE_NO_PAD.encode(bytes.as_slice())
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Ok(mut grants) = self.shared.grants.lock() {
            grants.clear();
        }
        self.task.abort();
    }
}

impl Server {
    /// # Errors
    /// Не удалось открыть случайный локальный порт.
    pub fn start(history: Arc<History>, session: String, runtime: &tokio::runtime::Handle) -> io::Result<Self> {
        let token = Zeroizing::new(session);
        let lookup = move |servers: &BTreeSet<String>, open: Option<&str>| {
            history.for_agent(&token, servers, open).map_err(|_| Error::Unverified)
        };
        Self::listen(Box::new(lookup), runtime)
    }

    /// # Errors
    /// Пустая область, неправильный срок или исчерпан лимит разрешений.
    pub fn issue(&self, scope: Scope) -> io::Result<Issued> {
        let rights = scope.rights;
        if scope.name.trim().is_empty()
            || scope.name.chars().count() > 64
            || scope.name.chars().any(char::is_control)
            || scope.servers.is_empty()
            || scope.servers.len() > 100
            || !scope.servers.iter().all(|s| query::valid_id(s))
            || !(rights.list || rights.read || rights.search)
            || (rights.export && !rights.read)
            || scope.lifetime.is_zero()
            || scope.lifetime > Duration::from_secs(86400)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut grants = self.shared.grants.lock().map_err(|_| io::ErrorKind::Interrupted)?;
        let now = Instant::now();
        grants.retain(|g| g.info.until > now);
        if grants.len() >= MAX_GRANTS {
            return Err(io::ErrorKind::QuotaExceeded.into());
        }
        let secret = Zeroizing::new(random());
        let id = random();
        grants.push(Grant {
            connection: None,
            info: Access {
                id: id.clone(),
                until: now + scope.lifetime,
                scope,
                last_call: None,
            },
            digest: Sha256::digest(secret.as_bytes()).into(),
            visits: VecDeque::new(),
            pages: VecDeque::new(),
        });
        Ok(Issued {
            id,
            address: self.address,
            secret,
        })
    }

    pub fn revoke(&self, id: &str) {
        if let Ok(mut grants) = self.shared.grants.lock() {
            grants.retain(|g| g.info.id != id);
        }
    }

    #[must_use]
    pub fn active(&self) -> Vec<Access> {
        let Ok(mut grants) = self.shared.grants.lock() else {
            return Vec::new();
        };
        grants.retain(|g| g.info.until > Instant::now());
        grants.iter().map(|g| g.info.clone()).collect()
    }
}
