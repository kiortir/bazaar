//! Состояние пакета живёт в клиенте. Только первая строка может быть назначена.
mod load;
#[cfg(test)]
mod tests;
use crate::api::devices::jobs::queue::Outcome;
use kiotalk_core::settings::QueueSettings;
use kiotalk_publication::job::{Item, Role};
pub(crate) use load::Monitor;
use std::collections::{HashSet, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    Local,
    Participants,
    Team,
}

impl Access {
    pub fn direct(self) -> bool {
        self != Self::Local
    }

    pub fn allows(self, item: &Item) -> bool {
        (self.direct() || !item.recording_id.is_empty())
            && (self == Self::Team || !item.details.as_ref().is_some_and(|d| d.role == Role::Helper))
    }
}

#[derive(Default)]
pub struct Batch {
    pub pending: VecDeque<Item>,
    pub history: Vec<(String, Outcome)>,
    pub stopped: bool,
    pub paused: bool,
}

impl Batch {
    #[must_use]
    pub fn snapshot(items: &[Item], selected: Option<&HashSet<String>>) -> Self {
        let mut seen = HashSet::new();
        let pending = items
            .iter()
            .filter(|i| selected.is_none_or(|ids| ids.contains(&i.job_id)) && seen.insert(&i.job_id))
            .cloned()
            .collect();
        Self {
            pending,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.pending
            .iter()
            .fold(0, |n, i| n.saturating_add(u64::try_from(i.bytes).unwrap_or_default()))
    }

    #[must_use]
    pub fn next(&self, hold: Option<Hold>) -> Option<&Item> {
        if self.paused || self.stopped || hold.is_some() {
            None
        } else {
            self.pending.front()
        }
    }

    pub fn finish(&mut self, id: &str, outcome: Outcome) {
        if self.pending.front().is_some_and(|i| i.job_id == id) {
            self.pending.pop_front();
            self.record(id, outcome);
        }
    }

    pub fn record(&mut self, id: &str, outcome: Outcome) {
        if self.history.len() >= 100 {
            self.history.remove(0);
        }
        self.history.push((id.to_owned(), outcome));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    Call,
    Schedule,
    Load,
    Activity,
    Manual,
}

#[derive(Clone, Copy, Default)]
pub struct Conditions {
    pub call: bool,
    pub minute: u16,
    pub high: bool,
    pub idle: bool,
}

impl Conditions {
    #[must_use]
    pub fn hold(self, prefs: &QueueSettings, paused: bool) -> Option<Hold> {
        if paused {
            Some(Hold::Manual)
        } else if self.call && prefs.pause_calls {
            Some(Hold::Call)
        } else if !prefs.in_schedule(self.minute) {
            Some(Hold::Schedule)
        } else if prefs.pause_load && self.high {
            Some(Hold::Load)
        } else if prefs.idle_only && !self.idle {
            Some(Hold::Activity)
        } else {
            None
        }
    }
}
