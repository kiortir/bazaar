//! Журнал входящего звука: раз в 5 секунд по каждому чужому микрофону в журнал уровня debug
//! идёт строка о потерях, джиттере и сокрытиях. По ней «глухой» голос разводится на сеть,
//! обработку и микрофон — не на слух.

use std::{collections::HashMap, time::Duration};

use livekit::{prelude::*, webrtc::stats::RtcStats};

/// Так часто журнал пишет строку по каждому чужому микрофону.
pub(crate) const INTERVAL: Duration = Duration::from_secs(5);
/// Столько ждётся статистика одного трека. Не дождавшись, журнал пропускает строку:
/// диагностика не должна задерживать встречу.
const STATS_TIMEOUT: Duration = Duration::from_secs(1);

/// Накопительные счётчики приёмника одного трека. Растут с первого пакета, поэтому первый
/// интервал — от нулей — равен всему, что принято с подписки.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counters {
    packets_received: u64,
    bytes_received: u64,
    /// Со знаком, как в статистике WebRTC.
    packets_lost: i64,
    concealed_samples: u64,
    concealment_events: u64,
}

/// Снимок приёмника: счётчики на момент замера и текущий джиттер.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Snapshot {
    counters: Counters,
    /// В секундах, как в статистике.
    jitter: f64,
}

/// Прирост счётчиков от одного снимка до другого.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Growth {
    packets: u64,
    bytes: u64,
    lost: i64,
    concealed_samples: u64,
    concealment_events: u64,
}

/// Вынимает из статистики трека счётчики входящего звука. Звука в статистике нет — нет и снимка.
fn snapshot(stats: &[RtcStats]) -> Option<Snapshot> {
    stats.iter().find_map(|stats| match stats {
        RtcStats::InboundRtp(stats) if stats.stream.kind == "audio" => Some(Snapshot {
            counters: Counters {
                packets_received: stats.received.packets_received,
                bytes_received: stats.inbound.bytes_received,
                packets_lost: stats.received.packets_lost,
                concealed_samples: stats.inbound.concealed_samples,
                concealment_events: stats.inbound.concealment_events,
            },
            jitter: stats.received.jitter,
        }),
        _ => None,
    })
}

/// Прирост от прежних счётчиков к новым. `None` — счётчики пошли вспять: приёмник создан заново
/// (трек переподписался), прирост за интервал не считается, а новые счётчики — новая точка отсчёта.
fn growth(previous: Counters, current: Counters) -> Option<Growth> {
    let went_backwards = current.packets_received < previous.packets_received
        || current.bytes_received < previous.bytes_received
        || current.packets_lost < previous.packets_lost
        || current.concealed_samples < previous.concealed_samples
        || current.concealment_events < previous.concealment_events;
    // Вычитание только в пройденной ветке: счётчики без знака, у пошедших вспять
    // разница переполнилась бы.
    if went_backwards {
        None
    } else {
        Some(Growth {
            packets: current.packets_received - previous.packets_received,
            bytes: current.bytes_received - previous.bytes_received,
            lost: current.packets_lost - previous.packets_lost,
            concealed_samples: current.concealed_samples - previous.concealed_samples,
            concealment_events: current.concealment_events - previous.concealment_events,
        })
    }
}

/// Строка журнала: прирост за интервал и текущий джиттер.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "инвариант: джиттер из статистики WebRTC неотрицателен и конечен, округлённые миллисекунды заведомо влезают в u64"
)]
fn line(name: &str, growth: Growth, jitter: f64) -> String {
    format!(
        "звук {name}: за {} с принято {} пакетов ({} КБ), потеряно {}, джиттер {} мс, \
         сокрыто {} отсчётов за {} событий",
        INTERVAL.as_secs(),
        growth.packets,
        growth.bytes / 1024,
        growth.lost,
        (jitter * 1000.0).round() as u64,
        growth.concealed_samples,
        growth.concealment_events
    )
}

/// Точки отсчёта по участникам. Чей микрофон ушёл, тот забывается: вернувшийся микрофон —
/// новый приёмник, и его первая строка снова считает от нулей.
#[derive(Default)]
pub(crate) struct Journal {
    baselines: HashMap<String, Counters>,
}

impl Journal {
    /// Пишет строку по каждому чужому микрофону, до которого достала статистика.
    pub(crate) async fn log(&mut self, room: &Room) {
        let mut present = Vec::new();
        for participant in room.remote_participants().into_values() {
            for publication in participant.track_publications().into_values() {
                let (TrackSource::Microphone, Some(RemoteTrack::Audio(track))) =
                    (publication.source(), publication.track())
                else {
                    continue;
                };
                // Статистики может не быть (у трека нет transceiver), и она может не собраться
                // вовремя: строки нет, ошибка не журналируется, точка отсчёта не тронута.
                let Ok(Ok(stats)) = tokio::time::timeout(STATS_TIMEOUT, track.get_stats()).await else {
                    continue;
                };
                let Some(snapshot) = snapshot(&stats) else { continue };
                let identity = participant.identity().to_string();
                present.push(identity.clone());
                let baseline = self.baselines.entry(identity).or_default();
                if let Some(growth) = growth(*baseline, snapshot.counters) {
                    log::debug!("{}", line(&participant.name(), growth, snapshot.jitter));
                }
                *baseline = snapshot.counters;
            }
        }
        self.baselines.retain(|identity, _| present.contains(identity));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counters(
        packets_received: u64,
        bytes_received: u64,
        packets_lost: i64,
        concealed_samples: u64,
        concealment_events: u64,
    ) -> Counters {
        Counters {
            packets_received,
            bytes_received,
            packets_lost,
            concealed_samples,
            concealment_events,
        }
    }

    /// Статистика трека в том виде, в каком её отдаёт WebRTC: кодек и входящий поток.
    fn stats(kind: &str, counters: Counters, jitter: f64) -> Vec<RtcStats> {
        serde_json::from_str(&format!(
            r#"[
                {{"id": "C0", "type": "codec", "payloadType": 111, "mimeType": "audio/opus"}},
                {{"id": "I1", "type": "inbound-rtp", "kind": "{kind}",
                  "packetsReceived": {}, "bytesReceived": {}, "packetsLost": {}, "jitter": {},
                  "concealedSamples": {}, "concealmentEvents": {}}}
            ]"#,
            counters.packets_received,
            counters.bytes_received,
            counters.packets_lost,
            jitter,
            counters.concealed_samples,
            counters.concealment_events
        ))
        .expect("статистика разбирается")
    }

    #[test]
    fn first_interval_counts_from_zero() {
        let current = counters(250, 42_000, 3, 960, 2);
        assert_eq!(
            growth(Counters::default(), current),
            Some(Growth {
                packets: 250,
                bytes: 42_000,
                lost: 3,
                concealed_samples: 960,
                concealment_events: 2
            })
        );
    }

    #[test]
    fn unchanged_counters_give_zero_growth() {
        let current = counters(250, 42_000, 3, 960, 2);
        assert_eq!(
            growth(current, current),
            Some(Growth {
                packets: 0,
                bytes: 0,
                lost: 0,
                concealed_samples: 0,
                concealment_events: 0
            })
        );
    }

    #[test]
    fn counters_going_backwards_mean_a_new_receiver() {
        let older = counters(250, 42_000, 3, 960, 2);
        // Любой счётчик меньше прежнего — приёмник новый, прироста за интервал нет.
        assert_eq!(growth(older, counters(240, 50_000, 4, 1000, 3)), None, "пакеты");
        assert_eq!(growth(older, counters(300, 41_000, 4, 1000, 3)), None, "байты");
        assert_eq!(growth(older, counters(300, 50_000, 2, 1000, 3)), None, "потери");
        assert_eq!(growth(older, counters(300, 50_000, 4, 959, 3)), None, "отсчёты");
        assert_eq!(growth(older, counters(300, 50_000, 4, 1000, 1)), None, "события");
    }

    #[test]
    fn loss_is_counted_while_packets_and_bytes_grow() {
        let previous = counters(250, 42_000, 3, 960, 2);
        let current = counters(501, 84_500, 7, 1920, 4);
        assert_eq!(
            growth(previous, current),
            Some(Growth {
                packets: 251,
                bytes: 42_500,
                lost: 4,
                concealed_samples: 960,
                concealment_events: 2
            })
        );
    }

    #[test]
    fn snapshot_takes_the_audio_stream_with_its_current_jitter() {
        let current = counters(250, 42_000, 3, 960, 2);
        assert_eq!(
            snapshot(&stats("audio", current, 0.003)),
            Some(Snapshot {
                counters: current,
                jitter: 0.003
            })
        );
        assert_eq!(
            snapshot(&stats("video", current, 0.003)),
            None,
            "экран журналом не считается"
        );
        assert_eq!(snapshot(&[]), None, "пустой отчёт");
    }

    #[test]
    fn line_reports_the_interval_and_the_current_jitter() {
        let growth = Growth {
            packets: 250,
            bytes: 42_000,
            lost: 0,
            concealed_samples: 0,
            concealment_events: 0,
        };
        assert_eq!(
            line("Анна", growth, 0.0031),
            "звук Анна: за 5 с принято 250 пакетов (41 КБ), потеряно 0, джиттер 3 мс, сокрыто 0 отсчётов за 0 событий"
        );
        // Прирост нулевой, а джиттер — какой есть сейчас.
        let still = Growth {
            packets: 0,
            bytes: 0,
            lost: 0,
            concealed_samples: 0,
            concealment_events: 0,
        };
        assert_eq!(
            line("Анна", still, 0.0176),
            "звук Анна: за 5 с принято 0 пакетов (0 КБ), потеряно 0, джиттер 18 мс, сокрыто 0 отсчётов за 0 событий"
        );
    }
}
