//! Свой тракт микрофона: WASAPI-захват → RNNoise (по переключателю) → `NativeAudioSource`.
//!
//! Захват и выдача разнесены: `capture.rs` открывает устройство и отдаёт поток кадров
//! 48 кГц моно, этот модуль режет поток на кадры по 480 отсчётов (10 мс), при включённом
//! шумоподавлении прогоняет через RNNoise и подаёт в источник SDK (`RtcAudioSource::Native`).
//! Встроенная обработка SDK у источника выключена — из-за неё глухли середины слов (ворота A1).
//! Обработанные кадры уходят копией писателю записи: в записи то, что услышали участники.

use nnnoiseless::DenoiseState;

use std::sync::{Arc, Mutex};

use livekit::webrtc::audio_frame::AudioFrame;
use livekit::webrtc::audio_source::{native::NativeAudioSource, AudioSourceOptions, RtcAudioSource};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::capture::Capture;

/// Частота тракта, Гц — как у записи.
const RATE: u32 = 48_000;
/// Очередь источника SDK, мс: сглаживает неровности темпа захвата.
const QUEUE_MS: u32 = 100;
/// Кадр RNNoise, отсчётов (10 мс при 48 кГц).
const FRAME: usize = 480;

/// Команда владельца тракту.
#[derive(Debug)]
enum Control {
    /// Включить или выключить RNNoise — со следующего кадра.
    SetNoiseSuppression(bool),
    /// Перезапустить захват на другом устройстве; `None` — системное по умолчанию.
    SwitchDevice(Option<String>),
}

/// Свой тракт микрофона. Живёт, пока опубликован: владелец держит значение и роняет
/// при выключении микрофона. Об ошибках (захват не открылся, устройство исчезло на ходу,
/// источник закрылся) сообщает в `failures`, после чего тракт надо считать остановленным.
pub struct MicTract {
    control: UnboundedSender<Control>,
    /// Приёмники обработанных кадров (запись). Мёртвые убираются при отправке.
    taps: Arc<Mutex<Vec<std::sync::mpsc::Sender<Vec<i16>>>>>,
    source: NativeAudioSource,
}

impl MicTract {
    /// Стартует тракт: источник SDK без встроенной обработки, захват устройства, задача
    /// конвейера. Захват открывается до возврата: не открылся — `Err`, публикация не начинается.
    pub fn start(
        device: Option<String>,
        noise_suppression: bool,
        failures: UnboundedSender<String>,
    ) -> Result<Self, String> {
        let source = NativeAudioSource::new(
            AudioSourceOptions { echo_cancellation: false, noise_suppression: false, auto_gain_control: false },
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
        let taps: Arc<Mutex<Vec<std::sync::mpsc::Sender<Vec<i16>>>>> = Arc::default();
        rt_spawn(
            source.clone(),
            capture,
            frames_tx,
            frames_rx,
            control_rx,
            ended_tx,
            ended_rx,
            taps.clone(),
            noise_suppression,
            failures,
        );
        Ok(Self { control, taps, source })
    }

    /// Источник для `LocalAudioTrack::create_audio_track`.
    pub fn rtc_source(&self) -> RtcAudioSource {
        RtcAudioSource::Native(self.source.clone())
    }

    /// Переключатель RNNoise: действует на очередной кадр, конвейер не перезапускает.
    pub fn set_noise_suppression(&self, on: bool) {
        let _ = self.control.send(Control::SetNoiseSuppression(on));
    }

    /// Переключение устройства при идущей публикации: захват перезапускается, источник
    /// и трек не меняются. Не открылось — ошибка уйдёт в `failures`, тракт остановится.
    pub fn switch_device(&self, device: Option<String>) {
        let _ = self.control.send(Control::SwitchDevice(device));
    }

    /// Приёмник обработанных кадров для записи. Вызывается один раз на публикацию;
    /// отвалить подписку можно, только бросив приёмник — тракт сам уберёт мёртвый канал.
    pub fn add_tap(&self) -> std::sync::mpsc::Receiver<Vec<i16>> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.taps.lock().expect("мьютокс тапов не отравлен").push(tx);
        rx
    }
}

/// Запускает задачу конвейера на текущем runtime (сессия всегда внутри tokio).
fn rt_spawn(
    source: NativeAudioSource,
    capture: Capture,
    frames_tx: UnboundedSender<Vec<i16>>,
    frames_rx: UnboundedReceiver<Vec<i16>>,
    control_rx: UnboundedReceiver<Control>,
    ended_tx: UnboundedSender<String>,
    ended_rx: UnboundedReceiver<String>,
    taps: Arc<Mutex<Vec<std::sync::mpsc::Sender<Vec<i16>>>>>,
    noise_suppression: bool,
    failures: UnboundedSender<String>,
) {
    tokio::spawn(run_tract(
        source, capture, frames_tx, frames_rx, control_rx, ended_tx, ended_rx, taps, noise_suppression, failures,
    ));
}

/// Цикл конвейера: кадры захвата обрабатываются и уходят в источник и подписчикам,
/// команды владельца применяются на ходу. Возврат — тракт остановлен, причина в `failures`.
async fn run_tract(
    source: NativeAudioSource,
    mut capture: Capture,
    frames_tx: UnboundedSender<Vec<i16>>,
    mut frames_rx: UnboundedReceiver<Vec<i16>>,
    mut control_rx: UnboundedReceiver<Control>,
    ended_tx: UnboundedSender<String>,
    mut ended_rx: UnboundedReceiver<String>,
    taps: Arc<Mutex<Vec<std::sync::mpsc::Sender<Vec<i16>>>>>,
    mut noise_suppression: bool,
    failures: UnboundedSender<String>,
) {
    let mut denoise = DenoiseState::new();
    let mut autogain = AutoGain::new();
    let mut assembler = FrameAssembler::default();
    loop {
        tokio::select! {
            command = control_rx.recv() => match command {
                Some(Control::SetNoiseSuppression(on)) => noise_suppression = on,
                Some(Control::SwitchDevice(device)) => {
                    // Старый захват останавливается при Drop (нить дожидается join).
                    drop(capture);
                    // Кадры прежнего захвата, уже летящие в канале, и хвост assembler'а
                    // выкидываем: в эфир они не нужны.
                    while frames_rx.try_recv().is_ok() {}
                    assembler = FrameAssembler::default();
                    // Очередь источника чистится: хвост прежнего устройства не попадает в эфир.
                    source.clear_buffer();
                    match Capture::start(device, frames_tx.clone(), ended_tx.clone()) {
                        Ok(new) => capture = new,
                        Err(error) => {
                            let _ = failures.send(error);
                            return;
                        }
                    }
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
                        let mut processed = process_frame(&frame, noise_suppression, &mut denoise);
                        autogain.process(&mut processed);
                        let audio = AudioFrame {
                            data: processed.clone().into(),
                            sample_rate: RATE,
                            num_channels: 1,
                            samples_per_channel: FRAME as u32,
                        };
                        if source.capture_frame(&audio).await.is_err() {
                            let _ = failures.send("источник микрофона закрылся".to_string());
                            return;
                        }
                        publish_to_taps(&taps, processed);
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

/// Отдаёт обработанные кадры подписчикам записи; отваленные каналы убирает.
fn publish_to_taps(taps: &Mutex<Vec<std::sync::mpsc::Sender<Vec<i16>>>>, samples: Vec<i16>) {
    let mut taps = taps.lock().expect("мьютокс тапов не отравлен");
    taps.retain(|tap| tap.send(samples.clone()).is_ok());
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
        Self { gain: 1.0, speech_rms: 0.0 }
    }

    /// Обрабатывает кадр на месте: обновляет оценку речи и усиление, применяет усиление.
    pub(crate) fn process(&mut self, frame: &mut [i16]) {
        let rms = (frame.iter().map(|&s| (s as f32).powi(2)).sum::<f32>() / frame.len() as f32).sqrt();
        if rms > SILENCE_RMS {
            // Первый речевой кадр инициализирует оценку, чтобы не тянуть её от нуля.
            self.speech_rms = if self.speech_rms == 0.0 { rms } else { self.speech_rms + (rms - self.speech_rms) * RMS_ALPHA };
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

    /// Синусоида 440 Гц с заданной амплитудой — кадр на 480 отсчётов (10 мс при 48 кГц).
    fn sine_frame(amp: f64) -> [i16; 480] {
        std::array::from_fn(|i| (amp * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / 48000.0).sin()) as i16)
    }

    /// Среднеквадратичный уровень кадра.
    fn rms(frame: &[i16]) -> f32 {
        (frame.iter().map(|&s| (s as f32).powi(2)).sum::<f32>() / frame.len() as f32).sqrt()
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
            peak = peak.max(out.iter().map(|&s| s as i32).max().unwrap_or(0));
        }
        out_rms /= 200.0;
        assert!(peak <= 32767, "пик выхода {peak} превысил диапазон");
        assert!((2800.0..=3400.0).contains(&out_rms), "RMS выхода {out_rms} вне 2800…3400");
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
        let speech = sine_frame(1600.0 * std::f32::consts::SQRT_2 as f64); // RMS ≈ 1600
        let mut out = speech.to_vec();
        autogain.process(&mut out);
        let gain_applied = rms(&out) / rms(&speech);
        assert!(gain_applied < 1.05, "усиление речевого кадра {gain_applied} заметно больше 1");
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
        let peak = out.iter().map(|&s| s as i32).max().unwrap_or(0);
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
