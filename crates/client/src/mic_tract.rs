//! Свой тракт микрофона: WASAPI-захват → RNNoise (по переключателю) → `NativeAudioSource`.
//!
//! Захват и выдача разнесены: `capture.rs` открывает устройство и отдаёт поток кадров
//! 48 кГц моно, этот модуль режет поток на кадры по 480 отсчётов (10 мс), при включённом
//! шумоподавлении прогоняет через RNNoise и подаёт в источник SDK (`RtcAudioSource::Native`).
//! Встроенная обработка SDK у источника выключена — из-за неё глухли середины слов (ворота A1).
//! Обработанные кадры уходят копией писателю записи: в записи то, что услышали участники.

use nnnoiseless::DenoiseState;

/// Отсчёт i16 в масштабе 16-бит PCM: фильтр ждёт ±32768, а не нормализованный float.
pub(crate) fn pcm_f32(sample: i16) -> f32 {
    f32::from(sample)
}

/// Обратная конверсия с защитой от выхода за диапазон i16 и от шума округления.
pub(crate) fn pcm_i16(sample: f32) -> i16 {
    sample.round().clamp(-32768.0, 32767.0) as i16
}

/// Собирает поток захвата в кадры ровно по 480 отсчётов.
#[derive(Default)]
pub(crate) struct FrameAssembler {
    /// Остаток потока, меньший кадра.
    tail: Vec<i16>,
}

impl FrameAssembler {
    pub(crate) fn push(&mut self, samples: &[i16]) {
        self.tail.extend_from_slice(samples);
    }

    pub(crate) fn next_frame(&mut self) -> Option<[i16; 480]> {
        if self.tail.len() < 480 {
            return None;
        }
        let frame: [i16; 480] = self.tail[..480].try_into().expect("длина проверена");
        self.tail.drain(..480);
        Some(frame)
    }
}

/// Кадр через RNNoise; выключено — вход проходит без изменений. Вероятность речи,
/// которую возвращает фильтр, не используется (гейт A5 отложен).
pub(crate) fn process_frame(frame: &[i16; 480], enabled: bool, denoise: &mut DenoiseState<'static>) -> Vec<i16> {
    if !enabled {
        return frame.to_vec();
    }
    let input: [f32; 480] = frame.map(pcm_f32);
    let mut output = [0f32; 480];
    denoise.process_frame(&mut output, &input);
    output.iter().map(|&sample| pcm_i16(sample)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_conversions_are_exact() {
        // Масштаб 16-бит PCM: 32767 -> 32767.0, не 0.999… (спайк: фильтр ждёт именно этот масштаб).
        assert_eq!(pcm_f32(0), 0.0);
        assert_eq!(pcm_f32(32767), 32767.0);
        assert_eq!(pcm_f32(-32768), -32768.0);
        assert_eq!(pcm_i16(0.0), 0);
        assert_eq!(pcm_i16(32767.0), 32767);
        assert_eq!(pcm_i16(-32768.0), -32768);
    }

    #[test]
    fn pcm_i16_clamps_and_rounds() {
        assert_eq!(pcm_i16(40_000.0), 32767);
        assert_eq!(pcm_i16(-40_000.0), -32768);
        assert_eq!(pcm_i16(16383.6), 16384);
        assert_eq!(pcm_i16(-0.4), 0);
    }

    #[test]
    fn assembler_collects_frames_in_order() {
        // 100 отсчётов мало для кадра; после добавления до 480+480 — два кадра по порядку.
        let mut assembler = FrameAssembler::default();
        assert!(assembler.next_frame().is_none(), "пусто на входе — кадров нет");
        assembler.push(&(0..100).collect::<Vec<_>>());
        assert!(assembler.next_frame().is_none(), "хвост ждёт дополнения");
        assembler.push(&(100..100 + 480 + 480).collect::<Vec<_>>());
        assert_eq!(assembler.next_frame().unwrap().to_vec(), (0..480).collect::<Vec<_>>());
        assert_eq!(assembler.next_frame().unwrap().to_vec(), (480..480 + 480).collect::<Vec<_>>());
        assert!(assembler.next_frame().is_none(), "осталось 100 отсчётов — не кадр");
    }

    #[test]
    fn bypass_returns_input_unchanged() {
        let frame: [i16; 480] = std::array::from_fn(|i| (i % 100) as i16 * 100 - 5000);
        let mut denoise = DenoiseState::new();
        assert_eq!(process_frame(&frame, false, &mut denoise), frame.to_vec());
    }

    #[test]
    fn silence_stays_silence() {
        let frame = [0i16; 480];
        let mut denoise = DenoiseState::new();
        assert!(process_frame(&frame, true, &mut denoise).iter().all(|&sample| sample == 0));
    }

    /// Детерминированный белый шум в масштабе PCM: xorshift64 с фиксированным зерном —
    /// результат одинаковый на каждом прогоне, внешних генераторов случайности нет.
    fn noise_samples(count: usize) -> Vec<i16> {
        let mut state: u64 = 0x9E3779B97F4A7C15;
        (0..count)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (((state >> 33) as f64 / (u64::MAX >> 1) as f64 - 1.0) * 16_000.0) as i16
            })
            .collect()
    }

    #[test]
    fn noise_is_attenuated_by_the_filter() {
        // Стационарный шум — не речь: RNNoise ослабляет его заметно. Якорь активности фильтра
        // на масштабе ±32768: на нормализованном сигнале он «молчит» (спайк 2026-11-25);
        // чистый тон фильтр классифицирует как речь и не трогает — замер при исполнении шага 9.
        let mut denoise = DenoiseState::new();
        let noise = noise_samples(30 * 480);
        let mut power_in = 0.0f64;
        let mut power_out = 0.0f64;
        let mut count = 0usize;
        for step in 0..30 {
            let frame: [i16; 480] = std::array::from_fn(|i| noise[step * 480 + i]);
            let out = process_frame(&frame, true, &mut denoise);
            if step >= 10 {
                power_in += frame.iter().map(|&s| (s as f64).powi(2)).sum::<f64>();
                power_out += out.iter().map(|&s| (s as f64).powi(2)).sum::<f64>();
                count += 480;
            }
        }
        // Выход не громче половины входа по среднеквадратичному уровню (−6 дБ).
        assert!(power_out <= power_in / 4.0, "RMS выхода {} против входа {} ({} отсчётов)",
            (power_out / count as f64).sqrt(), (power_in / count as f64).sqrt(), count);
    }
}
