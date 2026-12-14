//! Курсор показа отдельным слоем: пакет по каналу данных и состояние у зрителя.
//!
//! Показывающий шлёт позицию и видимость курсора Lossy-пакетами (топик `screen_cursor`,
//! `reliable: false`) — потери и перестановка пакетов нормальны, порядком правит `seq`.
//! Координаты нормализованы к источнику показа (0…1), поэтому не зависят ни от уменьшения
//! кадра, ни от размеров окна зрителя. Спека: 2026-11-26-kiotalk-v3-cursor-layer-design.md.

use std::{collections::HashMap, sync::Mutex};

pub const TOPIC: &str = "screen_cursor";

/// Образец позиции курсора показывающего: порядковый номер, видимость и координаты
/// в долях источника показа.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub seq: u32,
    pub visible: bool,
    pub x: f32,
    pub y: f32,
}

/// Пакет курсора: little-endian, 13 байт — `seq: u32`, `flags: u8` (бит 0 — видимость),
/// `x: f32`, `y: f32`. Нормализованные координаты вне 0…1 корректны (курсор мог выйти
/// за границу источника на пиксель): зритель рисует по ним, видимость правит флаг.
#[must_use]
pub fn encode(seq: u32, visible: bool, x: f32, y: f32) -> Vec<u8> {
    let mut out = Vec::with_capacity(13);
    out.extend_from_slice(&seq.to_le_bytes());
    out.push(u8::from(visible));
    out.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(&y.to_le_bytes());
    out
}

/// Разбор пакета; чужой или битый — `None`.
///
/// # Panics
///
/// Нарезки не паникуют на честном входе: длина проверена выше — разворачивания ниже
/// охраняют инвариант.
#[must_use]
pub fn parse(bytes: &[u8]) -> Option<Sample> {
    if bytes.len() != 13 {
        return None;
    }
    #[expect(
        clippy::expect_used,
        reason = "длина входа проверена выше (13 байт): нарезки точно по размеру u32 и f32, разворачивание — инвариант"
    )]
    let sample = Sample {
        seq: u32::from_le_bytes(bytes[..4].try_into().expect("длина проверена")),
        visible: bytes[4] & 1 == 1,
        x: f32::from_le_bytes(bytes[5..9].try_into().expect("длина проверена")),
        y: f32::from_le_bytes(bytes[9..13].try_into().expect("длина проверена")),
    };
    Some(sample)
}

#[derive(Debug, Default)]
pub struct CursorState {
    entries: Mutex<HashMap<String, (Sample, Instant)>>,
}

impl CursorState {
    /// Принимает новейший образец отправителя. Устаревший по `seq` (Lossy-канал не
    /// гарантирует порядок) — отброс: возвращает `false` и не трогает хранящееся.
    /// Запись старше `STALE` считается умершей и любой образец принимается.
    pub fn update(&self, identity: &str, sample: Sample, now: Instant) -> bool {
        let mut entries = self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let fresh = match entries.get(identity) {
            Some((current, at)) if now.duration_since(*at) < STALE => newer(sample.seq, current.seq),
            _ => true,
        };
        if fresh {
            entries.insert(identity.to_string(), (sample, now));
        }
        fresh
    }

    /// Последний образец отправителя; запись старше `STALE` не отдаётся.
    pub fn get(&self, identity: &str, now: Instant) -> Option<Sample> {
        let entries = self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (sample, at) = entries.get(identity)?;
        (now.duration_since(*at) < STALE).then_some(*sample)
    }

    /// Отправитель вышел или приём его экрана сброшен: курсор больше не рисуют.
    pub fn forget(&self, identity: &str) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(identity);
    }

    /// Все образцы: переподключение зрителя.
    pub fn clear(&self) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

/// `candidate` новее `current` по кольцу u32: разница вперёд меньше половины круга.
fn newer(candidate: u32, current: u32) -> bool {
    candidate != current && candidate.wrapping_sub(current) < u32::MAX / 2
}

use std::time::{Duration, Instant};

/// Столько образец может молчать: дольше — курсор прячется (потери или остановившийся отправитель).
const ALIVE: Duration = Duration::from_secs(1);
/// Запись старше этого считается умершей: отправитель перезапустился или событие сброса
/// потеряно; новый образец принимается любым seq. Значение совпадает с зрительским ALIVE.
const STALE: Duration = Duration::from_secs(1);
/// Постоянная времени сглаживания: подтягивание позиции к цели.
const TAU: f32 = 0.04;
/// Дальше этого (в долях ширины кадра, по любой оси) новый образец — перенос, не движение.
const SNAP: f32 = 0.05;

/// Курсор на экране зрителя: нарисованная позиция и её подтягивание к новейшему образцу.
/// Живёт в окне; состояние отправителей приходит из `CursorState` сессии.
#[derive(Default)]
pub struct CursorView {
    /// Чей курсор рисуется: при смене показывающего состояние обнуляется.
    identity: Option<String>,
    /// Нарисованная позиция, доли источника.
    pos: (f32, f32),
    /// Последний принятый образец.
    sample: Option<Sample>,
    /// Момент его приёма.
    at: Option<Instant>,
    /// Момент предыдущего тика: шаг сглаживания.
    last_tick: Option<Instant>,
}

impl CursorView {
    /// Забирает свежий образец зрителя. Первый образец нового показывающего и далёкий
    /// скачок переносят позицию мгновенно; близкие обновления оставляют сглаживание.
    pub fn observe(&mut self, identity: Option<&str>, state: &CursorState) {
        let identity = identity.map(str::to_string);
        if self.identity != identity {
            let sample = identity.as_deref().and_then(|id| state.get(id, Instant::now()));
            let pos = sample.map_or((0.0, 0.0), |sample| (sample.x, sample.y));
            *self = Self {
                identity,
                pos,
                sample,
                at: sample.map(|_| Instant::now()),
                last_tick: None,
            };
            return;
        }
        let Some(sample) = self.identity.as_deref().and_then(|id| state.get(id, Instant::now())) else {
            // Образца у текущего показывающего нет (выход, сброс приёма): скрыть.
            self.sample = None;
            self.at = None;
            return;
        };
        let fresh = self.sample.as_ref() != Some(&sample);
        if fresh {
            let jumped = (sample.x - self.pos.0).abs() > SNAP || (sample.y - self.pos.1).abs() > SNAP;
            if jumped || self.sample.is_none() {
                self.pos = (sample.x, sample.y);
            }
            self.sample = Some(sample);
            self.at = Some(Instant::now());
        }
    }

    /// Позиция курсора для этого кадра отрисовки; `None` — рисовать нечего.
    pub fn tick(&mut self, now: Instant) -> Option<(f32, f32)> {
        let sample = self.sample?;
        if !sample.visible {
            return None;
        }
        let at = self.at?;
        if now.duration_since(at) > ALIVE {
            return None;
        }
        let dt = now.duration_since(self.last_tick.unwrap_or(now)).as_secs_f32();
        self.last_tick = Some(now);
        let pull = 1.0 - (-dt / TAU).exp();
        self.pos.0 += (sample.x - self.pos.0) * pull;
        self.pos.1 += (sample.y - self.pos.1) * pull;
        Some(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_round_trips() {
        let bytes = encode(7, true, 0.25, 0.75);
        assert_eq!(bytes.len(), 13, "seq 4 + flags 1 + x 4 + y 4");
        assert_eq!(
            parse(&bytes),
            Some(Sample {
                seq: 7,
                visible: true,
                x: 0.25,
                y: 0.75
            })
        );
        assert_eq!(
            parse(&encode(u32::MAX, false, -1.0, 2.5)),
            Some(Sample {
                seq: u32::MAX,
                visible: false,
                x: -1.0,
                y: 2.5
            })
        );
    }

    #[test]
    fn garbage_is_rejected() {
        assert_eq!(parse(b""), None, "пусто");
        assert_eq!(parse(&[0u8; 12]), None, "меньше пакета");
        assert_eq!(parse(&[0u8; 14]), None, "больше пакета");
        assert_eq!(
            parse(&[0u8; 13]),
            Some(Sample {
                seq: 0,
                visible: false,
                x: 0.0,
                y: 0.0
            }),
            "нулевой пакет валиден"
        );
    }

    #[test]
    fn visibility_is_bit_zero_and_other_bits_are_ignored() {
        let mut bytes = encode(1, true, 0.0, 0.0);
        bytes[4] = 0b0000_0010; // чужой бит — не видимость
        assert!(!parse(&bytes).expect("пакет разобран").visible);
        bytes[4] = 0b0000_0011; // бит 0 среди прочих
        assert!(parse(&bytes).expect("пакет разобран").visible);
    }

    #[test]
    #[expect(clippy::float_cmp, reason = "координата хранится без изменения")]
    fn state_accepts_only_newer_samples_per_sender() {
        let state = CursorState::default();
        let now = Instant::now();
        assert!(state.update(
            "a",
            Sample {
                seq: 5,
                visible: true,
                x: 0.1,
                y: 0.1
            },
            now
        ));
        assert_eq!(state.get("a", now).expect("образец хранится").seq, 5);
        // Перестановка Lossy-каналом: устаревший и тот же — отброс.
        assert!(!state.update(
            "a",
            Sample {
                seq: 4,
                visible: false,
                x: 0.2,
                y: 0.2
            },
            now
        ));
        assert!(!state.update(
            "a",
            Sample {
                seq: 5,
                visible: false,
                x: 0.2,
                y: 0.2
            },
            now
        ));
        assert_eq!(state.get("a", now).expect("образец не тронут").x, 0.1);
        // Чужие отправители не мешают.
        assert!(state.update(
            "b",
            Sample {
                seq: 1,
                visible: true,
                x: 0.3,
                y: 0.3
            },
            now
        ));
        // Первый образец принимается любым номером.
        assert!(state.update(
            "c",
            Sample {
                seq: 9_000,
                visible: true,
                x: 0.0,
                y: 0.0
            },
            now
        ));
    }

    #[test]
    fn seq_order_survives_wrap() {
        let state = CursorState::default();
        let now = Instant::now();
        assert!(state.update(
            "a",
            Sample {
                seq: u32::MAX - 2,
                visible: true,
                x: 0.0,
                y: 0.0
            },
            now
        ));
        assert!(
            state.update(
                "a",
                Sample {
                    seq: 1,
                    visible: true,
                    x: 0.1,
                    y: 0.1
                },
                now
            ),
            "через переполнение номер старше"
        );
        assert!(
            !state.update(
                "a",
                Sample {
                    seq: u32::MAX - 1,
                    visible: true,
                    x: 0.2,
                    y: 0.2
                },
                now
            ),
            "устаревший до переполнения"
        );
    }

    #[test]
    fn forget_and_clear_drop_entries() {
        let state = CursorState::default();
        let now = Instant::now();
        state.update(
            "a",
            Sample {
                seq: 1,
                visible: true,
                x: 0.0,
                y: 0.0,
            },
            now,
        );
        state.update(
            "b",
            Sample {
                seq: 1,
                visible: true,
                x: 0.0,
                y: 0.0,
            },
            now,
        );
        state.forget("a");
        assert_eq!(state.get("a", now), None, "показывающий вышел или приём сброшен");
        assert!(state.get("b", now).is_some());
        state.clear();
        assert_eq!(state.get("b", now), None);
    }

    #[test]
    #[expect(clippy::float_cmp, reason = "координата хранится без изменения")]
    fn stale_entry_accepts_any_seq_after_a_second() {
        let state = CursorState::default();
        let now1 = Instant::now();
        state.update("a", at(100, 0.5, 0.5), now1);
        // Показ перезапустился (seq начался с малого), запись успела протухнуть: её seq
        // больше не отбрасывает новые пакеты.
        let now2 = now1 + Duration::from_secs(2);
        assert!(
            state.update("a", at(1, 0.6, 0.6), now2),
            "протухшая запись принимает любой seq"
        );
        assert_eq!(state.get("a", now2).expect("свежий образец хранится").x, 0.6);
    }

    #[test]
    fn stale_entry_is_not_served() {
        let state = CursorState::default();
        let now1 = Instant::now();
        state.update("a", at(9, 0.5, 0.5), now1);
        assert_eq!(
            state.get("a", now1 + Duration::from_millis(500)).map(|s| s.x),
            Some(0.5)
        );
        assert_eq!(
            state.get("a", now1 + Duration::from_secs(2)),
            None,
            "протухшая запись не отдаётся"
        );
    }

    /// Образец с полями по умолчанию: видимый, в точке (x, y).
    fn at(seq: u32, x: f32, y: f32) -> Sample {
        Sample {
            seq,
            visible: true,
            x,
            y,
        }
    }

    #[test]
    fn first_sample_snaps_and_is_drawn() {
        let state = CursorState::default();
        state.update("a", at(1, 0.5, 0.5), Instant::now());
        let mut view = CursorView::default();
        view.observe(Some("a"), &state);
        assert_eq!(
            view.tick(Instant::now()),
            Some((0.5, 0.5)),
            "первый образец — мгновенный перенос"
        );
    }

    #[test]
    fn nothing_without_a_sample_or_outside_watching() {
        let state = CursorState::default();
        let mut view = CursorView::default();
        assert_eq!(view.tick(Instant::now()), None, "образцов нет");
        state.update("a", at(1, 0.5, 0.5), Instant::now());
        view.observe(Some("a"), &state);
        assert_eq!(view.tick(Instant::now()), Some((0.5, 0.5)));
        // «Смотрю» сменился на нового показывающего без образцов: рисовать нечего.
        view.observe(None, &state);
        assert_eq!(
            view.tick(Instant::now()),
            None,
            "курсор скрыт после смены показывающего"
        );
    }

    #[test]
    fn invisible_sample_hides_immediately() {
        let state = CursorState::default();
        state.update("a", at(1, 0.5, 0.5), Instant::now());
        let mut view = CursorView::default();
        view.observe(Some("a"), &state);
        assert_eq!(view.tick(Instant::now()), Some((0.5, 0.5)));
        state.update(
            "a",
            Sample {
                seq: 2,
                visible: false,
                x: 0.5,
                y: 0.5,
            },
            Instant::now(),
        );
        view.observe(Some("a"), &state);
        assert_eq!(
            view.tick(Instant::now()),
            None,
            "курсор системы скрыт — и у зрителя скрыт"
        );
    }

    #[test]
    fn movement_is_smoothed_toward_the_target() {
        let state = CursorState::default();
        state.update("a", at(1, 0.0, 0.0), Instant::now());
        let mut view = CursorView::default();
        view.observe(Some("a"), &state);
        let mut now = Instant::now();
        assert_eq!(view.tick(now), Some((0.0, 0.0)));
        // Цель уехала в пределах порога скачка: позиция подтягивается, не переносится.
        state.update("a", at(2, 0.04, 0.0), Instant::now());
        view.observe(Some("a"), &state);
        now += Duration::from_millis(16);
        let (x, _) = view.tick(now).expect("курсор виден");
        assert!(x > 0.0 && x < 0.04, "позиция между старой и целью: {x}");
        // Достаточно тиков — позиция сходится к цели (50×16 мс = 800 мс, в пределах
        // секунды тишины, иначе врато ALIVE спрячет курсор раньше сходимости).
        for _ in 0..50 {
            now += Duration::from_millis(16);
            view.tick(now);
        }
        let (x, _) = view.tick(now).expect("курсор виден");
        assert!((x - 0.04).abs() < 1e-3, "позиция сошлась к цели: {x}");
    }

    #[test]
    fn jump_beyond_threshold_is_instant() {
        let state = CursorState::default();
        state.update("a", at(1, 0.1, 0.1), Instant::now());
        let mut view = CursorView::default();
        view.observe(Some("a"), &state);
        let now = Instant::now();
        view.tick(now);
        state.update("a", at(2, 0.9, 0.1), Instant::now());
        view.observe(Some("a"), &state);
        assert_eq!(
            view.tick(now + Duration::from_millis(1)),
            Some((0.9, 0.1)),
            "далёкий скачок переносится"
        );
    }

    #[test]
    fn stale_sample_hides_after_a_second_of_silence() {
        let state = CursorState::default();
        state.update("a", at(1, 0.5, 0.5), Instant::now());
        let mut view = CursorView::default();
        view.observe(Some("a"), &state);
        let now = Instant::now();
        assert_eq!(view.tick(now), Some((0.5, 0.5)));
        assert_eq!(
            view.tick(now + Duration::from_millis(900)),
            Some((0.5, 0.5)),
            "пока жив — рисуется"
        );
        assert_eq!(
            view.tick(now + Duration::from_millis(1100)),
            None,
            "тишина дольше секунды — скрыт"
        );
    }

    #[test]
    fn switching_presenter_resets_the_drawn_position() {
        let state = CursorState::default();
        state.update("a", at(1, 0.9, 0.9), Instant::now());
        state.update("b", at(3, 0.1, 0.1), Instant::now());
        let mut view = CursorView::default();
        view.observe(Some("a"), &state);
        let now = Instant::now();
        assert_eq!(view.tick(now), Some((0.9, 0.9)));
        view.observe(Some("b"), &state);
        assert_eq!(
            view.tick(now),
            Some((0.1, 0.1)),
            "чужая позиция не переехала по экрану: перенос"
        );
    }
}

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        /// Проводка сохраняет сэмпл в точности, бит в бит (NaN и ±0 включительно).
        #[test]
        fn roundtrip_preserves_the_sample(
            seq in any::<u32>(),
            visible in any::<bool>(),
            x in any::<f32>(),
            y in any::<f32>(),
        ) {
            let parsed = parse(&encode(seq, visible, x, y)).expect("свой пакет читается");
            prop_assert_eq!(parsed.seq, seq);
            prop_assert_eq!(parsed.visible, visible);
            prop_assert_eq!(parsed.x.to_bits(), x.to_bits());
            prop_assert_eq!(parsed.y.to_bits(), y.to_bits());
        }

        /// Мусор любой длины не паникует: `None` или разобранный сэмпл.
        #[test]
        fn garbage_is_rejected_without_panicking(bytes in proptest::collection::vec(any::<u8>(), 0..64)) {
            let _ = parse(&bytes);
        }

        /// Грань ровно одна — длина: все 13-байтовые последовательности разбираются.
        #[test]
        fn every_13_bytes_is_a_sample(bytes in proptest::collection::vec(any::<u8>(), 13..=13)) {
            prop_assert!(parse(&bytes).is_some());
        }
    }
}
