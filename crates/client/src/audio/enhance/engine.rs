//! Обёртка модели `DeepFilterNet` 3: создание (модель вшита в бинарь) и обработка кадра.

use df::tract::{DfParams, DfTract};
use ndarray::Array2;

use super::{FRAME, a9_runtime_params, normalized_to_pcm, pcm_to_normalized};

/// Обёртка модели: кадр i16 в масштабе ±32768 → кадр i16.
pub struct DfEngine {
    tract: DfTract,
}

impl DfEngine {
    /// Создаёт модель `DeepFilterNet3_onnx` (вшита в бинарь, ~8 МБ) с уставкой A9.
    /// Занимает 0,11–0,19 с в release — потому живёт в собственной нити, не на пути звука.
    ///
    /// # Errors
    ///
    /// `Err` — модель не собралась tract'ом: вшитый ресурс не загрузился.
    pub fn new() -> Result<Self, String> {
        let tract = DfTract::new(DfParams::default(), &a9_runtime_params())
            .map_err(|error| format!("модель не создалась: {error:#}"))?;
        Ok(Self { tract })
    }

    /// Чистит кадр. Вход и выход — в масштабе 16-бит PCM, как у остального тракта.
    ///
    /// # Errors
    ///
    /// `Err` — tract не обработал кадр: внутренняя ошибка исполнения плана модели.
    pub fn process(&mut self, frame: &[i16; FRAME]) -> Result<[i16; FRAME], String> {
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
