//! Улучшенное шумоподавление (спека A9): DeepFilterNet 3 в собственной нити тракта.
//!
//! Модель нельзя переносить между потоками (не `Send`), а тракт живёт в tokio-задаче —
//! DFN работает в своей нити, в ней нет ничего, кроме модели. Нить создаётся при
//! включении тумблера и завершается при выключении, память освобождается. Тракт подаёт
//! кадры за интерфейс `EnhancedStage`, машина состояний `DfnFilter` ведёт прогрев,
//! задержку выхода и переходы без щелчков (спека A9, раздел 4).

use df::tract::{DfParams, DfTract, RuntimeParams};
use ndarray::Array2;

use crate::mic_tract::pcm_i16;

/// Кадр тракта, отсчётов (10 мс при 48 кГц) — размер, которого ждёт модель.
pub(crate) const FRAME: usize = 480;

/// Кадров прогрева модели (1 с): холодная модель первую секунду ослабляет голос до 9 дБ.
pub(crate) const WARMUP_FRAMES: usize = 100;
/// Кадров отставания выхода модели: кадр спектрального преобразования и заглядывание
/// вперёд на 2 кадра — выход кадра приходит на три вызова позже его подачи.
pub(crate) const LAG_FRAMES: usize = 3;

/// Уставка A9 — «две ступени до 30 дБ»: пороги ступеней приравнены, полосы «только
/// маска» нет — она и рубила голос на кадрах с оценкой SNR 20–30 дБ (спека A9, раздел 3).
/// Потолка ослабления нет (`atten_lim_db` 100), пост-фильтр выключен.
pub(crate) fn a9_runtime_params() -> RuntimeParams {
    RuntimeParams::default_with_ch(1).with_thresholds(-10.0, 30.0, 30.0)
}

/// Отсчёт i16 в нормализованный масштаб ±1: модель ждёт ±1, а не масштаб PCM тракта.
pub(crate) fn pcm_to_normalized(sample: i16) -> f32 {
    f32::from(sample) / 32768.0
}

/// Обратная конверсия с защитой от выхода за диапазон i16.
pub(crate) fn normalized_to_pcm(sample: f32) -> i16 {
    pcm_i16(sample * 32768.0)
}

/// Обёртка модели: кадр i16 в масштабе ±32768 → кадр i16.
pub(crate) struct DfEngine {
    tract: DfTract,
}

impl DfEngine {
    /// Создаёт модель DeepFilterNet3_onnx (вшита в бинарь, ~8 МБ) с уставкой A9.
    /// Занимает 0,11–0,19 с в release — потому живёт в собственной нити, не на пути звука.
    pub(crate) fn new() -> Result<Self, String> {
        let tract = DfTract::new(DfParams::default(), &a9_runtime_params())
            .map_err(|error| format!("модель не создалась: {error:#}"))?;
        Ok(Self { tract })
    }

    /// Чистит кадр. Вход и выход — в масштабе 16-бит PCM, как у остального тракта.
    pub(crate) fn process(&mut self, frame: &[i16; FRAME]) -> Result<[i16; FRAME], String> {
        let input = Array2::from_shape_fn((1, FRAME), |(_, i)| pcm_to_normalized(frame[i]));
        let mut output = Array2::<f32>::zeros((1, FRAME));
        self.tract
            .process(input.view(), output.view_mut())
            .map_err(|error| format!("кадр не обработался: {error:#}"))?;
        let mut enhanced = [0i16; FRAME];
        for (sample, &clean) in enhanced.iter_mut().zip(output.row(0)) {
            *sample = normalized_to_pcm(clean);
        }
        Ok(enhanced)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_is_two_stages_up_to_30_db() {
        // Уставка A9: (−10, 30, 30), потолок ослабления 100 = «нет», пост-фильтр выключен.
        let params = a9_runtime_params();
        assert_eq!(params.min_db_thresh, -10.0);
        assert_eq!(params.max_db_erb_thresh, 30.0);
        assert_eq!(params.max_db_df_thresh, 30.0, "порог второй ступени приравнен к первому");
        assert_eq!(params.atten_lim_db, 100.0, "потолка ослабления быть не должно");
        assert!(!params.post_filter, "пост-фильтр выключен");
    }

    #[test]
    fn pcm_scale_round_trip_is_exact() {
        // 32767 → 32767 (не 0,999…): масштаб ±1 туда и обратно точен (спека A9, раздел 9).
        assert_eq!(pcm_to_normalized(0), 0.0);
        assert_eq!(normalized_to_pcm(pcm_to_normalized(32767)), 32767);
        assert_eq!(normalized_to_pcm(pcm_to_normalized(-32768)), -32768);
        assert_eq!(normalized_to_pcm(pcm_to_normalized(1)), 1);
        assert_eq!(normalized_to_pcm(pcm_to_normalized(-1)), -1);
    }

    #[test]
    fn silence_stays_silence() {
        let mut engine = DfEngine::new().expect("модель создалась");
        let enhanced = engine.process(&[0i16; FRAME]).expect("кадр обработался");
        assert!(enhanced.iter().all(|&sample| sample == 0));
    }

    #[test]
    fn output_frame_keeps_the_length() {
        let mut engine = DfEngine::new().expect("модель создалась");
        let frame: [i16; FRAME] = std::array::from_fn(|i| ((i % 100) * 300) as i16 - 15_000);
        let enhanced = engine.process(&frame).expect("кадр обработался");
        assert_eq!(enhanced.len(), FRAME);
    }
}
