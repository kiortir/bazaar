//! Устройства и уровень микрофона до входа в комнату (лобби).
//!
//! Пока участник не вошёл в комнату, окно показывает селекты микрофона и вывода и
//! индикатор уровня. Платформенное аудио — одно на всё приложение: `App` создаёт его
//! один раз и передаёт сюда и в сессию комнаты (`session.rs`) по `Arc`; ронять его
//! нельзя — при уничтожении инстанса livekit отключает аудиоподсистему целиком, и
//! следующий синхронный запрос устройств зависает навсегда (инцидент 2026-11-27,
//! «вис при выходе из комнаты»). Тракт микрофона лобби — без публикации: нужен только
//! ради тапа обработанных кадров для индикатора; на входе в комнату он останавливается
//! (`stop_tract`), а выбор устройств (`DeviceChoice`) живёт, пока открыто приложение,
//! и в `config.toml` не пишется (решение 10).

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use livekit::prelude::{PlatformAudio, PlayoutDeviceId};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::audio::tract::MicTract;
use crate::session::Device;
use crate::ui::widgets::frame_level;

/// Выбор устройств участника. `None` — системное устройство по умолчанию.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceChoice {
    pub microphone: Option<String>,
    pub output: Option<String>,
}

impl DeviceChoice {
    /// Оставляет в выборе только устройства из списков: выбранного, которого в списках
    /// больше нет, не бывает — выбор сбрасывается на системное. Пустой выбор не меняется.
    pub fn retain(&mut self, microphones: &[Device], outputs: &[Device]) {
        let listed = |devices: &[Device], id: &Option<String>| {
            id.as_deref()
                .is_some_and(|id| devices.iter().any(|device| device.id == id))
        };
        if !listed(microphones, &self.microphone) {
            self.microphone = None;
        }
        if !listed(outputs, &self.output) {
            self.output = None;
        }
    }
}

/// Падение уровня индикатора за кадр 10 мс: полный спад 1…0 за секунду.
const LEVEL_DECAY: f32 = 0.01;

/// Накопитель уровня микрофона: уровень последнего громкого кадра, между кадрами
/// линейно затухает — индикатор живой, а не мигает.
#[derive(Default)]
pub struct LevelMeter {
    level: f32,
}

impl LevelMeter {
    /// Учитывает кадр и возвращает текущий уровень. Громкий кадр поднимает уровень сразу,
    /// тишина (и пустой срез — когда кадров не было) даёт линейное затухание.
    pub fn push(&mut self, samples: &[i16]) -> f32 {
        let fresh = frame_level(samples);
        self.level = if fresh >= self.level {
            fresh
        } else {
            (self.level - LEVEL_DECAY).max(fresh)
        };
        self.level
    }

    /// Текущий уровень 0…1.
    pub fn level(&self) -> f32 {
        self.level
    }
}

/// Период повторного запроса устройств в лобби (hot-plug: включили гарнитуру —
/// селект обновится не позже этого срока).
const DEVICES_REFRESH: Duration = Duration::from_secs(5);

/// Тракт микрофона лобби и ссылка на общее платформенное аудио. Роняется вместе с собой:
/// при уничтожении останавливается тракт (владение `Option<MicTract>`); платформенное
/// аудио за `Arc` переживает лобби — им пользуется сессия комнаты.
///
/// Запросы списков устройств не ходят из UI-потока: синхронный вызов ADM — это
/// блокирующий `webrtc::BlockingCall`, который в гонке с teardown комнаты висит
/// навсегда (инцидент 2026-11-27, два дампа: UI-поток в `AdmProxy::RecordingDeviceName`
/// → `Event::Wait`, живые воркеры при этом в холостом цикле). Списки запрашиваются
/// фоновым потоком и читаются из кэша.
pub struct LobbyAudio {
    /// Выбор устройств: селекты лобби читают его, `select_*` пишет.
    pub choice: DeviceChoice,
    /// Платформенное аудио; `None` — не открылось, устройства пусты, вывод не переключается.
    audio: Option<Arc<PlatformAudio>>,
    /// Кэш списков устройств — последний ответ фонового запроса.
    devices: (Vec<Device>, Vec<Device>),
    /// Приёмник выполняющегося запроса; `None` — запроса в полёте нет.
    devices_rx: Option<std::sync::mpsc::Receiver<(Vec<Device>, Vec<Device>)>>,
    /// Момент следующего планового запроса устройств.
    devices_refresh_at: Instant,
    /// Тракт микрофона; `None` — микрофон выключен (решение 6) или тракт остановился.
    tract: Option<MicTract>,
    /// Тракт жив: задача отказов сбрасывает флаг, когда захват или источник отказали.
    alive: Arc<AtomicBool>,
    /// Тап тракта — обработанные кадры для индикатора уровня.
    tap: Option<std::sync::mpsc::Receiver<Vec<i16>>>,
    /// Накопитель уровня из кадров тапа.
    meter: LevelMeter,
}

impl LobbyAudio {
    /// Стартует аудио лобби поверх общего платформенного аудио (`audio` — клон `Arc`
    /// из `App`; `None` — подсистема не открылась). Вызывается внутри tokio-контекста:
    /// и тракт, и задача отказов спавнятся `tokio::spawn` из текущего контекста, как
    /// в `tract.rs` (в окне — под `_guard = rt.handle().enter()`).
    pub fn start(microphone_on: bool, enhanced: bool, audio: Option<Arc<PlatformAudio>>) -> Self {
        let mut lobby = Self {
            choice: DeviceChoice::default(),
            audio,
            devices: (Vec::new(), Vec::new()),
            devices_rx: None,
            devices_refresh_at: Instant::now(),
            tract: None,
            alive: Arc::new(AtomicBool::new(true)),
            tap: None,
            meter: LevelMeter::default(),
        };
        lobby.request_devices();
        if microphone_on {
            lobby.start_tract(enhanced);
        }
        lobby
    }

    /// Стартует тракт с выбранным микрофоном и открывает тап. Не открылся — причина
    /// в журнале, лобби остаётся без тракта до следующего входа в комнату.
    fn start_tract(&mut self, enhanced: bool) {
        // Свежий флаг на каждый запуск: запоздалый отказ прежнего тракта сбрасывает свой
        // флаг, а не флаг нового — живой тракт не числится выключенным.
        self.alive = Arc::new(AtomicBool::new(true));
        // Отказы тракта и улучшенного шумоподавления читает задача на текущем runtime.
        let (failures, failures_rx) = tokio::sync::mpsc::unbounded_channel();
        let (enhanced_failures, enhanced_failures_rx) = tokio::sync::mpsc::unbounded_channel();
        log_failures(failures_rx, enhanced_failures_rx, Arc::clone(&self.alive));
        match MicTract::start(self.choice.microphone.clone(), enhanced, failures, enhanced_failures) {
            Ok(tract) => {
                self.tap = Some(tract.add_tap());
                self.tract = Some(tract);
            }
            Err(error) => log::warn!("микрофон лобби: {error}"),
        }
    }

    /// Останавливает тракт лобби (на входе в комнату): захват и тап уходят, платформенное
    /// аудио остаётся — им пользуется сессия.
    pub fn stop_tract(&mut self) {
        self.tract = None;
        self.tap = None;
        self.alive = Arc::new(AtomicBool::new(true));
        self.meter = LevelMeter::default();
    }

    /// Общее платформенное аудио для сессии комнаты: клон `Arc`, подсистема не роняется.
    pub fn audio(&self) -> Option<Arc<PlatformAudio>> {
        self.audio.clone()
    }

    /// Заказывает фоновый запрос списков устройств, если запроса в полёте нет и подошёл
    /// срок. Запрос — отдельным потоком: синхронный вызов ADM из UI-потока виснет в гонке
    /// с teardown (см. док вопроса структуры). Подвисший запрос больше запросов не
    /// порождает — списки замрут, а UI останется живым.
    pub fn request_devices(&mut self) {
        if self.devices_rx.is_some() {
            return; // предыдущий запрос ещё в полёте
        }
        let Some(audio) = self.audio.clone() else {
            return; // подсистемы нет — кэш пустой
        };
        if Instant::now() < self.devices_refresh_at {
            return; // до планового срока рано
        }
        self.devices_refresh_at = Instant::now() + DEVICES_REFRESH;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let lists = (
                audio
                    .recording_devices()
                    .map(|device| Device {
                        id: device.id.as_str().to_string(),
                        name: device.name,
                    })
                    .collect(),
                audio
                    .playout_devices()
                    .map(|device| Device {
                        id: device.id.as_str().to_string(),
                        name: device.name,
                    })
                    .collect(),
            );
            let _ = tx.send(lists);
        });
        self.devices_rx = Some(rx);
    }

    /// Забирает ответ фонового запроса, если он пришёл: обновляет кэш и ужимает выбор
    /// до существующих устройств. Дёргается каждый кадр лобби — неблокирующе.
    pub fn poll_devices(&mut self) {
        let arrived = match &self.devices_rx {
            Some(rx) => match rx.try_recv() {
                Ok(lists) => Some(lists),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some((Vec::new(), Vec::new())),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
            },
            None => None,
        };
        if let Some(lists) = arrived {
            self.devices_rx = None;
            self.devices = lists;
            self.choice.retain(&self.devices.0, &self.devices.1);
        }
    }

    /// Кэш списков устройств (последний ответ фонового запроса); без подсистемы пустые.
    pub fn devices(&self) -> &(Vec<Device>, Vec<Device>) {
        &self.devices
    }

    /// Выбор микрофона: запоминается, живому тракту — переключение захвата. `None` —
    /// системное по умолчанию.
    pub fn select_microphone(&mut self, id: Option<String>) {
        self.choice.microphone.clone_from(&id);
        if let Some(tract) = &self.tract {
            tract.switch_device(id);
        }
    }

    /// Выбор устройства вывода: как `SessionCommand::SelectOutput` в `session.rs` —
    /// платформенному аудио `switch_playout_device`; ошибка — в журнал, выбор не меняется
    /// (звучит по-прежнему прежнее устройство). `None` — системное по умолчанию:
    /// вернуть платформенное аудио на него API не умеет, поэтому сбрасывается только выбор
    /// (подействует при следующем входе в комнату).
    pub fn select_output(&mut self, id: Option<String>) {
        let Some(id) = id else {
            self.choice.output = None;
            return;
        };
        let switched = match &self.audio {
            None => Err("аудиоустройства недоступны".to_string()),
            Some(audio) => audio
                .switch_playout_device(&PlayoutDeviceId::from_unchecked_guid(&id))
                .map_err(|error| error.to_string()),
        };
        match switched {
            Ok(()) => self.choice.output = Some(id),
            Err(error) => log::warn!("устройство вывода: {error}"),
        }
    }

    /// Текущий уровень микрофона 0…1 из тапа тракта. Тракта нет — ноль.
    pub fn poll_level(&mut self) -> f32 {
        let mut frames = 0;
        if let Some(tap) = &self.tap {
            // Сливаем тап целиком: за один опрос могли накопиться десятки кадров.
            while let Ok(samples) = tap.try_recv() {
                self.meter.push(&samples);
                frames += 1;
            }
        }
        if frames == 0 {
            // Кадров не было (тракт молчит или остановился): уровень продолжает спадать,
            // индикатор не замирает посреди шкалы.
            self.meter.push(&[]);
        }
        self.meter.level()
    }

    /// Стартовал ли тракт микрофона и жив ли он: с живым трактом лобби рисует селект «Микрофон»
    /// и живой индикатор уровня, без него — строку «Микрофон выключен» (решение 6).
    pub fn microphone_on(&self) -> bool {
        self.tract.is_some() && self.alive.load(Ordering::Relaxed)
    }
}

/// Пишет отказы тракта в журнал и сбрасывает флаг живого тракта: после отказа тракт считается
/// остановленным, лобби показывает «Микрофон выключен». Отказ улучшенного шумоподавления тракт
/// не останавливает. Каналы закрываются, когда тракт брошен, — задача завершается.
fn log_failures(
    mut failures: UnboundedReceiver<String>,
    mut enhanced_failures: UnboundedReceiver<String>,
    alive: Arc<AtomicBool>,
) {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                error = failures.recv() => match error {
                    Some(error) => {
                        log::warn!("микрофон лобби остановлен: {error}");
                        alive.store(false, Ordering::Relaxed);
                    }
                    None => return, // тракт брошен: канал отказов закрылся
                },
                error = enhanced_failures.recv() => match error {
                    Some(error) => log::warn!("улучшенное шумоподавление лобби: {error}"),
                    None => return,
                },
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choice_keeps_only_devices_that_are_listed() {
        let mut choice = DeviceChoice::default();
        let microphones = vec![Device {
            id: "m1".into(),
            name: "Микрофон".into(),
        }];
        choice.retain(&microphones, &[]);
        assert_eq!(choice.microphone.as_deref(), None, "пустой выбор не меняется");
        choice.microphone = Some("m1".into());
        choice.output = Some("gone".into());
        choice.retain(&microphones, &[]);
        assert_eq!(choice.microphone.as_deref(), Some("m1"));
        assert_eq!(
            choice.output.as_deref(),
            None,
            "исчезнувшее устройство сброшено на системное"
        );
    }

    #[test]
    fn level_of_no_tract_is_zero() {
        // LevelMeter — чистая часть: тракта нет, уровень ноль; кадры тишины его не поднимают.
        let mut meter = LevelMeter::default();
        assert_eq!(meter.push(&[0i16; 480]), 0.0);
        let loud: Vec<i16> = (0..480).map(|i| if i % 2 == 0 { 32_767 } else { -32_768 }).collect();
        assert!(meter.push(&loud) > 0.9);
    }

    #[test]
    fn tract_failure_reaches_the_microphone_flag() {
        // Задача отказов сбрасывает флаг тракта: с этого момента лобби считает микрофон выключенным.
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let alive = Arc::new(AtomicBool::new(true));
        let failures = tokio::sync::mpsc::unbounded_channel::<String>();
        let enhanced = tokio::sync::mpsc::unbounded_channel::<String>();
        rt.block_on(async {
            log_failures(failures.1, enhanced.1, Arc::clone(&alive));
            // Ошибка улучшенного шумоподавления тракт не останавливает.
            enhanced.0.send("нет модели".to_string()).unwrap();
            for _ in 0..50 {
                tokio::task::yield_now().await;
            }
            assert!(alive.load(Ordering::Relaxed), "DeepFilterNet ни при чём: тракт жив");
            failures.0.send("устройство исчезло".to_string()).unwrap();
            for _ in 0..50 {
                if !alive.load(Ordering::Relaxed) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        });
        assert!(!alive.load(Ordering::Relaxed), "отказ тракта остановил микрофон");
    }
}
