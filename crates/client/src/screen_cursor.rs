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
pub fn encode(seq: u32, visible: bool, x: f32, y: f32) -> Vec<u8> {
    let mut out = Vec::with_capacity(13);
    out.extend_from_slice(&seq.to_le_bytes());
    out.push(u8::from(visible));
    out.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(&y.to_le_bytes());
    out
}

/// Разбор пакета; чужой или битый — `None`.
pub fn parse(bytes: &[u8]) -> Option<Sample> {
    if bytes.len() != 13 {
        return None;
    }
    Some(Sample {
        seq: u32::from_le_bytes(bytes[..4].try_into().expect("длина проверена")),
        visible: bytes[4] & 1 == 1,
        x: f32::from_le_bytes(bytes[5..9].try_into().expect("длина проверена")),
        y: f32::from_le_bytes(bytes[9..13].try_into().expect("длина проверена")),
    })
}

#[derive(Debug, Default)]
pub struct CursorState {
    entries: Mutex<HashMap<String, Sample>>,
}

impl CursorState {
    /// Принимает новейший образец отправителя. Устаревший по `seq` (Lossy-канал не
    /// гарантирует порядок) — отброс: возвращает `false` и не трогает хранящееся.
    pub fn update(&self, identity: &str, sample: Sample) -> bool {
        let mut entries = self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match entries.get(identity) {
            Some(current) if !newer(sample.seq, current.seq) => return false,
            _ => {}
        }
        entries.insert(identity.to_string(), sample);
        true
    }

    /// Последний образец отправителя.
    pub fn get(&self, identity: &str) -> Option<Sample> {
        self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(identity).copied()
    }

    /// Отправитель вышел или приём его экрана сброшен: курсор больше не рисуют.
    pub fn forget(&self, identity: &str) {
        self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(identity);
    }

    /// Все образцы: переподключение зрителя.
    pub fn clear(&self) {
        self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    }
}

/// `candidate` старше `current` по кольцу u32: разница вперёд меньше половины круга.
fn newer(candidate: u32, current: u32) -> bool {
    candidate != current && candidate.wrapping_sub(current) < u32::MAX / 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_round_trips() {
        let bytes = encode(7, true, 0.25, 0.75);
        assert_eq!(bytes.len(), 13, "seq 4 + flags 1 + x 4 + y 4");
        assert_eq!(parse(&bytes), Some(Sample { seq: 7, visible: true, x: 0.25, y: 0.75 }));
        assert_eq!(parse(&encode(u32::MAX, false, -1.0, 2.5)), Some(Sample { seq: u32::MAX, visible: false, x: -1.0, y: 2.5 }));
    }

    #[test]
    fn garbage_is_rejected() {
        assert_eq!(parse(b""), None, "пусто");
        assert_eq!(parse(&[0u8; 12]), None, "меньше пакета");
        assert_eq!(parse(&[0u8; 14]), None, "больше пакета");
        assert_eq!(parse(&[0u8; 13]), Some(Sample { seq: 0, visible: false, x: 0.0, y: 0.0 }), "нулевой пакет валиден");
    }

    #[test]
    fn visibility_is_bit_zero_and_other_bits_are_ignored() {
        let mut bytes = encode(1, true, 0.0, 0.0);
        bytes[4] = 0b0000_0010; // чужой бит — не видимость
        assert_eq!(parse(&bytes).expect("пакет разобран").visible, false);
        bytes[4] = 0b0000_0011; // бит 0 среди прочих
        assert_eq!(parse(&bytes).expect("пакет разобран").visible, true);
    }

    #[test]
    fn state_accepts_only_newer_samples_per_sender() {
        let state = CursorState::default();
        assert!(state.update("a", Sample { seq: 5, visible: true, x: 0.1, y: 0.1 }));
        assert_eq!(state.get("a").expect("образец хранится").seq, 5);
        // Перестановка Lossy-каналом: устаревший и тот же — отброс.
        assert!(!state.update("a", Sample { seq: 4, visible: false, x: 0.2, y: 0.2 }));
        assert!(!state.update("a", Sample { seq: 5, visible: false, x: 0.2, y: 0.2 }));
        assert_eq!(state.get("a").expect("образец не тронут").x, 0.1);
        // Чужие отправители не мешают.
        assert!(state.update("b", Sample { seq: 1, visible: true, x: 0.3, y: 0.3 }));
        // Первый образец принимается любым номером.
        assert!(state.update("c", Sample { seq: 9_000, visible: true, x: 0.0, y: 0.0 }));
    }

    #[test]
    fn seq_order_survives_wrap() {
        let state = CursorState::default();
        assert!(state.update("a", Sample { seq: u32::MAX - 2, visible: true, x: 0.0, y: 0.0 }));
        assert!(state.update("a", Sample { seq: 1, visible: true, x: 0.1, y: 0.1 }), "через переполнение номер старше");
        assert!(!state.update("a", Sample { seq: u32::MAX - 1, visible: true, x: 0.2, y: 0.2 }), "устаревший до переполнения");
    }

    #[test]
    fn forget_and_clear_drop_entries() {
        let state = CursorState::default();
        state.update("a", Sample { seq: 1, visible: true, x: 0.0, y: 0.0 });
        state.update("b", Sample { seq: 1, visible: true, x: 0.0, y: 0.0 });
        state.forget("a");
        assert_eq!(state.get("a"), None, "показывающий вышел или приём сброшен");
        assert!(state.get("b").is_some());
        state.clear();
        assert_eq!(state.get("b"), None);
    }
}
