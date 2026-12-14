//! Выполняется в пуле фоновых потоков.
use super::{Access, ApiError, Error, Outcome, Peer, QueueSettings, Scope, ServerBrief, Step, scope};
use crate::recognition::Profile;
use kiotalk_publication::job::{Item, Mode};
use tokio::runtime::Handle;

#[derive(Clone)]
pub(super) enum Request {
    Refresh(Vec<String>),
    Manual(Box<Item>),
    Automatic(String, Scope),
    Withdraw(String),
}

pub(super) enum Answer {
    List(Vec<Item>, bool),
    Done(String, Outcome),
    Missing,
    Idle,
}

impl Request {
    pub(super) fn still_allowed(
        &self,
        prefs: &QueueSettings,
        servers: &[ServerBrief],
        access: Access,
        item: Option<&Item>,
    ) -> bool {
        if let (Self::Automatic(id, _), Some(item)) = (self, item) {
            return id == &item.server_id
                && servers.iter().any(|s| s.id == *id)
                && access.allows(item)
                && scope(prefs, id, access)
                    .zip(item.details.as_ref())
                    .is_some_and(|(s, d)| s.allows(d.role));
        }
        self.allowed(prefs, servers, access)
    }

    pub(super) fn processing(&self) -> bool {
        matches!(self, Self::Manual(_) | Self::Automatic(..))
    }

    pub(super) fn allowed(&self, prefs: &QueueSettings, servers: &[ServerBrief], access: Access) -> bool {
        let member = |id: &str| servers.iter().any(|s| s.id == id);
        match self {
            Self::Manual(i) => member(&i.server_id) && access.allows(i),
            Self::Automatic(id, s) => member(id) && scope(prefs, id, access) == Some(*s),
            _ => true,
        }
    }

    pub(super) fn run(self, peer: &Peer<'_>, direct: bool) -> Result<Answer, Error> {
        match &self {
            Self::Refresh(ids) => return Ok(Answer::List(peer.snapshot(ids, direct)?, Profile::installed().is_ok())),
            Self::Withdraw(id) => {
                peer.withdraw(id)?;
                return Ok(Answer::Idle);
            }
            _ => (),
        }
        let Ok(profile) = Profile::installed() else {
            return Ok(Answer::Missing);
        };
        let (item, mode) = match self {
            Self::Manual(i) => (*i, Mode::Manual),
            Self::Automatic(id, s) => {
                let Some(i) = peer.automatic(&id, s, direct)? else {
                    return Ok(Answer::Idle);
                };
                (i, Mode::Auto)
            }
            _ => return Err(Error::Local),
        };
        let outcome = match peer.perform(&item, mode, &profile, &Handle::current()) {
            Ok(result) => result,
            Err(Error::Api(ApiError::Unauthorized)) => return Err(Error::Api(ApiError::Unauthorized)),
            Err(Error::Canceled) => Outcome::Finished(Step::Cancelled),
            Err(Error::Api(ApiError::Unavailable)) => Outcome::Finished(Step::Unavailable),
            Err(_) => Outcome::Finished(Step::Failed),
        };
        Ok(Answer::Done(item.job_id, outcome))
    }
}
