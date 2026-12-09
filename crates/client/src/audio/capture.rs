//! Захват микрофона WASAPI: shared-mode, устройство ввода, кадры 48 кГц моно i16.
//!
//! Тракт передачи микрофона (`tract.rs`) читает кадры отсюда. Раньше модуль обслуживал
//! только параллельную запись своего микрофона (с 2026-11-24), шаг 9 сделал его источником
//! всей передачи. Приёмка E2E (спека 2026-11-27-e2e) открывает вместо WASAPI
//! синтетический захват — идентификатор устройства с префиксом `synthetic:`; вид
//! `pullable-<жетон>:<вид>` — убиваемая приёмкой (`pull_synthetic`), причина смерти
//! уходит в канал смерти тракта (`ended`).

use super::pullable::{registry, release_token};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

/// Префикс идентификатора синтетического устройства приёмки. Безопасно для живого
/// клиента: идентификаторы из перечисления WASAPI — GUID, префикса в них нет, а выбор
/// устройства окном идёт только из этого перечисления.
const SYNTHETIC_PREFIX: &str = "synthetic:";

/// Источник кадров: платформенный WASAPI или синтетика приёмки.
#[expect(
    dead_code,
    reason = "варианты держат источник живым: читается только в `Drop` при остановке"
)]
enum Source {
    Platform(Imp),
    Synthetic(Synthetic),
}

/// Идущий захват. Остановка — при `Drop`.
pub struct Capture {
    /// Держит захват живым: остановка — в `Drop` источника. Источник читается только
    /// при остановке, поэтому поле «никогда не читается».
    #[expect(
        dead_code,
        reason = "поле держит захват живым, читается только в `Drop` при остановке"
    )]
    source: Source,
}

impl Capture {
    /// Захват устройства ввода; `device` — идентификатор из `UiEvent::Devices`
    /// (он же идентификатор WASAPI), `None` — системный по умолчанию. Идентификатор
    /// с префиксом `synthetic:` (`SYNTHETIC_PREFIX`) открывает генератор кадров
    /// приёмки вместо WASAPI: `synthetic:sine-<Гц>` — тон, `synthetic:silence` —
    /// тишина, `synthetic:pullable-<жетон>:<вид>` — убиваемая приёмкой: «выдёргивание»
    /// (`pull_synthetic`) гасит нить громко, причина уходит в `ended`. Кадры — 48 кГц,
    /// моно, i16. Ошибка возникает до возврата: захват либо пошёл, либо сообщено,
    /// что не смог.
    ///
    /// # Errors
    ///
    /// `Err` — устройство не открылось или вид синтетики неизвестен: WASAPI
    /// отказался стартовать либо спецификация после `synthetic:` не распознана;
    /// жетон убиваемой синтетики уже занят другим захватом; нить захвата не
    /// стартовала (отказ спавна — запись за собой снять некому, это делает
    /// `release_token`).
    pub fn start(
        device: Option<String>,
        frames: UnboundedSender<Vec<i16>>,
        ended: UnboundedSender<String>,
    ) -> Result<Self, String> {
        if let Some(spec) = device.as_deref().and_then(|id| id.strip_prefix(SYNTHETIC_PREFIX)) {
            return Synthetic::start(spec, frames, ended).map(|synthetic| Self {
                source: Source::Synthetic(synthetic),
            });
        }
        Imp::start(device, frames, ended).map(|imp| Self {
            source: Source::Platform(imp),
        })
    }
}

/// Темп синтетики: кадр раз в 10 мс — 48 кГц, как у настоящего захвата.
const SYNTHETIC_TICK: std::time::Duration = std::time::Duration::from_millis(10);
/// Длина кадра синтетики, отсчётов: 480 = 10 мс при 48 кГц, как режет тракт.
const SYNTHETIC_FRAME: usize = 480;
/// Амплитуда тона, ≈ −18 dBFS: заметно выше порогов гейта и автогейна тракта,
/// вдали от клиппинга.
const SYNTHETIC_AMPLITUDE: f64 = 4_000.0;

/// Вид синтетики без жетона: `None` — тишина, `Some(Гц)` — тон. Тексты ошибок —
/// прежние: их держат и простые виды, и внутренний вид `pullable-…`.
fn parse_kind(kind: &str) -> Result<Option<f64>, String> {
    if kind == "silence" {
        return Ok(None);
    }
    let Some(freq) = kind.strip_prefix("sine-").and_then(|hz| hz.parse::<f64>().ok()) else {
        return Err(format!(
            "неизвестный вид синтетического устройства: {SYNTHETIC_PREFIX}{kind}"
        ));
    };
    // Границы слышимого диапазона: вне их тон бессмыслен, а выше Найквиста — вырожден.
    if !(1.0..=20_000.0).contains(&freq) {
        return Err(format!("частота синтетического тона вне 1…20000 Гц: {freq}"));
    }
    Ok(Some(freq))
}

/// Разобранный вид синтетики после префикса `synthetic:`.
enum Spec {
    Silence,
    Tone(f64),
    /// `pullable-<жетон>:<вид>`: причина из канала убийства уходит в `ended`.
    Pullable {
        token: String,
        tone: Option<f64>,
    },
}

/// Разбирает вид до старта нити: неизвестный вид, вид без `:`, пустой жетон,
/// двоеточие в виде — `Err`.
fn parse_spec(spec: &str) -> Result<Spec, String> {
    let Some(rest) = spec.strip_prefix("pullable-") else {
        return parse_kind(spec).map(|tone| match tone {
            None => Spec::Silence,
            Some(hz) => Spec::Tone(hz),
        });
    };
    let Some((token, kind)) = rest.split_once(':') else {
        return Err(format!(
            "неизвестный вид синтетического устройства: {SYNTHETIC_PREFIX}{spec}"
        ));
    };
    if token.is_empty() {
        return Err("пустой жетон убиваемой синтетики".to_string());
    }
    if kind.contains(':') {
        return Err(format!(
            "жетон убиваемой синтетики не должен содержать „:\" (вид: {kind})"
        ));
    }
    let tone = parse_kind(kind)?;
    Ok(Spec::Pullable {
        token: token.to_string(),
        tone,
    })
}

/// Синтетический захват приёмки: кадры генератором вместо WASAPI, железо не
/// открывается. Остановка — при `Drop`.
struct Synthetic {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Synthetic {
    /// Запускает нить генератора; вид задаёт `spec` после префикса. Неизвестный вид —
    /// `Err` до старта нити. Убиваемая синтетика (`pullable-…`) занимает жетон в
    /// реестре и получает канал убийства; прежним видам канал смерти тракта не
    /// нужен. Канал `ended` у прежних видов уходит в нить и живёт до её конца —
    /// как у WASAPI: тракт держит собственный клон отправителя, поэтому канал
    /// кадров не закроется, пока жив тракт.
    fn start(spec: &str, frames: UnboundedSender<Vec<i16>>, ended: UnboundedSender<String>) -> Result<Self, String> {
        let tone = match parse_spec(spec)? {
            Spec::Silence => None,
            Spec::Tone(hz) => Some(hz),
            Spec::Pullable { token, tone } => {
                return Self::start_killable(tone, frames, ended, &token);
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_thread = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("synthetic-capture".to_string())
            .spawn(move || synthetic_loop(tone, &stop_for_thread, &frames, &ended, None))
            .map_err(|error| format!("нить синтетического захвата: {error}"))?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }

    /// Убиваемая синтетика: жетон занимает реестр до старта нити — занятый жетон даёт
    /// `Err`, живую синтетику не трогая. Спавн не удался — своя запись снимается
    /// `release_token`: нить, снимающая её сама, не родилась, а занятый навсегда
    /// жетон — та же кража записи, только «мёртвым» владельцем.
    fn start_killable(
        tone: Option<f64>,
        frames: UnboundedSender<Vec<i16>>,
        ended: UnboundedSender<String>,
        token: &str,
    ) -> Result<Self, String> {
        let (kill, kill_for_thread) = tokio::sync::mpsc::unbounded_channel();
        // Своя ручка при нити: по ней нить при снятии узнаёт свою запись в реестре.
        let own_kill = kill.clone();
        // Клон для ветки отказа спавна: `own_kill` уходит в нить, а снимать свою
        // запись при неудавшемся спавне надо и без нити.
        let own_for_spawn_failure = own_kill.clone();
        {
            let mut guard = registry();
            if guard.contains_key(token) {
                return Err(format!("жетон убиваемой синтетики уже занят: {token}"));
            }
            guard.insert(token.to_string(), kill);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_thread = Arc::clone(&stop);
        let token_for_thread = token.to_owned();
        let thread = std::thread::Builder::new()
            .name("synthetic-capture".to_string())
            .spawn(move || {
                synthetic_loop(
                    tone,
                    &stop_for_thread,
                    &frames,
                    &ended,
                    Some(Kill {
                        rx: kill_for_thread,
                        own: own_kill,
                        token: token_for_thread,
                    }),
                );
            })
            .map_err(|error| {
                release_token(token, &own_for_spawn_failure);
                format!("нить синтетического захвата: {error}")
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Synthetic {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Очередной кадр генератора: 480 отсчётов, тишина или тон с накопленной фазой.
fn next_frame(tone: Option<f64>, per_sample: f64, phase: &mut f64) -> Vec<i16> {
    match tone {
        None => vec![0; SYNTHETIC_FRAME],
        Some(_) => (0..SYNTHETIC_FRAME)
            .map(|_| {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "синтетика PCM: амплитуда 4000 и синус ≤ 1 дают |отсчёт| ≤ 4000 — в i16 заведомо, усечение по замыслу"
                )]
                let sample = (SYNTHETIC_AMPLITUDE * phase.sin()) as i16;
                *phase += per_sample;
                sample
            })
            .collect(),
    }
}

/// Ручка убийства нити: канал причины, своя ручка в реестре и жетон — всё, что
/// нити нужно, чтобы умереть громко и снять свою запись. У простых видов её нет.
struct Kill {
    rx: UnboundedReceiver<String>,
    own: UnboundedSender<String>,
    token: String,
}

/// Нить генератора: кадр 480 отсчётов каждые 10 мс, тон или тишина. Фаза копится
/// приращением шага — ошибки накопления за минуты приёмки пренебрежимы. Порядок
/// перед каждым тиком: стоп-флаг (`Drop`), затем канал убийства. Причина убийства —
/// громкий конец: она уходит в `ended`, и нить гаснет. Убиваемая синтетика умирает
/// только громко; тихий конец у неё один — штатный `Drop` вместе с трактом (флаг
/// остановки или смерть приёмника кадров). Уходя, нить с ручкой убийства снимает
/// свою запись из реестра — но только пока ею владеет: после «выдёргивания» жетон
/// мог занять новый захват, чужую запись нить не трогает.
fn synthetic_loop(
    tone: Option<f64>,
    stop: &AtomicBool,
    frames: &UnboundedSender<Vec<i16>>,
    ended: &UnboundedSender<String>,
    mut kill: Option<Kill>,
) {
    let per_sample = std::f64::consts::TAU * tone.unwrap_or(0.0) / f64::from(RATE);
    let mut phase = 0.0f64;
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if let Some(kill) = kill.as_mut()
            && let Ok(reason) = kill.rx.try_recv()
        {
            let _ = ended.send(reason);
            break;
        }
        if frames.send(next_frame(tone, per_sample, &mut phase)).is_err() {
            break;
        }
        std::thread::sleep(SYNTHETIC_TICK);
    }
    // Снимает свою запись и только свою: если жетон после «выдёргивания» занял новый
    // захват, его запись не тронута — ручка живого захвата не пропадает.
    if let Some(kill) = kill {
        release_token(&kill.token, &kill.own);
    }
}

/// Частота кадров записи, Гц — как у писателя (`kiotalk_core::recording::SAMPLE_RATE`).
const RATE: u32 = 48_000;

/// Отсчёты пакета в моно [-1.0, 1.0]: каналы усредняются, float32 и int16 распознаются
/// по формату микширования.
#[cfg(any(windows, test, bench))]
#[expect(
    clippy::unwrap_used,
    reason = "чанк из `chunks_exact(4)`/`chunks_exact(2)` заведомо ровно нужной длины: `try_into` в массив не может отказать"
)]
#[expect(
    clippy::cast_possible_truncation,
    reason = "сумма i16-отсчётов по каналам: |sum| ≤ 32768·channels, у формата микширования каналы исчисляются единицами — в i32 помещается заведомо"
)]
fn packet_samples(bytes: &[u8], channels: u32, float: bool) -> Vec<f64> {
    if float {
        let stride = 4 * channels as usize;
        return bytes
            .chunks_exact(stride)
            .map(|frame| {
                let sum: f64 = frame
                    .chunks_exact(4)
                    .map(|sample| f64::from(f32::from_le_bytes(sample.try_into().unwrap())))
                    .sum();
                sum / f64::from(channels)
            })
            .collect();
    }
    let stride = 2 * channels as usize;
    bytes
        .chunks_exact(stride)
        .map(|frame| {
            let sum: i64 = frame
                .chunks_exact(2)
                .map(|sample| i64::from(i16::from_le_bytes(sample.try_into().unwrap())))
                .sum();
            f64::from(sum as i32) / f64::from(channels) / 32768.0
        })
        .collect()
}

/// Дотягивает поток до 48 кГц линейной интерполяцией и переводит в i16.
#[cfg(any(windows, test, bench))]
pub struct Resampler {
    /// Доля интервала между входными отсчётами, где стоит следующий выходной.
    pos: f64,
    /// Предыдущий входной отсчёт: левая точка интерполяции.
    prev: f64,
}

#[cfg(any(windows, test, bench))]
impl Resampler {
    #[must_use]
    pub fn new() -> Self {
        Self { pos: 0.0, prev: 0.0 }
    }

    pub fn push(&mut self, input: &[f64], rate: u32, out: &mut Vec<i16>) {
        if rate == RATE {
            out.extend(input.iter().map(|&sample| to_i16(sample)));
            self.pos = 0.0;
            if let Some(&last) = input.last() {
                self.prev = last;
            }
            return;
        }
        let step = f64::from(rate) / f64::from(RATE);
        for &sample in input {
            while self.pos < 1.0 {
                out.push(to_i16(self.prev + (sample - self.prev) * self.pos));
                self.pos += step;
            }
            self.pos -= 1.0;
            self.prev = sample;
        }
    }
}

impl Default for Resampler {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(windows, test, bench))]
#[expect(
    clippy::cast_possible_truncation,
    reason = "отсчёты PCM: `clamp(-1.0, 1.0)` перед округлением гарантирует |значение| ≤ 32767 — в i16 помещается по замыслу"
)]
fn to_i16(sample: f64) -> i16 {
    (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::pullable::pull_synthetic;

    fn f32_bytes(values: &[f32]) -> Vec<u8> {
        values.iter().flat_map(|value| value.to_le_bytes()).collect()
    }

    fn i16_bytes(values: &[i16]) -> Vec<u8> {
        values.iter().flat_map(|value| value.to_le_bytes()).collect()
    }

    #[test]
    fn float_stereo_is_averaged() {
        // Кадры (левый, правый): (0.0, 1.0), (0.5, -0.5).
        let samples = packet_samples(&f32_bytes(&[0.0, 1.0, 0.5, -0.5]), 2, true);
        assert_eq!(samples, vec![0.5, 0.0]);
    }

    #[test]
    fn int16_mono_is_normalized() {
        let samples = packet_samples(&i16_bytes(&[16384, -16384]), 1, false);
        assert_eq!(samples, vec![0.5, -0.5]);
    }

    #[test]
    fn zero_bytes_give_zero_samples_of_full_length() {
        let bytes = vec![0u8; 480 * 2 * 4];
        let samples = packet_samples(&bytes, 2, true);
        assert_eq!(samples.len(), 480);
        assert!(samples.iter().all(|&sample| sample == 0.0));
    }

    #[test]
    fn same_rate_is_passthrough() {
        let input = vec![0.25, -0.25];
        let mut out = Vec::new();
        Resampler::new().push(&input, RATE, &mut out);
        assert_eq!(out, vec![8192, -8192]);
    }

    #[test]
    fn upsampling_extends_the_stream() {
        // 44100 → 48000: из 441 отсчёта выходит около 480. Первые два — стык с тишиной:
        // ноль и неполная интерполяция, дальше — уровень входа.
        let input = vec![0.5; 441];
        let mut out = Vec::new();
        Resampler::new().push(&input, 44_100, &mut out);
        assert!((470..=490).contains(&out.len()), "длина: {}", out.len());
        assert_eq!(out[0], 0, "первый отсчёт — интерполяция от тишины");
        assert!((0..16384).contains(&out[1]), "второй — часть интерполяции: {}", out[1]);
        assert!(out[2..].iter().all(|&sample| sample == 16384));
    }

    #[test]
    fn resampler_holds_state_between_packets() {
        // Пакеты по 10 мс при 44100: суммарная длина не зависит от деления на пакеты.
        let whole = {
            let mut resampler = Resampler::new();
            let mut out = Vec::new();
            let input = vec![0.5; 4410];
            resampler.push(&input, 44_100, &mut out);
            out
        };
        let split = {
            let mut resampler = Resampler::new();
            let mut out = Vec::new();
            for _ in 0..10 {
                let input = vec![0.5; 441];
                resampler.push(&input, 44_100, &mut out);
            }
            out
        };
        assert_eq!(whole.len(), split.len());
    }

    #[test]
    fn to_i16_clamps_and_rounds() {
        assert_eq!(to_i16(0.0), 0);
        assert_eq!(to_i16(1.0), 32767);
        assert_eq!(to_i16(-2.0), -32767);
        assert_eq!(to_i16(0.00002), 1);
    }

    /// Собирает из синтетического захвата примерно `seconds` секунд звука.
    fn collect(device: &str, frames: usize) -> (Capture, Vec<i16>) {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (ended_tx, _ended) = tokio::sync::mpsc::unbounded_channel();
        let capture = Capture::start(Some(device.to_string()), tx, ended_tx).expect("синтетика открывается");
        let mut samples = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while samples.len() < frames {
            assert!(std::time::Instant::now() < deadline, "кадры не пришли");
            match rx.try_recv() {
                Ok(chunk) => samples.extend(chunk),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    panic!("канал кадров закрылся: нить генератора умерла");
                }
            }
        }
        (capture, samples)
    }

    #[test]
    fn synthetic_sine_carries_frequency_and_level() {
        let (_capture, samples) = collect("synthetic:sine-440", 48 * SYNTHETIC_FRAME);
        // Амплитуда 4000: RMS синуса — 4000/√2 ≈ 2828. Запас в обе стороны — на фазу сбора.
        #[expect(
            clippy::cast_precision_loss,
            reason = "синтетика PCM: RMS для диапазонной проверки, точность f64 заведомо достаточна"
        )]
        let rms = (samples.iter().map(|&s| i64::from(s).pow(2)).sum::<i64>() as f64 / samples.len() as f64).sqrt();
        assert!((2300.0..3300.0).contains(&rms), "RMS {rms} вне 2300…3300");
        // Частота по переходам через ноль: за интервал длина/частота_дискретизации —
        // по два перехода на период.
        let crossings = samples.windows(2).filter(|pair| (pair[0] < 0) != (pair[1] < 0)).count();
        #[expect(
            clippy::cast_precision_loss,
            reason = "синтетика PCM: частота для диапазонной проверки, точность f64 заведомо достаточна"
        )]
        let freq = crossings as f64 * f64::from(RATE) / (2.0 * samples.len() as f64);
        assert!((400.0..480.0).contains(&freq), "частота {freq} Гц вне 400…480");
    }

    #[test]
    fn synthetic_silence_stays_silent() {
        let (_capture, samples) = collect("synthetic:silence", 10 * SYNTHETIC_FRAME);
        assert!(samples.iter().all(|&sample| sample == 0), "тишина с нулевыми отсчётами");
    }

    #[test]
    fn synthetic_unknown_spec_and_out_of_range_tone_are_refused() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (ended_tx, _ended) = tokio::sync::mpsc::unbounded_channel();
        let Err(error) = Capture::start(Some("synthetic:gong".to_string()), tx.clone(), ended_tx.clone()) else {
            panic!("synthetic:gong не должен открываться");
        };
        assert!(error.contains("synthetic:gong"), "{error}");
        let Err(error) = Capture::start(Some("synthetic:sine-99000".to_string()), tx, ended_tx) else {
            panic!("синтетический тон 99000 Гц не должен открываться");
        };
        assert!(error.contains("1…20000"), "{error}");
    }

    #[test]
    #[expect(
        clippy::float_cmp,
        reason = "разбор пинит точное значение: «sine-440» в f64 даёт ровно 440.0"
    )]
    fn plain_kinds_parse_as_before() {
        assert!(matches!(parse_spec("silence"), Ok(Spec::Silence)));
        assert!(matches!(parse_spec("sine-440"), Ok(Spec::Tone(hz)) if hz == 440.0));
    }

    #[test]
    fn pullable_parses_token_and_inner_kind() {
        let Spec::Pullable { token, tone } = parse_spec("pullable-u8:sine-440").expect("вид разбирается")
        else {
            panic!("разобрался не в Pullable");
        };
        assert_eq!(token, "u8");
        assert_eq!(tone, Some(440.0));
        let Spec::Pullable { token, tone } = parse_spec("pullable-жетон:silence").expect("вид разбирается")
        else {
            panic!("разобрался не в Pullable");
        };
        assert_eq!(token, "жетон");
        assert_eq!(tone, None);
    }

    #[test]
    fn pullable_spec_errors_are_refused() {
        // Нет ':' после жетона — прежнее «неизвестный вид».
        let Err(error) = parse_spec("pullable-u8") else {
            panic!("pullable-u8 не должен разбираться")
        };
        assert!(error.contains("pullable-u8"), "{error}");
        // Двоеточие внутри жетона — вид двоеточием отделяет жетон от вида.
        let Err(error) = parse_spec("pullable-my:token:sine-440") else {
            panic!("жетон с двоеточием не должен разбираться")
        };
        assert!(error.contains("не должен содержать"), "{error}");
        // Пустой жетон.
        let Err(error) = parse_spec("pullable-:sine-440") else {
            panic!("пустой жетон не должен разбираться")
        };
        assert!(error.contains("жетон"), "{error}");
        // Неизвестный внутренний вид.
        let Err(error) = parse_spec("pullable-u8:gong") else {
            panic!("неизвестный внутренний вид не должен разбираться")
        };
        assert!(error.contains("gong"), "{error}");
        // Тон вне слышимого диапазона — та же граница, что у простого вида.
        let Err(error) = parse_spec("pullable-u8:sine-99000") else {
            panic!("тон вне 1…20000 Гц не должен разбираться")
        };
        assert!(error.contains("1…20000"), "{error}");
    }

    /// Дедлайн ожиданий живых тестов: нить генератора тикает 10 мс — 5 с запас
    /// на планировщик. При регрессии тест падает по дедлайну, а не висит вечно.
    const LIVE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

    /// Ждёт закрытия канала кадров (нить генератора погасла) с дедлайном.
    fn wait_frames_closed(mut rx: UnboundedReceiver<Vec<i16>>, what: &str) {
        let deadline = std::time::Instant::now() + LIVE_DEADLINE;
        loop {
            match rx.try_recv() {
                Ok(_) => {}
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "{what}: канал кадров не закрылся за 5 с"
                    );
                    std::thread::sleep(SYNTHETIC_TICK);
                }
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => return,
            }
        }
    }

    /// Ждёт событие канала с дедлайном — по образцу `Member::expect` каркаса E2E:
    /// таймер tokio конструируется внутри `block_on`. Паника по тайм-ауту вместо
    /// вечного `blocking_recv`.
    fn wait_event<T>(what: &str, rx: &mut UnboundedReceiver<T>) -> Option<T> {
        let runtime = tokio::runtime::Runtime::new().expect("runtime ожидания события");
        let waited = runtime.block_on(async { tokio::time::timeout(LIVE_DEADLINE, rx.recv()).await });
        waited.unwrap_or_else(|_| panic!("событие не пришло за 5 с: {what}"))
    }

    /// Герметичный тест жизненного цикла жетона — громкая смерть: «выдёргивание»
    /// доходит до канала смерти, канал кадров закрывается, жетон освобождается.
    #[test]
    fn pullable_capture_dies_loudly_and_releases_the_token() {
        let (frames, mut frames_rx) = tokio::sync::mpsc::unbounded_channel();
        let (ended, mut ended_rx) = tokio::sync::mpsc::unbounded_channel();
        let capture = Capture::start(Some("synthetic:pullable-cap:silence".to_string()), frames, ended)
            .expect("убиваемая синтетика открывается");
        // Занятый жетон второй старт отказывает, живую синтетику не трогая.
        let (frames2, _rx2) = tokio::sync::mpsc::unbounded_channel();
        let (ended2, _ended_rx2) = tokio::sync::mpsc::unbounded_channel();
        let Err(error) = Capture::start(Some("synthetic:pullable-cap:silence".to_string()), frames2, ended2) else {
            panic!("занятый жетон не должен открываться");
        };
        assert!(error.contains("занят"), "{error}");
        // Кадры идут.
        let mut got = 0;
        let deadline = std::time::Instant::now() + LIVE_DEADLINE;
        while got < 3 {
            assert!(std::time::Instant::now() < deadline, "кадры не пришли за 5 с");
            if frames_rx.try_recv().is_ok() {
                got += 1;
            } else {
                std::thread::sleep(SYNTHETIC_TICK);
            }
        }
        // «Выдёргивание»: причина уходит в `ended`, нить гаснет, канал кадров закрывается.
        assert!(pull_synthetic("cap", "устройство выдернуто"));
        assert_eq!(
            wait_event("причина смерти тракта", &mut ended_rx),
            Some("устройство выдернуто".to_string()),
            "причина дошла до канала смерти тракта"
        );
        wait_frames_closed(frames_rx, "нить после «выдёргивания»");
        // Жетон освобождён: повторное «выдёргивание» устройства не находит.
        assert!(!pull_synthetic("cap", "уже мёртв"));
        // Штатный тихий конец: нить уже умерла, `Drop` не виснет.
        drop(capture);
    }

    /// Герметичный тест жизненного цикла жетона — замена с сохранением ручки:
    /// после «выдёргивания» A на его жетон встаёт B, нить A досматривает выход
    /// и чужую запись не трогает.
    #[test]
    fn pullable_replacement_keeps_its_handle() {
        let (frames_a, _frames_a_rx) = tokio::sync::mpsc::unbounded_channel();
        let (ended_a, mut ended_a_rx) = tokio::sync::mpsc::unbounded_channel();
        let capture_a = Capture::start(Some("synthetic:pullable-race:silence".to_string()), frames_a, ended_a)
            .expect("первый захват на жетоне открывается");
        // «Выдёргиваем» A: его запись снята, но нить ещё досматривает свой выход.
        assert!(pull_synthetic("race", "A выдернут"));
        // Замена B встаёт на тот же жетон, пока нить A жива.
        let (frames_b, frames_b_rx) = tokio::sync::mpsc::unbounded_channel();
        let (ended_b, mut ended_b_rx) = tokio::sync::mpsc::unbounded_channel();
        let capture_b = Capture::start(Some("synthetic:pullable-race:silence".to_string()), frames_b, ended_b)
            .expect("замена на том же жетоне открывается");
        // Смерть A громкая: причина доходит до её канала смерти.
        assert_eq!(
            wait_event("причина смерти A", &mut ended_a_rx),
            Some("A выдернут".to_string()),
            "причина смерти A дошла до канала смерти тракта"
        );
        // Нить A заведомо доходит до снятия своей записи: ждём больше тика.
        std::thread::sleep(std::time::Duration::from_millis(100));
        // Ручка замены жива: нить A чужую запись не украла.
        assert!(pull_synthetic("race", "B выдернут"), "нить A украла запись замены");
        // Замена умирает громко: причина в её канал смерти, канал кадров закрыт.
        assert_eq!(
            wait_event("причина смерти B", &mut ended_b_rx),
            Some("B выдернут".to_string()),
            "причина смерти B дошла до канала смерти тракта"
        );
        wait_frames_closed(frames_b_rx, "нить замены после «выдёргивания»");
        // Штатный тихий конец обоих трактов: нити уже умерли, `Drop` не виснет.
        drop(capture_a);
        drop(capture_b);
    }

    /// Герметичный тест жизненного цикла жетона — тихая смерть: `Drop` гасит нить
    /// по флагу остановки и снимает свою запись, жетон свободен для повторного
    /// старта.
    #[test]
    fn pullable_quiet_drop_releases_the_token() {
        let (frames, _frames_rx) = tokio::sync::mpsc::unbounded_channel();
        let (ended, _ended_rx) = tokio::sync::mpsc::unbounded_channel();
        let capture = Capture::start(Some("synthetic:pullable-quiet:silence".to_string()), frames, ended)
            .expect("захват на жетоне открывается");
        // Тихий конец: `Drop` гасит нить (join внутри), та снимает свою запись.
        drop(capture);
        // Жетон освободился: повторный старт на том же жетоне обязан пройти.
        let (frames2, _frames_rx2) = tokio::sync::mpsc::unbounded_channel();
        let (ended2, _ended_rx2) = tokio::sync::mpsc::unbounded_channel();
        Capture::start(Some("synthetic:pullable-quiet:silence".to_string()), frames2, ended2)
            .expect("жетон после тихого `Drop` обязан быть свободен");
    }
}

#[cfg(windows)]
mod imp {
    use std::{
        ffi::c_void,
        ptr,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
    };

    use tokio::sync::mpsc::UnboundedSender;

    use windows_sys::{
        Win32::{
            Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
            Media::Audio::{
                AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, WAVEFORMATEX,
                WAVEFORMATEXTENSIBLE, eCapture, eConsole, eRender,
            },
            System::{
                Com::{
                    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
                    CoUninitialize,
                },
                Threading::{CreateEventW, WaitForSingleObject},
            },
        },
        core::{GUID, HRESULT, PCWSTR, PWSTR},
    };

    use super::{EndpointFlow, Resampler, packet_samples};

    // Роль устройства: захват, консольная роль.
    const DEVICE_FLOW: i32 = eCapture;
    const DEVICE_ROLE: i32 = eConsole;
    const SHARE_MODE: i32 = AUDCLNT_SHAREMODE_SHARED;
    const STREAM_FLAGS: u32 = AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
    /// Буфер захвата: 200 мс в единицах по 100 нс.
    const BUFFER_100NS: i64 = 2_000_000;
    /// Столько нить ждёт событие захвата, прежде чем проверить флаг остановки.
    const WAIT_MS: u32 = 200;
    /// COM уже запущен на нити в другом режиме: для захвата это не помеха.
    #[expect(
        clippy::cast_possible_wrap,
        reason = "HRESULT — i32: u32-литерал кода ошибки со старшим битом читается знаком, как задумано в Windows"
    )]
    const RPC_E_CHANGED_MODE: HRESULT = 0x8001_0106u32 as i32;
    /// `WAVE_FORMAT_EXTENSIBLE` и `IEEE_FLOAT` в windows-sys нет: значения из заголовков Windows.
    const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    const WAVE_FORMAT_PCM: u16 = 1;

    const CLSID_MM_DEVICE_ENUMERATOR: GUID = GUID {
        data1: 0xBCDE_0395,
        data2: 0xE52F,
        data3: 0x467C,
        data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
    };
    const IID_MM_DEVICE_ENUMERATOR: GUID = GUID {
        data1: 0xA956_64D2,
        data2: 0x9614,
        data3: 0x4F35,
        data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
    };
    const IID_IAUDIO_CLIENT: GUID = GUID {
        data1: 0x1CB9_AD4C,
        data2: 0xDBFA,
        data3: 0x4C32,
        data4: [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
    };
    const IID_IAUDIO_CAPTURE_CLIENT: GUID = GUID {
        data1: 0xC8AD_BD64,
        data2: 0xE71E,
        data3: 0x48A0,
        data4: [0xA4, 0xDE, 0x18, 0x5C, 0x39, 0x5C, 0xD3, 0x17],
    };
    const SUBTYPE_IEEE_FLOAT: GUID = GUID {
        data1: 3,
        data2: 0,
        data3: 0x0010,
        data4: [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
    };
    const SUBTYPE_PCM: GUID = GUID {
        data1: 1,
        data2: 0,
        data3: 0x0010,
        data4: [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
    };

    // COM-интерфейсы объявлены вручную: windows-sys 0.61 интерфейсов не содержит.
    // В vtable важны количество слотов (как в заголовках Windows) и сигнатуры тех, что
    // вызываются; неиспользуемые слоты типизированы как адрес.

    type VtblSlot = usize;

    #[repr(C)]
    struct IMMDeviceEnumeratorVtbl {
        query_interface: VtblSlot,
        add_ref: VtblSlot,
        release: unsafe extern "system" fn(this: *mut IMMDeviceEnumerator) -> u32,
        enum_audio_endpoints: VtblSlot,
        get_default_audio_endpoint:
            unsafe extern "system" fn(*mut IMMDeviceEnumerator, i32, i32, *mut *mut IMMDevice) -> HRESULT,
        get_device: unsafe extern "system" fn(*mut IMMDeviceEnumerator, PCWSTR, *mut *mut IMMDevice) -> HRESULT,
        register_callback: VtblSlot,
        unregister_callback: VtblSlot,
        reset_device: VtblSlot,
    }

    #[repr(C)]
    struct IMMDeviceEnumerator {
        vtable: *const IMMDeviceEnumeratorVtbl,
    }

    #[repr(C)]
    struct IMMDeviceVtbl {
        query_interface: VtblSlot,
        add_ref: VtblSlot,
        release: unsafe extern "system" fn(this: *mut IMMDevice) -> u32,
        activate: unsafe extern "system" fn(*mut IMMDevice, *const GUID, u32, *mut c_void, *mut *mut c_void) -> HRESULT,
        open_property_store: VtblSlot,
        get_id: unsafe extern "system" fn(*mut IMMDevice, *mut PWSTR) -> HRESULT,
        get_state: VtblSlot,
    }

    #[repr(C)]
    struct IMMDevice {
        vtable: *const IMMDeviceVtbl,
    }

    #[repr(C)]
    struct IAudioClientVtbl {
        query_interface: VtblSlot,
        add_ref: VtblSlot,
        release: unsafe extern "system" fn(this: *mut IAudioClient) -> u32,
        initialize:
            unsafe extern "system" fn(*mut IAudioClient, i32, u32, i64, i64, *const WAVEFORMATEX, PCWSTR) -> HRESULT,
        get_buffer_size: VtblSlot,
        get_stream_latency: VtblSlot,
        get_current_padding: VtblSlot,
        is_format_supported: VtblSlot,
        get_mix_format: unsafe extern "system" fn(*mut IAudioClient, *mut *mut WAVEFORMATEX) -> HRESULT,
        get_device_period: VtblSlot,
        start: unsafe extern "system" fn(*mut IAudioClient) -> HRESULT,
        stop: unsafe extern "system" fn(*mut IAudioClient) -> HRESULT,
        reset: VtblSlot,
        set_event_handle: unsafe extern "system" fn(*mut IAudioClient, HANDLE) -> HRESULT,
        get_service: unsafe extern "system" fn(*mut IAudioClient, *const GUID, *mut *mut c_void) -> HRESULT,
    }

    #[repr(C)]
    struct IAudioClient {
        vtable: *const IAudioClientVtbl,
    }

    #[repr(C)]
    struct IAudioCaptureClientVtbl {
        query_interface: VtblSlot,
        add_ref: VtblSlot,
        release: unsafe extern "system" fn(this: *mut IAudioCaptureClient) -> u32,
        get_buffer: unsafe extern "system" fn(
            *mut IAudioCaptureClient,
            *mut *mut u8,
            *mut u32,
            *mut u32,
            *mut u64,
            *mut u64,
        ) -> HRESULT,
        release_buffer: unsafe extern "system" fn(*mut IAudioCaptureClient, u32) -> HRESULT,
        get_next_packet_size: unsafe extern "system" fn(*mut IAudioCaptureClient, *mut u32) -> HRESULT,
    }

    #[repr(C)]
    struct IAudioCaptureClient {
        vtable: *const IAudioCaptureClientVtbl,
    }

    /// Формат микширования, как его отдал WASAPI.
    #[derive(Clone, Copy)]
    struct MixFormat {
        rate: u32,
        channels: u32,
        float: bool,
    }

    /// Чем закончился запуск: `Started` нить отдаёт, как только захват пошёл,
    /// `Failed` — если не смог; после этого канал закрывается.
    enum Outcome {
        Started,
        Failed(String),
    }

    pub(super) struct Imp {
        stop: Arc<AtomicBool>,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl Imp {
        pub(super) fn start(
            device: Option<String>,
            frames: UnboundedSender<Vec<i16>>,
            ended: UnboundedSender<String>,
        ) -> Result<Self, String> {
            let (ready, result) = std::sync::mpsc::channel();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_for_thread = stop.clone();
            let thread = thread::Builder::new()
                .name("self-audio".to_string())
                .spawn(move || {
                    capture_loop(device.as_deref(), &frames, &ended, &stop_for_thread, &ready);
                })
                .map_err(|error| format!("нить захвата: {error}"))?;
            match result.recv() {
                Ok(Outcome::Started) => Ok(Self {
                    stop,
                    thread: Some(thread),
                }),
                Ok(Outcome::Failed(error)) => {
                    stop.store(true, Ordering::Relaxed);
                    let _ = thread.join();
                    Err(error)
                }
                Err(_) => Err("нить захвата закончилась без ответа".to_string()),
            }
        }
    }

    impl Drop for Imp {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    /// HRESULT как 32-битный код: коды ошибок Windows печатаются hex без знаковой трактовки.
    fn hex_hr(hr: HRESULT) -> u32 {
        #[expect(
            clippy::cast_sign_loss,
            reason = "HRESULT хранится как i32, но печать кода ошибки Windows — всегда 32-битный hex без знака"
        )]
        let raw = hr as u32;
        raw
    }

    fn failed(context: &str, hr: HRESULT) -> String {
        format!("{context}: ошибка 0x{:08X}", hex_hr(hr))
    }

    fn try_hr(hr: HRESULT, context: &str) -> Result<(), String> {
        if hr < 0 { Err(failed(context, hr)) } else { Ok(()) }
    }

    /// Идентификатор системного устройства по умолчанию для потока: та же строка, что в
    /// списках устройств (идентификатор WASAPI-конечной точки), — селекты отмечают ею
    /// устройство, с которым де-факто работает звук, пока явный выбор не сделан.
    /// `None` — зонд не удался. Вызывается из фоновых нитей: COM инициализируется
    /// локально, успешная инициализация балансируется `CoUninitialize`.
    pub(super) fn default_endpoint_id(flow: EndpointFlow) -> Option<String> {
        // SAFETY: `CoInitializeEx` допускает нулевой reserved-указатель; при отказе
        // (включая «запущено в другом режиме») COM этой нитью не инициализирован —
        // зонд завершается, ничем не владея.
        unsafe {
            let com = CoInitializeEx(ptr::null_mut(), COINIT_MULTITHREADED as u32);
            if com < 0 {
                return None;
            }
            let outcome = default_endpoint_probed(flow);
            if com == 0 {
                CoUninitialize();
            }
            outcome
        }
    }

    /// Зонд дефолта при рабочем COM: перечислитель, конечная точка по роли, её
    /// идентификатор. Всё созданное освобождается на обоих путях.
    unsafe fn default_endpoint_probed(flow: EndpointFlow) -> Option<String> {
        // SAFETY: перечислитель и устройство получены от `CoCreateInstance`/WASAPI
        // с проверкой кода возврата; `release` вызывается сразу после последнего
        // использования каждого указателя, память строки — `CoTaskMemFree`.
        unsafe {
            let mut enumerator: *mut IMMDeviceEnumerator = ptr::null_mut();
            if try_hr(
                CoCreateInstance(
                    &CLSID_MM_DEVICE_ENUMERATOR,
                    ptr::null_mut(),
                    CLSCTX_INPROC_SERVER,
                    &IID_MM_DEVICE_ENUMERATOR,
                    (&raw mut enumerator).cast::<*mut c_void>(),
                ),
                "перечислитель устройств (зонд дефолта)",
            )
            .is_err()
            {
                return None;
            }

            let device_flow = match flow {
                EndpointFlow::Capture => eCapture,
                EndpointFlow::Render => eRender,
            };
            let mut endpoint: *mut IMMDevice = ptr::null_mut();
            let opened = ((*enumerator).vtable.read().get_default_audio_endpoint)(
                enumerator,
                device_flow,
                DEVICE_ROLE,
                &raw mut endpoint,
            );
            let _ = ((*enumerator).vtable.read().release)(enumerator);
            if try_hr(opened, "устройство по умолчанию").is_err() {
                return None;
            }

            let mut id: PWSTR = ptr::null_mut();
            let read = ((*endpoint).vtable.read().get_id)(endpoint, &raw mut id);
            let identifier = if try_hr(read, "идентификатор устройства").is_ok() {
                // SAFETY: `get_id` вернул NUL-терминируемую строку в памяти COM;
                // длина ищется до терминатора, память освобождается `CoTaskMemFree`.
                let mut len = 0usize;
                while *id.add(len) != 0 {
                    len += 1;
                }
                Some(String::from_utf16_lossy(std::slice::from_raw_parts(id, len)))
            } else {
                None
            };
            CoTaskMemFree(id.cast());
            let _ = ((*endpoint).vtable.read().release)(endpoint);
            identifier
        }
    }

    /// Нить захвата: COM, устройство, клиент WASAPI; результат старта уходит в `ready`,
    /// дальше нить читает кадры до флага остановки.
    fn capture_loop(
        device: Option<&str>,
        frames: &UnboundedSender<Vec<i16>>,
        ended: &UnboundedSender<String>,
        stop: &AtomicBool,
        ready: &std::sync::mpsc::Sender<Outcome>,
    ) {
        // SAFETY: `CoInitializeEx` допускает нулевой reserved-указатель; инициализация
        // выполняется ровно один раз на этой нити, `CoUninitialize` — только при успешной
        // (com == 0) инициализации, как требует баланс COM.
        unsafe {
            let com = CoInitializeEx(ptr::null_mut(), COINIT_MULTITHREADED as u32);
            log::debug!("самозахват: CoInitializeEx -> 0x{:08X}", hex_hr(com));
            if com != 0 && com != RPC_E_CHANGED_MODE {
                let _ = ready.send(Outcome::Failed(failed("инициализация COM", com)));
                return;
            }

            let outcome = capture_setup(device, frames, ended, stop, ready);

            if com == 0 {
                CoUninitialize();
            }
            let _ = ready.send(match outcome {
                Ok(()) => Outcome::Started,
                Err(error) => Outcome::Failed(error),
            });
        }
    }

    /// Подготовка тракта захвата; о неудаче сообщает `Err`, об успехе — запуск цикла кадров.
    unsafe fn capture_setup(
        device: Option<&str>,
        frames: &UnboundedSender<Vec<i16>>,
        ended: &UnboundedSender<String>,
        stop: &AtomicBool,
        ready: &std::sync::mpsc::Sender<Outcome>,
    ) -> Result<(), String> {
        // SAFETY: цепочка помощников держит валидные COM-указатели: `open_audio_client`
        // возвращает активированный клиент или ошибку (освободив промежуточные объекты),
        // `mix_format_of` и `start_capture` при неудаче освобождают клиента сами; после
        // успеха `capture` и `event` живы до разбора тракта в конце функции.
        unsafe {
            let client = open_audio_client(device)?;
            let mix = mix_format_of(client)?;
            let (capture, event) = start_capture(client, mix)?;

            // Захват пошёл: стартер отпускаем, дальше нить читает кадры до флага остановки.
            let _ = ready.send(Outcome::Started);
            let reading = read_packets(capture, event, frames, stop, mix);
            if let Err(error) = &reading {
                // Захват умер сам (не по флагу остановки): причина уходит в канал смерти тракта.
                let _ = ended.send(error.clone());
            }

            let _ = ((*client).vtable.read().stop)(client);
            let _ = ((*capture).vtable.read().release)(capture);
            let _ = ((*client).vtable.read().release)(client);
            CloseHandle(event);
            reading
        }
    }

    /// Перечислитель COM-устройств, открытие устройства ввода, активация аудиоклиента.
    /// При неудаче всё созданное к этому моменту освобождено.
    unsafe fn open_audio_client(device: Option<&str>) -> Result<*mut IAudioClient, String> {
        // Издание 2024 требует явных unsafe-блоков и внутри unsafe-функций.
        // SAFETY: перечислитель и устройство получены от `CoCreateInstance`/WASAPI с
        // проверкой кода возврата (успешный HRESULT гарантирует валидность out-указателя);
        // `release` вызывается сразу после последнего использования каждого указателя.
        unsafe {
            let mut enumerator: *mut IMMDeviceEnumerator = ptr::null_mut();
            try_hr(
                CoCreateInstance(
                    &CLSID_MM_DEVICE_ENUMERATOR,
                    ptr::null_mut(),
                    CLSCTX_INPROC_SERVER,
                    &IID_MM_DEVICE_ENUMERATOR,
                    (&raw mut enumerator).cast::<*mut c_void>(),
                ),
                "перечислитель устройств",
            )?;

            let mut endpoint: *mut IMMDevice = ptr::null_mut();
            let opened = match device {
                Some(id) => {
                    let wide: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
                    ((*enumerator).vtable.read().get_device)(enumerator, wide.as_ptr(), &raw mut endpoint)
                }
                None => ((*enumerator).vtable.read().get_default_audio_endpoint)(
                    enumerator,
                    DEVICE_FLOW,
                    DEVICE_ROLE,
                    &raw mut endpoint,
                ),
            };
            let _ = ((*enumerator).vtable.read().release)(enumerator);
            try_hr(opened, "устройство ввода")?;

            let mut client: *mut IAudioClient = ptr::null_mut();
            let activated = ((*endpoint).vtable.read().activate)(
                endpoint,
                &IID_IAUDIO_CLIENT,
                CLSCTX_INPROC_SERVER,
                ptr::null_mut(),
                (&raw mut client).cast::<*mut c_void>(),
            );
            let _ = ((*endpoint).vtable.read().release)(endpoint);
            try_hr(activated, "активация аудиоклиента")?;
            Ok(client)
        }
    }

    /// Формат микширования устройства. Не получен или не распознан — клиент освобождается,
    /// сообщается ошибка.
    unsafe fn mix_format_of(client: *mut IAudioClient) -> Result<MixFormat, String> {
        // SAFETY: `client` — валидный указатель активированного аудиоклиента (HRESULT
        // активации проверен); `format` владеет памятью от WASAPI и освобождается
        // `CoTaskMemFree` на обоих путях выхода.
        unsafe {
            // Формат микширования — то, с чем разделяемый режим принимает кадры.
            let mut format: *mut WAVEFORMATEX = ptr::null_mut();
            if let Err(error) = try_hr(
                ((*client).vtable.read().get_mix_format)(client, &raw mut format),
                "формат микширования",
            ) {
                let _ = ((*client).vtable.read().release)(client);
                return Err(error);
            }
            let Some(mix) = mix_format(&*format) else {
                CoTaskMemFree(format.cast());
                let _ = ((*client).vtable.read().release)(client);
                return Err("формат микширования не распознан (не PCM и не float)".to_string());
            };
            CoTaskMemFree(format.cast());
            Ok(mix)
        }
    }

    /// Инициализация разделяемого захвата, событие, клиент захвата, старт потока. При любой
    /// неудаче трак разбирается (stop/release/`CloseHandle`) и сообщается ошибка.
    unsafe fn start_capture(
        client: *mut IAudioClient,
        mix: MixFormat,
    ) -> Result<(*mut IAudioCaptureClient, HANDLE), String> {
        // SAFETY: `client` — валидный указатель активированного аудиоклиента; шаги идут в
        // порядке WASAPI (initialize → событие → get_service → start), при каждом отказе
        // созданное освобождается: release клиента, release захвата, `CloseHandle` события.
        unsafe {
            // Разделяемый режим инициализируется копией формата с тегом без расширения.
            let request = request_format(&mix);
            let initialized = ((*client).vtable.read().initialize)(
                client,
                SHARE_MODE,
                STREAM_FLAGS,
                BUFFER_100NS,
                0,
                &raw const request,
                ptr::null(),
            );
            if let Err(error) = try_hr(initialized, "инициализация захвата") {
                let _ = ((*client).vtable.read().release)(client);
                return Err(error);
            }

            let event: HANDLE = CreateEventW(ptr::null(), 0, 0, ptr::null());
            if event.is_null() {
                let _ = ((*client).vtable.read().release)(client);
                return Err("событие захвата не создано".to_string());
            }

            let mut failure: Option<String> = None;
            if let Err(error) = try_hr(
                ((*client).vtable.read().set_event_handle)(client, event),
                "обработчик события",
            ) {
                failure = Some(error);
            }

            let mut capture: *mut IAudioCaptureClient = ptr::null_mut();
            if failure.is_none() {
                if let Err(error) = try_hr(
                    ((*client).vtable.read().get_service)(
                        client,
                        &IID_IAUDIO_CAPTURE_CLIENT,
                        (&raw mut capture).cast::<*mut c_void>(),
                    ),
                    "клиент захвата",
                ) {
                    failure = Some(error);
                }
            }

            if failure.is_none() {
                if let Err(error) = try_hr(((*client).vtable.read().start)(client), "старт захвата") {
                    failure = Some(error);
                }
            }

            if let Some(error) = failure {
                let _ = ((*client).vtable.read().stop)(client);
                if !capture.is_null() {
                    let _ = ((*capture).vtable.read().release)(capture);
                }
                let _ = ((*client).vtable.read().release)(client);
                CloseHandle(event);
                return Err(error);
            }
            Ok((capture, event))
        }
    }

    /// GUID в windows-sys без `PartialEq`: сравнение по полям.
    fn guid_eq(a: &GUID, b: &GUID) -> bool {
        a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
    }

    fn mix_format(format: &WAVEFORMATEX) -> Option<MixFormat> {
        let channels = u32::from(format.nChannels);
        let rate = format.nSamplesPerSec;
        if channels == 0 || rate == 0 {
            return None;
        }
        match format.wFormatTag {
            WAVE_FORMAT_IEEE_FLOAT => Some(MixFormat {
                rate,
                channels,
                float: true,
            }),
            WAVE_FORMAT_PCM => Some(MixFormat {
                rate,
                channels,
                float: false,
            }),
            WAVE_FORMAT_EXTENSIBLE => {
                // Расширение лежит сразу после базового формата; сам он packed(1), поэтому
                // SubFormat копируется по байтам: ссылка на поле была бы не выровнена.
                let ext = ptr::from_ref::<WAVEFORMATEX>(format).cast::<WAVEFORMATEXTENSIBLE>();
                // SAFETY: `ext` указывает на WAVEFORMATEXTENSIBLE, который WASAPI вернул в
                // `get_mix_format` (формат валиден и жив до `CoTaskMemFree`); базовый формат
                // packed(1), поэтому SubFormat читается `read_unaligned` по `addr_of`, без
                // ссылки на невыровненное поле.
                let sub: GUID = unsafe { ptr::addr_of!((*ext).SubFormat).read_unaligned() };
                if guid_eq(&sub, &SUBTYPE_IEEE_FLOAT) {
                    Some(MixFormat {
                        rate,
                        channels,
                        float: true,
                    })
                } else if guid_eq(&sub, &SUBTYPE_PCM) {
                    Some(MixFormat {
                        rate,
                        channels,
                        float: false,
                    })
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Копия формата микширования с тегом без расширения: разделяемый режим принимает её
    /// как есть, а расширенный заголовок для захвата ничего не добавляет.
    fn request_format(mix: &MixFormat) -> WAVEFORMATEX {
        let channels = u16::try_from(mix.channels).unwrap_or(2);
        let bytes_per_sample: u16 = if mix.float { 4 } else { 2 };
        WAVEFORMATEX {
            wFormatTag: if mix.float {
                WAVE_FORMAT_IEEE_FLOAT
            } else {
                WAVE_FORMAT_PCM
            },
            nChannels: channels,
            nSamplesPerSec: mix.rate,
            nAvgBytesPerSec: mix.rate * u32::from(channels) * u32::from(bytes_per_sample),
            nBlockAlign: channels * bytes_per_sample,
            wBitsPerSample: bytes_per_sample * 8,
            cbSize: 0,
        }
    }

    /// Цикл пакетов: событие будит, когда есть данные; между ними нить проверяет флаг.
    /// Первый же `Ok(())` после подготовки тракта означает, что захват пошёл.
    fn read_packets(
        capture: *mut IAudioCaptureClient,
        event: HANDLE,
        frames: &UnboundedSender<Vec<i16>>,
        stop: &AtomicBool,
        mix: MixFormat,
    ) -> Result<(), String> {
        // SAFETY: `capture` и `event` — валидные указатель клиента захвата (из `get_service`)
        // и HANDLE события, живые до конца функции (release/`CloseHandle` в `capture_setup`);
        // `data` из `get_buffer` валиден ровно на `count·channels·байт` — эта длина и задаёт
        // границы среза `from_raw_parts`.
        unsafe {
            let mut resampler = Resampler::new();
            loop {
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let wait = WaitForSingleObject(event, WAIT_MS);
                if wait != WAIT_OBJECT_0 && wait != WAIT_TIMEOUT {
                    #[expect(
                        clippy::cast_possible_wrap,
                        reason = "код возврата `WaitForSingleObject` — DWORD (u32); печатается как HRESULT — i32 без знаковой трактовки"
                    )]
                    let hr = wait as i32;
                    return Err(failed("ожидание кадров", hr));
                }
                loop {
                    let mut packet = 0u32;
                    try_hr(
                        ((*capture).vtable.read().get_next_packet_size)(capture, &raw mut packet),
                        "размер пакета",
                    )?;
                    if packet == 0 {
                        break;
                    }
                    let mut data: *mut u8 = ptr::null_mut();
                    let mut count = 0u32;
                    let mut flags = 0u32;
                    let mut position = 0u64;
                    let mut qpc = 0u64;
                    try_hr(
                        ((*capture).vtable.read().get_buffer)(
                            capture,
                            &raw mut data,
                            &raw mut count,
                            &raw mut flags,
                            &raw mut position,
                            &raw mut qpc,
                        ),
                        "чтение пакета",
                    )?;
                    let frame_bytes = count as usize * mix.channels as usize * if mix.float { 4 } else { 2 };
                    let bytes = if (flags & AUDCLNT_BUFFERFLAGS_SILENT as u32) != 0 || data.is_null() {
                        vec![0u8; frame_bytes]
                    } else {
                        std::slice::from_raw_parts(data, frame_bytes).to_vec()
                    };
                    try_hr(
                        ((*capture).vtable.read().release_buffer)(capture, count),
                        "освобождение пакета",
                    )?;
                    let samples = packet_samples(&bytes, mix.channels, mix.float);
                    let mut output = Vec::new();
                    resampler.push(&samples, mix.rate, &mut output);
                    if !output.is_empty() && frames.send(output).is_err() {
                        // Приёмник кадров закрылся: тракт завершается.
                        return Ok(());
                    }
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use tokio::sync::mpsc::UnboundedSender;

    /// На системах без WASAPI захват своего микрофона недоступен: запись себя остаётся
    /// тишиной, как раньше. Передача через SDK от этого не меняется.
    pub(super) struct Imp;

    impl Imp {
        pub(super) fn start(
            _device: Option<String>,
            _frames: UnboundedSender<Vec<i16>>,
            _ended: UnboundedSender<String>,
        ) -> Result<Self, String> {
            Err("запись своего микрофона работает только на Windows".to_string())
        }
    }

    /// Зонда дефолта без WASAPI нет: селекты не отмечают ничего сверх явного выбора.
    pub(super) fn default_endpoint_id(_flow: super::EndpointFlow) -> Option<String> {
        None
    }
}

/// Поток конечной точки для зонда системного устройства по умолчанию.
#[derive(Clone, Copy)]
pub(crate) enum EndpointFlow {
    /// Захват (микрофон).
    Capture,
    /// Вывод (громкоговоритель).
    Render,
}

/// Идентификатор системного устройства по умолчанию для потока — та же строка, что в
/// списках устройств: селекты лобби и отчёт комнаты отмечают ею устройство, с которым
/// де-факто работает звук, пока явный выбор не сделан. `None` — зонд не удался.
#[must_use]
pub(crate) fn default_endpoint_id(flow: EndpointFlow) -> Option<String> {
    imp::default_endpoint_id(flow)
}

use imp::Imp;
