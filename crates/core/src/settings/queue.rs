//! Пользователь сам включает каждый вид фоновой работы на выбранном сервере.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TeamModes {
    pub own: bool,
    pub participant: bool,
    pub helper: bool,
}

impl TeamModes {
    #[must_use]
    pub fn enabled(self) -> bool {
        self.own || self.participant || self.helper
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QueueSettings {
    pub teams: BTreeMap<String, TeamModes>,
    pub pause_calls: bool,
    pub pause_load: bool,
    pub idle_only: bool,
    /// Границы в минутах местного времени. Правая граница исключена.
    pub schedule: Option<[u16; 2]>,
}

impl Default for QueueSettings {
    fn default() -> Self {
        Self {
            teams: BTreeMap::new(),
            pause_calls: true,
            pause_load: true,
            idle_only: false,
            schedule: None,
        }
    }
}

impl QueueSettings {
    #[must_use]
    pub fn in_schedule(&self, minute: u16) -> bool {
        match self.schedule {
            None => true,
            Some([a, b]) if a >= 1440 || b >= 1440 || minute >= 1440 => false,
            Some([a, b]) if a > b => minute >= a || minute < b,
            Some([a, b]) => (a..b).contains(&minute),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;
    #[test]
    fn defaults_are_opt_in_and_permissions_do_not_follow_other_accounts_or_servers() {
        let mut settings = Settings::parse("microphone_on = true").unwrap();
        assert!(settings.queues.is_empty());
        let mut queue = QueueSettings::default();
        assert!(queue.pause_calls && queue.pause_load && !queue.idle_only && queue.schedule.is_none());
        queue.teams.entry("red".into()).or_default().helper = true;
        queue.teams.entry("blue".into()).or_default().own = true;
        settings.queues.insert("device-a".into(), queue);
        let saved = Settings::parse(&settings.to_toml().unwrap()).unwrap();
        assert_eq!(saved, settings);
        assert!(!saved.queues.contains_key("device-b"));
        assert!(!saved.queues["device-a"].teams["blue"].helper);
        assert!(!saved.queues["device-a"].teams["red"].participant);
    }
    #[test]
    fn schedule_crosses_midnight_and_does_not_include_end_or_invalid_intervals() {
        let mut q = QueueSettings {
            schedule: Some([1320, 420]),
            ..QueueSettings::default()
        };
        for (time, expected) in [
            (1319, false),
            (1320, true),
            (1439, true),
            (0, true),
            (419, true),
            (420, false),
        ] {
            assert_eq!(q.in_schedule(time), expected);
        }
        for range in [[480, 480], [1440, 60], [0, 1440]] {
            q.schedule = Some(range);
            assert!(!q.in_schedule(480));
        }
        q.schedule = Some([480, 540]);
        assert!(q.in_schedule(480));
        assert!(!q.in_schedule(540));
    }
}
