//! Свой тракт микрофона: WASAPI-захват → `RNNoise` (всегда) → `DeepFilterNet` 3
//! (за галочкой «Улучшенное шумоподавление») → `NativeAudioSource`.
//!
//! Захват и выдача разнесены: `capture.rs` открывает устройство и отдаёт поток кадров
//! 48 кГц моно, этот модуль режет поток на кадры по 480 отсчётов (10 мс), прогоняет
//! через `RNNoise` и подаёт в источник SDK (`RtcAudioSource::Native`).
//! Улучшенное шумоподавление (спека A9) живёт в собственной нити тракта и заменяет `RNNoise`
//! на воздухе, когда включён его тумблер. Встроенная обработка SDK у источника выключена
//! — из-за неё глухли середины слов (ворота A1). Обработанные кадры уходят копией писателю
//! записи: в записи то, что услышали участники.

// Инварианты тракта: мьютексы не отравлены, длины проверены при сборке кадра.
#![expect(
    clippy::expect_used,
    reason = "инварианты тракта и тапов: expect с сообщением — их документация"
)]
// Отсчёты PCM: приведение f32/f64→i16 по замыслу — диапазон защищён клиппингом
// (`pcm_i16`); длины кадров (480 отсчётов) заведомо помещаются в f32/f64/u32.
#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "аудио-математика тракта: отсчёты f32/f64→i16 с клиппингом по замыслу, длины кадров (480) заведомо в диапазоне приёмников"
)]

use nnnoiseless::DenoiseState;

use std::sync::{Arc, Mutex, Weak};

use livekit::webrtc::audio_frame::AudioFrame;
use livekit::webrtc::audio_source::{AudioSourceOptions, RtcAudioSource, native::NativeAudioSource};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::audio::capture::Capture;
use crate::audio::enhance::DfnFilter;
use crate::audio::enhance::stage::ThreadStage;
use crate::audio::level::LevelMeter;

/// Частота тракта, Гц — как у записи.
const RATE: u32 = 48_000;
/// Очередь источника SDK, мс: сглаживает неровности темпа захвата. Буферизованный путь
/// SDK выпускает накопленное, когда очередь дорастает до порога, — первая порция звука
/// уходит не раньше этого срока. 30 мс: слышимая задержка своего включения меньше,
/// а ровные кадры 10 мс (`FrameAssembler`) сглаживание темпа тянут и без большого запаса.
const QUEUE_MS: u32 = 30;
/// Кадр `RNNoise`, отсчётов (10 мс при 48 кГц).
const FRAME: usize = 480;

/// Команда владельца тракту.
#[derive(Debug)]
enum Control {
    /// Включить или выключить улучшенное шумоподавление (`DeepFilterNet` 3).
    SetEnhancedNoiseSuppression(bool),
    /// Перезапустить захват на другом устройстве; `None` — системное по умолчанию.
    SwitchDevice(Option<String>),
    /// Перепривязать каналы отказов: тракт может стартовать один владелец (лобби) и
    /// передаться другому (сессия) — отказы должен видеть новый владелец.
    SetFailures {
        failures: UnboundedSender<String>,
        enhanced_failures: UnboundedSender<String>,
    },
}

/// Свой тракт микрофона. Живёт независимо от публикации: владелец держит значение — прогрев
/// переживает и «выключение» микрофона, и вход в комнату (передача лобби → сессия). Об ошибках
/// (захват не открылся, устройство исчезло на ходу, источник закрылся) сообщает в `failures`,
/// после чего тракт надо считать остановленным.
pub(crate) struct MicTract {
    control: UnboundedSender<Control>,
    taps: Arc<Mutex<Taps>>,
    source: NativeAudioSource,
}

impl MicTract {
    /// Стартует тракт: источник SDK без встроенной обработки, захват устройства, задача
    /// конвейера. Захват открывается до возврата: не открылся — `Err`, публикация не
    /// начинается. `enhanced_failures` — причины недоступности улучшенного шумоподавления:
    /// тракт при них продолжает работать на `RNNoise`.
    pub(crate) fn start(
        device: Option<String>,
        enhanced_noise_suppression: bool,
        failures: UnboundedSender<String>,
        enhanced_failures: UnboundedSender<String>,
    ) -> Result<Self, String> {
        let source = NativeAudioSource::new(
            AudioSourceOptions {
                echo_cancellation: false,
                noise_suppression: false,
                auto_gain_control: false,
            },
            RATE,
            1,
            QUEUE_MS,
        );
        let (control, control_rx) = tokio::sync::mpsc::unbounded_channel();
        let (frames_tx, frames_rx) = tokio::sync::mpsc::unbounded_channel();
        let (ended_tx, ended_rx) = tokio::sync::mpsc::unbounded_channel();
        // Синхронное ожидание старта WASAPI занимает миллисекунды; блокировать рабочий
        // поток tokio на дольше нечему.
        let capture = Capture::start(device, frames_tx.clone(), ended_tx.clone())?;
        let taps = Arc::<Mutex<Taps>>::default();
        rt_spawn(TractWiring {
            source: source.clone(),
            capture,
            frames_tx,
            frames_rx,
            control_rx,
            ended_tx,
            ended_rx,
            taps: taps.clone(),
            enhanced_noise_suppression,
            failures,
            enhanced_failures,
        });
        Ok(Self { control, taps, source })
    }

    /// Источник для `LocalAudioTrack::create_audio_track`.
    pub(crate) fn rtc_source(&self) -> RtcAudioSource {
        RtcAudioSource::Native(self.source.clone())
    }

    /// Переключатель улучшенного шумоподавления: действует на очередной кадр.
    pub(crate) fn set_enhanced_noise_suppression(&self, on: bool) {
        let _ = self.control.send(Control::SetEnhancedNoiseSuppression(on));
    }

    /// Переключение устройства при идущей публикации: захват перезапускается, источник
    /// и трек не меняются. Не открылось — ошибка уйдёт в `failures`, тракт остановится.
    pub(crate) fn switch_device(&self, device: Option<String>) {
        let _ = self.control.send(Control::SwitchDevice(device));
    }

    /// Перепривязывает каналы отказов: с момента передачи тракта новому владельцу (лобби →
    /// сессия на входе в комнату) отказы видит новый владелец — его машина восстановления
    /// (снятие публикации, уведомление, новый тракт на следующем включении) срабатывает.
    /// Ошибка отправки — задача тракта уже мертва: тракт надо считать остановленным.
    pub(crate) fn rewire_failures(
        &self,
        failures: UnboundedSender<String>,
        enhanced_failures: UnboundedSender<String>,
    ) -> Result<(), String> {
        self.control
            .send(Control::SetFailures {
                failures,
                enhanced_failures,
            })
            .map_err(|_| "тракт микрофона мёртв: перепривязать каналы отказов нельзя".to_string())
    }

    /// При передаче микрофона из лобби в комнату индикатор начинает с нуля.
    pub(crate) fn level_meter(&self) -> Arc<LevelMeter> {
        self.taps.lock().expect("мьютекс подписок не отравлен").level_meter()
    }

    /// Приёмник обработанных кадров для записи. Вызывается один раз на публикацию;
    /// отвалить подписку можно, только бросив приёмник — тракт сам уберёт мёртвый канал.
    pub(crate) fn add_tap(&self) -> std::sync::mpsc::Receiver<Vec<i16>> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.taps
            .lock()
            .expect("мьютекс подписок не отравлен")
            .recordings
            .push(tx);
        rx
    }
}

/// Проводка конвейера тракта: источник SDK, захват, каналы кадров/команд/смерти, тапы
/// записи и настройка улучшенного шумоподавления. Собирается в `MicTract::start` и целиком
/// уходит в задачу конвейера.
struct TractWiring {
    source: NativeAudioSource,
    capture: Capture,
    frames_tx: UnboundedSender<Vec<i16>>,
    frames_rx: UnboundedReceiver<Vec<i16>>,
    control_rx: UnboundedReceiver<Control>,
    ended_tx: UnboundedSender<String>,
    ended_rx: UnboundedReceiver<String>,
    taps: Arc<Mutex<Taps>>,
    enhanced_noise_suppression: bool,
    failures: UnboundedSender<String>,
    enhanced_failures: UnboundedSender<String>,
}

/// Запускает задачу конвейера на текущем runtime (сессия всегда внутри tokio).
fn rt_spawn(wiring: TractWiring) {
    tokio::spawn(run_tract(wiring));
}

/// Цикл конвейера: кадры захвата обрабатываются и уходят в источник и подписчикам,
/// команды владельца применяются на ходу. Возврат — тракт остановлен, причина в `failures`.
async fn run_tract(wiring: TractWiring) {
    let TractWiring {
        source,
        mut capture,
        frames_tx,
        mut frames_rx,
        mut control_rx,
        ended_tx,
        mut ended_rx,
        taps,
        enhanced_noise_suppression,
        mut failures,
        mut enhanced_failures,
    } = wiring;
    let mut denoise = DenoiseState::new();
    let mut gate = SpeechGate::new();
    let mut autogain = AutoGain::new();
    let mut assembler = FrameAssembler::default();
    // Улучшенное шумоподавление: нить резидентная (тёплый старт, OPEN_WORK, OW-9) —
    // создаётся со стартом тракта и прогревается в фоне, включение тумблера не ждёт
    // постройки модели, выключение паркует нить. Эффективный фильтр — DFN только при
    // включённом тумблере, это считает сама машина. Остановка тракта роняет `dfn`
    // вместе с нитью — память модели освобождается (спека A9, раздел 4).
    let mut dfn = DfnFilter::new(ThreadStage::spawn(), ThreadStage::spawn);
    if enhanced_noise_suppression {
        dfn.set_requested(true);
    }
    loop {
        tokio::select! {
            command = control_rx.recv() => match command {
                Some(Control::SetEnhancedNoiseSuppression(on)) => dfn.set_requested(on),
                Some(Control::SwitchDevice(device)) => {
                    // Старый захват останавливается при Drop (нить дожидается join).
                    drop(capture);
                    // Кадры прежнего захвата, уже летящие в канале, и хвост assembler'а
                    // выкидываем: в эфир они не нужны.
                    while frames_rx.try_recv().is_ok() {}
                    assembler = FrameAssembler::default();
                    // Очередь источника чистится: хвост прежнего устройства не попадает в эфир.
                    source.clear_buffer();
                    // Нить DFN продолжается: её состояние сходится за секунду,
                    // история кадров прежнего устройства сбрасывается.
                    dfn.on_device_switch();
                    match Capture::start(device, frames_tx.clone(), ended_tx.clone()) {
                        Ok(new) => capture = new,
                        Err(error) => {
                            let _ = failures.send(error);
                            return;
                        }
                    }
                }
                Some(Control::SetFailures {
                    failures: new_failures,
                    enhanced_failures: new_enhanced_failures,
                }) => {
                    // С этого момента отказы видит новый владелец тракта: прежние отправители
                    // роняются, задача лобби завершается по закрытию своих каналов.
                    failures = new_failures;
                    enhanced_failures = new_enhanced_failures;
                }
                None => return, // владелец бросил тракт: канал команд закрыт
            },
            ended = ended_rx.recv() => match ended {
                Some(error) => { let _ = failures.send(error); return; }
                None => return, // канал смерти закрылся — тракт останавливается
            },
            samples = frames_rx.recv() => match samples {
                Some(samples) => {
                    assembler.push(&samples);
                    while let Some(frame) = assembler.next_frame() {
                        let (processed, prob) = process_frame(&frame, &mut denoise);
                        // Машина DFN возвращает кадры для эфира в порядке ухода: обычный
                        // путь — один, в накоплении — ни одного, в конце обратного перехода
                        // — четыре (смесь и накопленные RNNoise подряд). take нити внутри
                        // process блокирует: в норме 0,43–2,7 мс — меньше такта захвата;
                        // в худшем случае (зависшая нить) — до 2 с, аварийный путь:
                        // завершится Failed, тракт останется на RNNoise.
                        for (mut air, air_prob) in dfn.process(&frame, &processed, prob) {
                            // Гейт до автогейна: автогейн измеряет и усиливает только речь.
                            // Вероятность кадра воздуха: в режимах DFN — того кадра,
                            // которому соответствует выход DFN (спека A9, раздел 4).
                            let factor = gate.process(air_prob);
                            apply_factor(&mut air, factor);
                            autogain.process(&mut air);
                            let audio = AudioFrame {
                                data: air.clone().into(),
                                sample_rate: RATE,
                                num_channels: 1,
                                samples_per_channel: FRAME as u32,
                            };
                            if source.capture_frame(&audio).await.is_err() {
                                let _ = failures.send("источник микрофона закрылся".to_string());
                                return;
                            }
                            taps.lock().expect("мьютекс подписок не отравлен").publish(&air);
                        }
                        // Ошибка нити DFN не останавливает тракт: воздух уже на RNNoise.
                        // Причина уходит в сессию — та пишет её в журнал и показывает окну
                        // (спека A9, раздел 4), своего логирования здесь нет.
                        if let Some(error) = dfn.take_failure() {
                            let _ = enhanced_failures.send(error);
                        }
                    }
                }
                None => {
                    // Канал кадров закрылся совсем (владелец бросил тракт): теоретическая
                    // страховка, в обычной работе сюда не попадаем.
                    return;
                }
            },
        }
    }
}

/// Индикатор один на тракт. Когда окно закрывает лобби или микрофон заглушён,
/// владелец отпускает индикатор и тракт перестаёт вычислять уровень.
#[derive(Default)]
struct Taps {
    level: Weak<LevelMeter>,
    recordings: Vec<std::sync::mpsc::Sender<Vec<i16>>>,
}

impl Taps {
    fn level_meter(&mut self) -> Arc<LevelMeter> {
        let meter = Arc::default();
        self.level = Arc::downgrade(&meter);
        meter
    }

    fn publish(&mut self, samples: &[i16]) {
        if let Some(meter) = self.level.upgrade() {
            meter.push(samples);
        }
        self.recordings.retain(|tap| tap.send(samples.to_vec()).is_ok());
    }
}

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

/// Порог открытия гейта: prob от этого значения и выше — речь, цель фактора 1.0.
const GATE_OPEN_PROB: f32 = 0.5;
/// Порог закрытия гейта: prob ниже — не-речь, цель фактора 0.0; между порогами
/// текущее состояние держится (гистерезис).
const GATE_CLOSE_PROB: f32 = 0.3;
/// Шаг роста фактора за кадр: полное открытие за 2 кадра (20 мс) — начало фразы не режется.
const GATE_ATTACK_STEP: f32 = 0.5;
/// Число кадров закрытия (400 мс): шаг падения 1.0 / `GATE_RELEASE_FRAMES` за кадр.
const GATE_RELEASE_FRAMES: f32 = 40.0;

/// Кадр через `RNNoise`. Выключателя нет — `RNNoise` работает всегда. Второй элемент — вероятность
/// речи от фильтра для гейта A5.
pub fn process_frame(frame: &[i16; 480], denoise: &mut DenoiseState<'static>) -> (Vec<i16>, f32) {
    let input: [f32; 480] = frame.map(pcm_f32);
    let mut output = [0f32; 480];
    let prob = denoise.process_frame(&mut output, &input);
    (output.iter().map(|&sample| pcm_i16(sample)).collect(), prob)
}

/// Гейт по детектору речи (A5): гасит не-речь ДО автогейна, чтобы усиление не поднимало
/// остатки шума в паузах. Детектор — сам `RNNoise`: работает всегда. Открытие быстрое
/// (20 мс), закрытие медленное (400 мс).
pub(crate) struct SpeechGate {
    /// Текущий фактор кадра: 1.0 — речь, 0.0 — пауза (цифровой ноль).
    factor: f32,
}

impl SpeechGate {
    pub(crate) fn new() -> Self {
        // До первой речи гейт закрыт: пауза до начала фразы — тишина.
        Self { factor: 0.0 }
    }

    /// Обновляет фактор по вероятности речи кадра и возвращает его.
    pub(crate) fn process(&mut self, prob: f32) -> f32 {
        let target = if prob >= GATE_OPEN_PROB {
            1.0
        } else if prob < GATE_CLOSE_PROB {
            0.0
        } else {
            self.factor // гистерезис: между порогами цель не меняется
        };
        let step = if target > self.factor {
            GATE_ATTACK_STEP
        } else {
            -1.0 / GATE_RELEASE_FRAMES
        };
        // До цели остался не больше шага — ставим цель точно (без накопления ошибки f32).
        self.factor = if (target - self.factor).abs() <= step.abs() + 1e-6 {
            target
        } else {
            self.factor + step
        };
        self.factor
    }
}

/// Гасит кадр множителем фактора гейта с округлением и клампом в i16.
fn apply_factor(frame: &mut [i16], factor: f32) {
    for sample in frame.iter_mut() {
        *sample = pcm_i16(f32::from(*sample) * factor);
    }
}

/// Целевой уровень речи, RMS в масштабе 16-бит PCM (≈ −26 dBFS).
const TARGET_RMS: f32 = 1600.0;
/// Потолок усиления (+24 дБ); ослабления нет, кроме защиты от клиппинга.
const MAX_GAIN: f32 = 16.0;
/// Пол усиления: тише цели речь не ослабляется.
const MIN_GAIN: f32 = 1.0;
/// Скорость сглаживания RMS речи (≈330 мс) — экспоненциальное среднее по речевым кадрам.
const RMS_ALPHA: f32 = 0.03;
/// Порог речевого кадра, RMS (≈ −58 dBFS): тише — пауза, состояние не меняется.
const SILENCE_RMS: f32 = 40.0;
/// Максимальное движение усиления за кадр 10 мс (±0,26 дБ) — без скачков внутри слова.
const GAIN_STEP: f32 = 1.03;
/// Потолок пика кадра: усиление ограничивается так, чтобы пик не превысил это значение.
const DE_CLIP_PEAK: f32 = 30000.0;

/// Стадия автогейна тракта микрофона: заменяет выключенный AGC SDK для тихих
/// микрофонов. Работает всегда (без переключателя): речевые кадры экспоненциально
/// сглаживаются в `speech_rms`, усиление подтягивает речь к `TARGET_RMS`, движение
/// усиления ограничено, громкие кадры дополнительно ограничены защитой от клиппинга.
pub(crate) struct AutoGain {
    /// Текущее усиление (применяется с поправкой на пик кадра).
    gain: f32,
    /// Сглаженный RMS речи; 0 — речевых кадров ещё не было.
    speech_rms: f32,
}

impl AutoGain {
    pub(crate) fn new() -> Self {
        Self {
            gain: 1.0,
            speech_rms: 0.0,
        }
    }

    /// Обрабатывает кадр на месте: обновляет оценку речи и усиление, применяет усиление.
    pub(crate) fn process(&mut self, frame: &mut [i16]) {
        let rms = (frame.iter().map(|&s| f32::from(s).powi(2)).sum::<f32>() / frame.len() as f32).sqrt();
        if rms > SILENCE_RMS {
            // Первый речевой кадр инициализирует оценку, чтобы не тянуть её от нуля.
            self.speech_rms = if self.speech_rms == 0.0 {
                rms
            } else {
                self.speech_rms + (rms - self.speech_rms) * RMS_ALPHA
            };
            let desired = (TARGET_RMS / self.speech_rms).clamp(MIN_GAIN, MAX_GAIN);
            // Усиление движется к желаемому не быстрее GAIN_STEP раз за кадр, в обе стороны.
            self.gain = if desired > self.gain {
                (self.gain * GAIN_STEP).min(desired)
            } else {
                (self.gain / GAIN_STEP).max(desired)
            };
        }
        // Тише порога — пауза: оценка речи и усиление не меняются.
        let peak = frame.iter().map(|&s| f32::from(s).abs()).fold(1.0f32, f32::max);
        let applied = self.gain.min(DE_CLIP_PEAK / peak);
        for sample in frame.iter_mut() {
            *sample = pcm_i16(f32::from(*sample) * applied);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paused_meter_keeps_only_the_current_level_and_recording_gets_every_frame() {
        let mut taps = Taps::default();
        let meter = taps.level_meter();
        let loud = [i16::MAX; FRAME];
        for _ in 0..10_000 {
            taps.publish(&loud);
        }
        assert!(taps.recordings.is_empty(), "индикатор не подписывается на копии звука");
        let (tx, rx) = std::sync::mpsc::channel();
        taps.recordings.push(tx);
        let silence = [0; FRAME];
        for _ in 0..150 {
            taps.publish(&silence);
        }
        assert_eq!(meter.poll(), 0.0, "за время паузы старый пик успел погаснуть");
        taps.publish(&loud);
        assert!(meter.poll() > 0.9);
        drop(meter);
        assert!(taps.level.upgrade().is_none());
        taps.publish(&silence);
        for _ in 0..150 {
            assert_eq!(rx.try_recv().unwrap(), silence);
        }
        assert_eq!(rx.try_recv().unwrap(), loud);
        assert_eq!(rx.try_recv().unwrap(), silence);
        assert!(rx.try_recv().is_err());
    }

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
        assert_eq!(
            assembler.next_frame().unwrap().to_vec(),
            (480..480 + 480).collect::<Vec<_>>()
        );
        assert!(assembler.next_frame().is_none(), "осталось 100 отсчётов — не кадр");
    }

    #[test]
    fn silence_stays_silence() {
        let frame = [0i16; 480];
        let mut denoise = DenoiseState::new();
        let (out, _) = process_frame(&frame, &mut denoise);
        assert!(out.iter().all(|&sample| sample == 0));
    }

    /// Синусоида 440 Гц с заданной амплитудой — кадр на 480 отсчётов (10 мс при 48 кГц).
    fn sine_frame(amp: f64) -> [i16; 480] {
        std::array::from_fn(|i| (amp * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / 48000.0).sin()) as i16)
    }

    /// Среднеквадратичный уровень кадра.
    fn rms(frame: &[i16]) -> f32 {
        (frame.iter().map(|&s| f32::from(s).powi(2)).sum::<f32>() / frame.len() as f32).sqrt()
    }

    #[test]
    fn quiet_speech_is_brought_toward_target() {
        // Синтетическая «тихая речь» RMS ≈ 200: автогейн должен подтянуть её к цели 1600.
        let mut autogain = AutoGain::new();
        let frame = sine_frame(283.0);
        let mut out_rms = 0.0f32;
        for step in 0..400 {
            let mut out = frame.to_vec();
            autogain.process(&mut out);
            if step >= 300 {
                out_rms += rms(&out);
            }
        }
        out_rms /= 100.0;
        assert!((800.0..=2400.0).contains(&out_rms), "RMS выхода {out_rms} вне 800…2400");
    }

    #[test]
    fn loud_speech_is_not_amplified_and_not_clipped() {
        // Громкая речь RMS ≈ 3000: усиление остаётся ≈ 1, клиппинга нет.
        let mut autogain = AutoGain::new();
        let frame = sine_frame(4243.0);
        let mut out_rms = 0.0f32;
        let mut peak = 0i32;
        for _ in 0..200 {
            let mut out = frame.to_vec();
            autogain.process(&mut out);
            out_rms += rms(&out);
            peak = peak.max(out.iter().map(|&s| i32::from(s)).max().unwrap_or(0));
        }
        out_rms /= 200.0;
        assert!(peak <= 32767, "пик выхода {peak} превысил диапазон");
        assert!(
            (2800.0..=3400.0).contains(&out_rms),
            "RMS выхода {out_rms} вне 2800…3400"
        );
    }

    #[test]
    fn silence_does_not_move_the_gain() {
        // 100 кадров тишины: усиление не поднимается, выход — нули; затем речевой кадр
        // проходит почти без усиления (тишина усиление не подняла).
        let mut autogain = AutoGain::new();
        let silence = [0i16; 480];
        for _ in 0..100 {
            let mut out = silence.to_vec();
            autogain.process(&mut out);
            assert!(out.iter().all(|&s| s == 0), "тишина должна остаться тишиной");
        }
        assert!(autogain.gain < 1.01, "тишина подняла усиление до {}", autogain.gain);
        let speech = sine_frame(1600.0 * f64::from(std::f32::consts::SQRT_2)); // RMS ≈ 1600
        let mut out = speech.to_vec();
        autogain.process(&mut out);
        let gain_applied = rms(&out) / rms(&speech);
        assert!(
            gain_applied < 1.05,
            "усиление речевого кадра {gain_applied} заметно больше 1"
        );
    }

    #[test]
    fn de_clip_limits_the_gain_on_loud_frames() {
        // Прогрев на тихой речи поднимает усиление; затем кадр с пиком 31000 — защита
        // от клиппинга ограничивает усиление, выход не задвоен и не порезан в ноль.
        let mut autogain = AutoGain::new();
        let quiet = sine_frame(283.0);
        for _ in 0..200 {
            let mut out = quiet.to_vec();
            autogain.process(&mut out);
        }
        assert!(autogain.gain > 1.5, "прогрев не поднял усиление ({})", autogain.gain);
        let loud = sine_frame(31000.0); // пик ≈ 31000
        let mut out = loud.to_vec();
        autogain.process(&mut out);
        let peak = out.iter().map(|&s| i32::from(s)).max().unwrap_or(0);
        assert!(peak <= 32767, "пик выхода {peak} превысил диапазон");
        assert!(peak >= 28000, "пик выхода {peak} порезан в ноль");
    }

    #[test]
    fn gain_is_capped_at_the_ceiling() {
        // Очень тихая речь RMS ≈ 60: усиление упирается в потолок 16.0, выше не растёт.
        let mut autogain = AutoGain::new();
        let frame = sine_frame(85.0);
        let mut out_rms = 0.0f32;
        for step in 0..400 {
            let mut out = frame.to_vec();
            autogain.process(&mut out);
            if step >= 300 {
                out_rms += rms(&out);
            }
        }
        out_rms /= 100.0;
        assert_eq!(autogain.gain, 16.0, "усиление {} не упёрлось в потолок", autogain.gain);
        assert!((800.0..=1100.0).contains(&out_rms), "RMS выхода {out_rms} вне 800…1100");
    }

    #[test]
    fn constant_offset_is_attenuated_by_the_filter() {
        // Постоянное смещение (DC) — не речь: RNNoise глушит его заметно. Якорь активности
        // фильтра на масштабе ±32768. Стимул не тон и не белый шум: тон фильтр считает
        // речью, симметричный белый шум почти не ослабляет (замеры при исполнении шага 9).
        let mut denoise = DenoiseState::new();
        let frame = [16_000i16; 480];
        let mut power_in = 0.0f64;
        let mut power_out = 0.0f64;
        let mut count = 0usize;
        for step in 0..30 {
            let (out, _) = process_frame(&frame, &mut denoise);
            if step >= 10 {
                power_in += frame.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>();
                power_out += out.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>();
                count += 480;
            }
        }
        // Выход не громче половины входа по среднеквадратичному уровню (−6 дБ).
        assert!(
            power_out <= power_in / 4.0,
            "RMS выхода {} против входа {} ({} отсчётов)",
            (power_out / count as f64).sqrt(),
            (power_in / count as f64).sqrt(),
            count
        );
    }

    #[test]
    fn gate_opens_fast_on_speech() {
        // Речь (prob 0.9): фактор 1.0 не позже второго кадра — начало фразы не режется.
        let mut gate = SpeechGate::new();
        let factors: Vec<f32> = (0..3).map(|_| gate.process(0.9)).collect();
        assert!(
            factors[1] >= 1.0,
            "фактор на 2-м кадре {} — открытие медленнее 20 мс",
            factors[1]
        );
    }

    #[test]
    fn gate_closes_slowly_after_speech() {
        // После открытого состояния пауза (prob 0.1): линейное падение до 0.0 ровно за 40 кадров.
        let mut gate = SpeechGate::new();
        gate.process(0.9);
        assert_eq!(gate.process(0.9), 1.0, "открытое состояние не установлено");
        let mut factors = Vec::new();
        for _ in 0..40 {
            factors.push(gate.process(0.1));
        }
        for (step, factor) in factors.iter().enumerate() {
            let expected = 1.0 - (step as f32 + 1.0) / GATE_RELEASE_FRAMES;
            assert!(
                (factor - expected.max(0.0)).abs() < 1e-4,
                "кадр {step}: фактор {factor} против линейного {expected}"
            );
        }
        assert_eq!(factors[39], 0.0, "через 40 кадров (400 мс) гейт должен быть закрыт");
    }

    #[test]
    fn gate_holds_between_thresholds() {
        // Гистерезис: prob между порогами состояние не меняет.
        let mut open = SpeechGate::new();
        open.process(0.9);
        open.process(0.9); // гейт открыт полностью
        for _ in 0..20 {
            assert_eq!(open.process(0.4), 1.0, "открытый гейт закрылся на prob 0.4");
        }
        let mut closed = SpeechGate::new();
        closed.process(0.1);
        for _ in 0..20 {
            assert_eq!(closed.process(0.4), 0.0, "закрытый гейт открылся на prob 0.4");
        }
    }

    #[test]
    fn gate_factor_never_jumps() {
        // При любых prob фактор движется не быстрее шагов открытия (+0.5) и закрытия (−0.025).
        let mut gate = SpeechGate::new();
        let mut previous = gate.process(0.0);
        let probs = [1.0, 0.0, 0.4, 0.9, 0.2, 0.5, 0.35, 0.0, 1.0, 0.1];
        for &prob in &probs {
            for _ in 0..5 {
                let factor = gate.process(prob);
                let delta = factor - previous;
                assert!(delta <= GATE_ATTACK_STEP + 1e-4, "скачок вверх {delta} на prob {prob}");
                assert!(
                    delta >= -1.0 / GATE_RELEASE_FRAMES - 1e-4,
                    "скачок вниз {delta} на prob {prob}"
                );
                previous = factor;
            }
        }
    }

    #[test]
    fn silence_passes_through_gate_zero() {
        // Закрытый гейт гасит кадр в цифровой ноль; автогейн нули не усиливает.
        let mut gate = SpeechGate::new();
        gate.process(0.1);
        let factor = gate.process(0.1);
        let mut frame: Vec<i16> = (1..=480).collect();
        apply_factor(&mut frame, factor);
        assert!(frame.iter().all(|&s| s == 0), "кадр под нулевым фактором не нулевой");
        let mut autogain = AutoGain::new();
        autogain.process(&mut frame);
        assert!(frame.iter().all(|&s| s == 0), "автогейн усилил погашенные нули");
    }
}
