//! Сообщения «идёт запись» между участниками и список тех, кто пишет встречу.

use livekit::DataPacket;
use serde::{Deserialize, Serialize};

pub(crate) const TOPIC_STARTED: &str = "recording_started";
pub(crate) const TOPIC_STOPPED: &str = "recording_stopped";

/// Участник начал или закончил писать встречу.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Signal {
    Started,
    Stopped,
}

impl Signal {
    fn topic(self) -> &'static str {
        match self {
            Self::Started => TOPIC_STARTED,
            Self::Stopped => TOPIC_STOPPED,
        }
    }
}

/// Тело сообщения о записи.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Body {
    name: String,
}

/// Сообщение всем участникам: пишущий представляется именем. Надёжное: доходит и после потерь,
/// ведь по нему другие узнают, что их записывают.
#[expect(
    clippy::expect_used,
    reason = "инвариант: сериализация структуры со строковым полем в Vec<u8> не отказывает"
)]
pub(crate) fn message(signal: Signal, name: &str) -> DataPacket {
    let payload = serde_json::to_vec(&Body { name: name.to_string() }).expect("имя всегда записывается в JSON");
    DataPacket {
        payload,
        topic: Some(signal.topic().to_string()),
        reliable: true,
        destination_identities: Vec::new(),
    }
}

/// Разбирает входящее сообщение о записи; чужое сообщение даёт `None`. Имя берётся из тела,
/// а если тело не читается или имя пусто — у отправителя.
pub(crate) fn parse(topic: Option<&str>, payload: &[u8], sender: &str) -> Option<(Signal, String)> {
    let signal = match topic? {
        TOPIC_STARTED => Signal::Started,
        TOPIC_STOPPED => Signal::Stopped,
        _ => return None,
    };
    let name = serde_json::from_slice::<Body>(payload)
        .map(|body| body.name)
        .unwrap_or_default()
        .trim()
        .to_string();
    Some((signal, if name.is_empty() { sender.to_string() } else { name }))
}

/// Кто из остальных участников пишет встречу, в порядке появления.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Recorders(Vec<(String, String)>);

impl Recorders {
    pub fn started(&mut self, identity: &str, name: &str) {
        // Сообщение повторяется каждые несколько секунд: повтор не должен дублировать строку.
        if !self.0.iter().any(|(known, _)| known == identity) {
            self.0.push((identity.to_string(), name.to_string()));
        }
    }

    /// Участник перестал писать или вышел из встречи.
    pub fn stopped(&mut self, identity: &str) {
        self.0.retain(|(known, _)| known != identity);
    }

    pub fn names(&self) -> Vec<String> {
        self.0.iter().map(|(_, name)| name.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_is_reliable_and_addressed_to_everyone() {
        let packet = message(Signal::Started, "Анна");
        assert_eq!(packet.topic.as_deref(), Some("recording_started"));
        assert_eq!(packet.payload, r#"{"name":"Анна"}"#.as_bytes());
        assert!(packet.reliable);
        assert_eq!(packet.destination_identities, Vec::new());
        assert_eq!(
            message(Signal::Stopped, "Анна").topic.as_deref(),
            Some("recording_stopped")
        );
    }

    #[test]
    fn own_message_round_trips() {
        for signal in [Signal::Started, Signal::Stopped] {
            let packet = message(signal, "Анна");
            assert_eq!(
                parse(packet.topic.as_deref(), &packet.payload, "Борис"),
                Some((signal, "Анна".to_string()))
            );
        }
    }

    #[test]
    fn foreign_messages_are_ignored() {
        assert_eq!(parse(None, b"", "Борис"), None);
        assert_eq!(parse(Some("chat"), r#"{"name":"Анна"}"#.as_bytes(), "Борис"), None);
        assert_eq!(parse(Some("recording"), r#"{"name":"Анна"}"#.as_bytes(), "Борис"), None);
    }

    #[test]
    fn unreadable_or_empty_body_falls_back_to_sender() {
        assert_eq!(
            parse(Some("recording_started"), b"not json", "Борис"),
            Some((Signal::Started, "Борис".to_string()))
        );
        let blank = r#"{"name":"  "}"#.as_bytes();
        assert_eq!(
            parse(Some("recording_started"), blank, "Борис"),
            Some((Signal::Started, "Борис".to_string()))
        );
    }

    #[test]
    fn recorders_keep_order_of_appearance_and_ignore_repeats() {
        let mut recorders = Recorders::default();
        recorders.started("b", "Борис");
        recorders.started("a", "Анна");
        recorders.started("b", "Борис");
        assert_eq!(recorders.names(), ["Борис", "Анна"]);
    }

    #[test]
    fn stopped_recorder_disappears_and_can_return() {
        let mut recorders = Recorders::default();
        recorders.started("a", "Анна");
        recorders.started("b", "Борис");
        recorders.stopped("a");
        assert_eq!(recorders.names(), ["Борис"]);
        recorders.started("a", "Анна");
        assert_eq!(recorders.names(), ["Борис", "Анна"]);
        recorders.stopped("nobody");
        assert_eq!(recorders.names(), ["Борис", "Анна"]);
    }
}
