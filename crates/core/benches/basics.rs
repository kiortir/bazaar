//! Бенчи доступного из-за границы крейта. Горячие пути клиента (DFN, `RNNoise`, ресемплер)
//! недостижимы для бенчей, пока у client нет lib-цели, — они лягут сюда после шага 3
//! миграции (см. `OPEN_WORK.md`).
use criterion::{Criterion, criterion_group, criterion_main};

use kiotalk_core::recording::folder::safe_file_name;
use kiotalk_core::screen::{fitted, frame_size};

fn bench_screen_math(c: &mut Criterion) {
    c.bench_function("screen::fitted_2560x1440_into_1280x800", |b| {
        b.iter(|| fitted((2560, 1440), (1280, 800)));
    });
    c.bench_function("screen::frame_size_3840x2160", |b| b.iter(|| frame_size(3840, 2160)));
}

fn bench_recording_names(c: &mut Criterion) {
    c.bench_function("recording::safe_file_name_dirty", |b| {
        b.iter(|| safe_file_name("Дима: \"доклад\" <1>/*.wav?"));
    });
}

criterion_group!(benches, bench_screen_math, bench_recording_names);
criterion_main!(benches);
