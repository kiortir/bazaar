//! Бенчи горячих путей аудио (`OPEN_WORK`, «Инструментальные практики»): кадр
//! улучшенного шумоподавления (`DeepFilterNet` 3), кадр `RNNoise`, ресемплер
//! 44,1 кГц → 48 кГц. Прогон: `cargo bench -p kiotalk-client`.
#![expect(
    clippy::expect_used,
    reason = "бенч разворачивает ошибки настройки, как тесты крейта (conventions, §19)"
)]

use criterion::{Criterion, criterion_group, criterion_main};
use kiotalk_client::audio::capture::Resampler;
use kiotalk_client::audio::enhance::FRAME;
use kiotalk_client::audio::enhance::engine::DfEngine;
use kiotalk_client::audio::tract::process_frame;
use nnnoiseless::DenoiseState;

/// Кадр DFN через модель. Модель грузится один раз (`new` — 0,11–0,19 с в
/// release), замеряется только обработка кадра — бюджет кадра A9.
fn bench_dfn_frame(c: &mut Criterion) {
    let mut engine = DfEngine::new().expect("модель создалась");
    // Синтетический кадр, как в тестах движка (`audio/enhance/tests.rs`):
    // значение 15000−29700·шаг по модулю — заведомо в пределах i16.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        reason = "синтетический кадр по построению помещается в i16"
    )]
    let frame: [i16; FRAME] = std::array::from_fn(|i| ((i % 100) * 300) as i16 - 15_000);
    c.bench_function("audio::dfn_frame", |b| b.iter(|| engine.process(&frame)));
}

/// Кадр воздушного пути через `RNNoise`: второй тракта, прикрывающий паузы,
/// пока DFN создаётся (запись «Тёплый старт DFN»).
fn bench_rnnoise_frame(c: &mut Criterion) {
    let mut denoise = DenoiseState::new();
    let frame = [0i16; 480];
    c.bench_function("audio::rnnoise_frame", |b| {
        b.iter(|| process_frame(&frame, &mut denoise));
    });
}

/// Кусок захвата 10 мс (441 отсчёт на 44,1 кГц) через ресемплер до 48 кГц —
/// типовой вызов тракта при устройстве без нативной частоты.
fn bench_resampler_44100_to_48000(c: &mut Criterion) {
    let mut resampler = Resampler::new();
    let input = vec![0.0f64; 441];
    let mut out = Vec::new();
    c.bench_function("audio::resampler_44100_to_48000", |b| {
        b.iter(|| {
            out.clear();
            resampler.push(&input, 44_100, &mut out);
        });
    });
}

criterion_group!(
    benches,
    bench_dfn_frame,
    bench_rnnoise_frame,
    bench_resampler_44100_to_48000
);
criterion_main!(benches);
