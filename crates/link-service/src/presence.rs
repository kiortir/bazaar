//! Состав звонка по независимым от клиента наблюдениям. Неясная граница
//! времени не расширяет доступ. Имя и наличие дорожек в проверке не участвуют.

use std::collections::BTreeSet;

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Invalid,
    Conflict,
    Storage,
}

impl From<rusqlite::Error> for Failure {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Room {
    pub server: String,
    pub room: String,
    pub sid: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Participant {
    pub connection: String,
    pub account: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Joined(Participant),
    Left(Participant),
    Finished,
}

impl Kind {
    pub(crate) fn parts(&self) -> (&'static str, Option<&Participant>) {
        match self {
            Self::Joined(p) => ("joined", Some(p)),
            Self::Left(p) => ("left", Some(p)),
            Self::Finished => ("finished", None),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Event {
    pub id: String,
    pub name: String,
    pub sid: String,
    pub kind: Kind,
    pub at_ms: i64,
    /// Время webhook в секундах не приравниваем к точному началу секунды.
    pub seconds: bool,
}

pub struct Snapshot {
    pub name: String,
    pub sid: String,
    pub requested_ms: i64,
    pub received_ms: i64,
    pub present: Vec<Participant>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reason {
    NoEvidence,
    UncertainTime,
    MissingParticipant,
    Inconsistent,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Attendance {
    Verifying(Reason),
    Confirmed(BTreeSet<String>),
}

pub trait PresenceStore {
    /// # Errors
    /// Неизвестная комната, противоречие в данных либо отказ хранилища.
    fn record_event(&self, event: &Event) -> Result<(), Failure>;
    /// # Errors
    /// Неверные границы времени, комната, личность либо отказ хранилища.
    fn record_snapshot(&self, snapshot: &Snapshot) -> Result<(), Failure>;
    /// Проверяет полуоткрытое окно. Список клиента используется только для поиска пробелов.
    /// # Errors
    /// Некорректное окно времени либо ошибка чтения.
    fn attendance(&self, room: &Room, start: i64, end: i64, observed: &[String]) -> Result<Attendance, Failure>;
}

pub(crate) fn valid(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}

#[derive(Default)]
pub(crate) struct Evidence {
    certain: BTreeSet<String>,
    uncertain: BTreeSet<String>,
    inconsistent: bool,
}

impl Evidence {
    /// Участник был внутри окна хотя бы в один момент при любой допустимой
    /// погрешности. Вторая проверка оставляет спорную границу на сверку.
    pub(crate) fn connection(
        &mut self,
        account: String,
        window: (i64, i64),
        joined: Option<(i64, i64)>,
        left: Option<(i64, i64)>,
    ) {
        let (start, end) = window;
        if let (Some((first, _)), Some((_, last))) = (joined, left) {
            if first >= last {
                self.inconsistent = true;
                return;
            }
        }
        if joined.is_some_and(|(first, _)| first >= end) || left.is_some_and(|(_, last)| last <= start) {
            return;
        }
        if joined
            .is_some_and(|(first, last)| last < end && (first >= start || left.is_some_and(|(exit, _)| exit > start)))
        {
            self.certain.insert(account);
        } else {
            self.uncertain.insert(account);
        }
    }

    pub(crate) fn sample(&mut self, account: String, window: (i64, i64), from: i64, to: i64) {
        let (start, end) = window;
        if start <= from && to < end {
            self.certain.insert(account);
        } else if from < end && to >= start {
            self.uncertain.insert(account);
        }
    }

    pub(crate) fn conclude(self, observed: &[String]) -> Attendance {
        if self.inconsistent {
            return Attendance::Verifying(Reason::Inconsistent);
        }
        if !self.uncertain.is_subset(&self.certain) {
            return Attendance::Verifying(Reason::UncertainTime);
        }
        if self.certain.is_empty() {
            return Attendance::Verifying(Reason::NoEvidence);
        }
        if observed.iter().any(|id| !self.certain.contains(id)) {
            return Attendance::Verifying(Reason::MissingParticipant);
        }
        Attendance::Confirmed(self.certain)
    }
}
