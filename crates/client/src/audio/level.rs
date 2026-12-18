//! Индикатор микрофона в лобби и комнате.

use std::sync::{Mutex, PoisonError};

use crate::ui::widgets::frame_level;

/// За 100 кадров по 10 мс уровень падает от максимума до нуля.
const DECAY: f32 = 0.01;

/// Тракт учитывает каждый кадр сразу. Даже если окно свёрнуто и не опрашивает
/// индикатор, здесь остаются только уровень и признак поступления звука.
#[derive(Default)]
pub(crate) struct LevelMeter(Mutex<Reading>);

#[derive(Default)]
struct Reading {
    level: f32,
    updated: bool,
}

impl LevelMeter {
    pub(crate) fn push(&self, samples: &[i16]) {
        let fresh = frame_level(samples);
        let mut reading = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        reading.level = fresh.max(reading.level - DECAY);
        reading.updated = true;
    }

    /// Если захват перестал выдавать кадры, шкала продолжает гаснуть при опросе.
    pub(crate) fn poll(&self) -> f32 {
        let mut reading = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !reading.updated {
            reading.level = (reading.level - DECAY).max(0.0);
        }
        reading.updated = false;
        reading.level
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peak_decays_once_per_frame_and_keeps_fading_if_capture_stops() {
        let meter = LevelMeter::default();
        assert_eq!(meter.poll(), 0.0);
        meter.push(&[i16::MAX; 480]);
        let peak = meter.poll();
        assert!(peak > 0.99);
        meter.push(&[0; 480]);
        assert_eq!(meter.poll(), peak - DECAY);
        assert_eq!(meter.poll(), peak - DECAY - DECAY);
        for _ in 0..100 {
            meter.poll();
        }
        assert_eq!(meter.poll(), 0.0);
    }
}
