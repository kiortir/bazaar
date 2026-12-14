//! Устройства и уровень микрофона до входа в комнату (лобби).
//!
//! Пока участник не вошёл в комнату, окно показывает селекты микрофона и вывода и
//! индикатор уровня. Платформенное аудио — одно на всё приложение: `App` создаёт его
//! один раз и передаёт сюда и в сессию комнаты (`session.rs`) по `Arc`; ронять его
//! нельзя — при уничтожении инстанса livekit отключает аудиоподсистему целиком, и
//! следующий синхронный запрос устройств зависает навсегда (инцидент 2026-11-27,
//! «вис при выходе из комнаты»). Тракт микрофона лобби — без публикации: нужен только
//! ради тапа обработанных кадров для индикатора; на входе в комнату он передаётся сессии
//! живым (`take_tract`) — прогрев переиспользуется, а выбор устройств (`DeviceChoice`)
//! живёт, пока открыто приложение, и в `config.toml` не пишется (решение 10).

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use livekit::prelude::{PlatformAudio, PlayoutDeviceId};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::audio::capture::{EndpointFlow, default_endpoint_id};
use crate::audio::tract::MicTract;
use crate::session::{Device, WarmMic};
use crate::ui::widgets::frame_level;

/// Выбор устройств участника. `None` — системное устройство по умолчанию.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DeviceChoice {
    pub microphone: Option<String>,
    pub output: Option<String>,
}

/// Ответ фонового запроса устройств: списки микрофонов и вывода, системные дефолты.
type DeviceArrival = (Vec<Device>, Vec<Device>, Option<String>, Option<String>);

impl DeviceChoice {
    /// Оставляет в выборе только устройства из списков: выбранного, которого в списках
    /// больше нет, не бывает — выбор сбрасывается на системное. Пустой выбор не меняется.
    pub(crate) fn retain(&mut self, microphones: &[Device], outputs: &[Device]) {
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
pub(crate) struct LevelMeter {
    level: f32,
}

impl LevelMeter {
    /// Учитывает кадр и возвращает текущий уровень. Громкий кадр поднимает уровень сразу,
    /// тишина (и пустой срез — когда кадров не было) даёт линейное затухание.
    /// Пустой срез — законный способ продвинуть затухание без кадра: так делает
    /// `session::drain_level`, когда из тапа за кадр ничего не пришло.
    pub(crate) fn push(&mut self, samples: &[i16]) -> f32 {
        let fresh = frame_level(samples);
        self.level = if fresh >= self.level {
            fresh
        } else {
            (self.level - LEVEL_DECAY).max(fresh)
        };
        self.level
    }

    /// Текущий уровень 0…1.
    #[must_use]
    pub(crate) fn level(&self) -> f32 {
        self.level
    }
}

/// Период повторного запроса устройств в лобби (hot-plug: включили гарнитуру —
/// селект обновится не позже этого срока).
const DEVICES_REFRESH: Duration = Duration::from_secs(5);
/// Столько ждём ответа фонового запроса устройств. ADM-запрос в гонке с teardown комнаты
/// может висеть вечно (инцидент 2026-11-27); не ответивший запрос бросается, чтобы
/// селекты не замирали навсегда.
const DEAD_REQUEST_AFTER: Duration = Duration::from_secs(10);
/// Столько зависших запросов подряд переживаем, дальше — подсистема не отвечает:
/// повторов больше нет до пересборки аудио лобби. Ограничение держит очередь
/// неотвеченных `BlockingCall` в ADM конечной.
const MAX_DEAD_REQUESTS: u32 = 3;

/// Тракт микрофона лобби и ссылка на общее платформенное аудио. Роняется вместе с собой:
/// при уничтожении останавливается тракт (владение `Option<MicTract>`); платформенное
/// аудио за `Arc` переживает лобби — им пользуется сессия комнаты.
///
/// Запросы списков устройств и переключение вывода не ходят из UI-потока: синхронный
/// вызов ADM — это блокирующий `webrtc::BlockingCall`, который в гонке с teardown
/// комнаты висит навсегда (инцидент 2026-11-27, два дампа: UI-поток в
/// `AdmProxy::RecordingDeviceName` → `Event::Wait`, живые воркеры при этом в холостом
/// цикле). Списки запрашиваются фоновым потоком и читаются из кэша, вывод переключается
/// фоновым потоком, ответ читается в `poll_devices`.
pub struct LobbyAudio {
    /// Выбор устройств: селекты лобби читают его, `select_*` пишет.
    pub(crate) choice: DeviceChoice,
    /// Платформенное аудио; `None` — подсистема ещё не открылась, подъём повторяется
    /// (`App` повторяет попытку по кулдауну и подключает результат через `attach_audio`).
    audio: Option<Arc<PlatformAudio>>,
    /// Кэш списков устройств — последний ответ фонового запроса.
    devices: (Vec<Device>, Vec<Device>),
    /// Системные устройства по умолчанию из последнего ответа запроса: селекты
    /// отмечают их, пока явный выбор не сделан.
    defaults: (Option<String>, Option<String>),
    /// Приёмник выполняющегося запроса; `None` — запроса в полёте нет.
    devices_rx: Option<std::sync::mpsc::Receiver<DeviceArrival>>,
    /// Момент ухода запроса в полёте: по нему запрос признаётся зависшим.
    devices_requested_at: Option<Instant>,
    /// Сколько зависших запросов подряд: превышение `MAX_DEAD_REQUESTS` останавливает запросы.
    devices_dead: u32,
    /// Момент следующего планового запроса устройств.
    devices_refresh_at: Instant,
    /// Приёмник выполняющегося переключения вывода; `None` — переключения в полёте нет.
    output_rx: Option<std::sync::mpsc::Receiver<(String, Result<(), String>)>>,
    /// Выбор вывода, отложенный до конца переключения в полёте: последний клик побеждает.
    output_queued: Option<String>,
    /// Причина последнего неудавшегося переключения вывода — лобби показывает её строкой.
    output_error: Option<String>,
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
    #[must_use]
    pub fn start(microphone_on: bool, enhanced: bool, audio: Option<Arc<PlatformAudio>>) -> Self {
        let mut lobby = Self {
            choice: DeviceChoice::default(),
            audio,
            devices: (Vec::new(), Vec::new()),
            defaults: (None, None),
            devices_rx: None,
            devices_requested_at: None,
            devices_dead: 0,
            devices_refresh_at: Instant::now(),
            output_rx: None,
            output_queued: None,
            output_error: None,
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

    /// Стартует тракт на заданном устройстве — путь приёмки (спека У8): та же разводка,
    /// что у лоббового включения (`start_tract`): свежий флаг `alive`, каналы отказов,
    /// задача `log_failures`, устройство — в `choice` (его заберёт `take_tract`).
    /// Устройство может быть синтетическим (`synthetic:…`) — WASAPI не открывается.
    pub fn start_tract_for_device(&mut self, device: Option<String>, enhanced: bool) {
        self.choice.microphone = device;
        self.start_tract(enhanced);
    }

    /// Отдаёт живой тракт с устройством, на котором он стоит (передача сессии на входе
    /// в комнату), и закрывает индикатор: тап и метр следуют за трактом, лобби уходит.
    /// Мёртвый или не стартовавший тракт роняется здесь — сессия откроет свой.
    pub fn take_tract(&mut self) -> Option<WarmMic> {
        let alive = self.alive.load(Ordering::Relaxed);
        let tract = self.tract.take();
        // Тап и метр следуют за трактом: их место — в сессии.
        self.tap = None;
        self.meter = LevelMeter::default();
        // Свежий флаг на следующий запуск: запоздалый отказ переданного тракта сбрасывает
        // свой флаг, а не флаг нового.
        self.alive = Arc::new(AtomicBool::new(true));
        match (alive, tract) {
            (true, Some(tract)) => Some(WarmMic {
                device: self.choice.microphone.clone(),
                tract,
            }),
            (_, tract) => {
                drop(tract);
                None
            }
        }
    }

    /// Общее платформенное аудио для сессии комнаты: клон `Arc`, подсистема не роняется.
    #[must_use]
    pub fn audio(&self) -> Option<Arc<PlatformAudio>> {
        self.audio.clone()
    }

    /// Подсистемы нет: селекты пусты, приложение повторяет подъём (кулдаун в `App`).
    #[must_use]
    pub fn needs_audio(&self) -> bool {
        self.audio.is_none()
    }

    /// Подключает открывшуюся подсистему к живому лобби (повторный подъём после отказа).
    /// Тракт стартует, если микрофон включён в настройках и ещё не поднят: `start()`
    /// при `audio: None` мог не открыть его из-за отсутствия подсистемы.
    pub fn attach_audio(&mut self, audio: Arc<PlatformAudio>, microphone_on: bool, enhanced: bool) {
        self.audio = Some(audio);
        if microphone_on && self.tract.is_none() {
            self.start_tract(enhanced);
        }
    }

    /// Заказывает фоновый запрос списков устройств, если запроса в полёте нет и подошёл
    /// срок. Запрос — отдельным потоком: синхронный вызов ADM из UI-потока виснет в гонке
    /// с teardown (см. док вопроса структуры). Запрос, не ответивший за `DEAD_REQUEST_AFTER`,
    /// бросается в `poll_devices`; после `MAX_DEAD_REQUESTS` зависших подряд запросы
    /// прекращаются — подсистема считается неотвечающей.
    pub fn request_devices(&mut self) {
        if self.devices_dead >= MAX_DEAD_REQUESTS {
            return; // подсистема не отвечает: повторять бессмысленно
        }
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
        self.devices_requested_at = Some(Instant::now());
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
            // Дефолты зондируются тем же фоновым вызовом: UI-поток не блокируется.
            let defaults = (
                default_endpoint_id(EndpointFlow::Capture),
                default_endpoint_id(EndpointFlow::Render),
            );
            let _ = tx.send((lists.0, lists.1, defaults.0, defaults.1));
        });
        self.devices_rx = Some(rx);
    }

    /// Забирает ответы фоновых задач, если они пришли: обновляет кэш устройств и ужимает
    /// выбор до существующих, применяет состоявшееся переключение вывода. Зависший запрос
    /// устройств бросается по сроку — с повтором, пока не исчерпаны `MAX_DEAD_REQUESTS`.
    /// Дёргается каждый кадр лобби — неблокирующе.
    pub fn poll_devices(&mut self) {
        // Зависший запрос: приёмник бросается, счётчик растёт, следующий `request_devices`
        // заведёт новый поток (пока счётчик не исчерпан).
        if self.devices_rx.is_some()
            && self
                .devices_requested_at
                .is_some_and(|at| at.elapsed() > DEAD_REQUEST_AFTER)
        {
            self.devices_rx = None;
            self.devices_dead += 1;
            log::warn!(
                "запрос устройств не ответил за {} с ({} из {} подряд)",
                DEAD_REQUEST_AFTER.as_secs(),
                self.devices_dead,
                MAX_DEAD_REQUESTS
            );
        }
        let arrived = match &self.devices_rx {
            Some(rx) => match rx.try_recv() {
                Ok(arrival) => Some(arrival),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some((Vec::new(), Vec::new(), None, None)),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
            },
            None => None,
        };
        if let Some((microphones, outputs, default_microphone, default_output)) = arrived {
            self.devices_rx = None;
            self.devices_requested_at = None;
            self.devices_dead = 0;
            self.devices = (microphones, outputs);
            self.defaults = (default_microphone, default_output);
            self.choice.retain(&self.devices.0, &self.devices.1);
        }
        self.poll_output();
    }

    /// Ответ переключения вывода: успех запоминает выбор, отказ — причина для лобби.
    /// Отложенный свежий выбор применяется следом (последний клик побеждает).
    fn poll_output(&mut self) {
        let arrived = match &self.output_rx {
            Some(rx) => rx.try_recv().ok(),
            None => None,
        };
        if let Some((id, result)) = arrived {
            self.output_rx = None;
            match result {
                Ok(()) => {
                    self.output_error = None;
                    self.choice.output = Some(id);
                }
                Err(error) => {
                    log::warn!("устройство вывода: {error}");
                    self.output_error = Some(error);
                }
            }
            if let Some(next) = self.output_queued.take() {
                self.select_output(Some(next));
            }
        }
    }

    /// Кэш списков устройств (последний ответ фонового запроса); без подсистемы пустые.
    #[must_use]
    pub fn devices(&self) -> &(Vec<Device>, Vec<Device>) {
        &self.devices
    }

    /// Эффективный выбор для отметки в селектах: явный выбор, а где его нет — системное
    /// устройство по умолчанию (последний ответ зонда в запросе списков).
    #[must_use]
    pub(crate) fn effective_choice(&self) -> (Option<String>, Option<String>) {
        (
            self.choice.microphone.clone().or_else(|| self.defaults.0.clone()),
            self.choice.output.clone().or_else(|| self.defaults.1.clone()),
        )
    }

    /// Запрос списков устройств в полёте: поповер селекта показывает «список обновляется».
    #[must_use]
    pub fn devices_pending(&self) -> bool {
        // Подсистемы нет: попытка подъёма продолжается в фоне (`App::poll_audio`), поэтому
        // списки считаются ожидаемыми — лобби показывает «Список обновляется…», а не ошибку.
        self.devices_rx.is_some() || self.audio.is_none()
    }

    /// Причина последнего неудавшегося переключения вывода, пока её не сменило новое.
    #[must_use]
    pub fn output_error(&self) -> Option<&str> {
        self.output_error.as_deref()
    }

    /// Выбор микрофона: запоминается, живому тракту — переключение захвата. `None` —
    /// системное по умолчанию.
    pub fn select_microphone(&mut self, id: Option<String>) {
        self.choice.microphone.clone_from(&id);
        if let Some(tract) = &self.tract {
            tract.switch_device(id);
        }
    }

    /// Выбор устройства вывода: переключение платформенного аудио уходит фоновым потоком.
    /// Синхронный `switch_playout_device` из UI-потока — тот же блокирующий
    /// `webrtc::BlockingCall`, что и запросы списков: в гонке с teardown комнаты зависает
    /// навсегда (инцидент 2026-11-27, вис №3). Выбор применяется, когда переключение
    /// удалось: до тех пор звучит прежнее устройство, и селект показывает то, что звучит;
    /// отказ — в журнал и в `output_error` для строки лобби. Пока переключение в полёте,
    /// свежий выбор откладывается — последний клик побеждает. `None` — системное
    /// по умолчанию: вернуть платформенное аудио на него API не умеет, поэтому сбрасывается
    /// только выбор (подействует при следующем входе в комнату).
    pub fn select_output(&mut self, id: Option<String>) {
        let Some(id) = id else {
            self.choice.output = None;
            self.output_error = None;
            return;
        };
        let Some(audio) = self.audio.clone() else {
            let error = "аудиоустройства недоступны".to_string();
            log::warn!("устройство вывода: {error}");
            self.output_error = Some(error);
            return;
        };
        if self.output_rx.is_some() {
            // Переключение уже идёт: свежий выбор применится следом в `poll_output`.
            self.output_queued = Some(id);
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let switched = audio
                .switch_playout_device(&PlayoutDeviceId::from_unchecked_guid(&id))
                .map_err(|error| error.to_string());
            let _ = tx.send((id, switched));
        });
        self.output_rx = Some(rx);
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
    #[must_use]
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
    fn lobby_built_without_audio_reports_it_needs_audio() {
        // Подсистема не открылась: лобби сообщает о потребности — приложение повторит подъём.
        let audio = LobbyAudio::start(false, false, None);
        assert!(audio.needs_audio());
    }

    #[test]
    fn devices_pending_while_subsystem_is_missing() {
        // Подсистемы нет: попытка подъёма продолжается в фоне, поэтому списки считаются
        // ожидаемыми — лобби показывает «Список обновляется…», а не «Устройства не найдены».
        let audio = LobbyAudio::start(false, false, None);
        assert!(audio.devices_pending(), "без подсистемы списки ещё придут");
    }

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
    fn output_selection_without_audio_reports_the_error_and_reset_clears_it() {
        // Подсистемы нет: выбор не меняется, причина остаётся для строки лобби;
        // сброс на системное чистит и её.
        let mut audio = LobbyAudio::start(false, false, None);
        audio.select_output(Some("out1".into()));
        assert_eq!(audio.choice.output.as_deref(), None, "переключиться было нечем");
        assert_eq!(
            audio.output_error(),
            Some("аудиоустройства недоступны"),
            "причина показана лобби"
        );
        audio.select_output(None);
        assert_eq!(audio.choice.output.as_deref(), None);
        assert_eq!(audio.output_error(), None, "сброс чистит причину");
    }

    #[test]
    #[expect(clippy::float_cmp, reason = "без тракта уровень строго нулевой")]
    fn taking_the_tract_without_one_hands_over_nothing() {
        // Микрофон выключен (`start(false, …)`): тракта нет — передавать нечего, индикатор чист.
        let mut audio = LobbyAudio::start(false, false, None);
        assert!(audio.take_tract().is_none());
        assert_eq!(audio.poll_level(), 0.0);
    }

    #[test]
    #[expect(clippy::float_cmp, reason = "тишина даёт точный ноль")]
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

    #[test]
    fn unchosen_selects_mark_the_system_defaults() {
        // Явного выбора нет: селекты отмечают системные устройства по умолчанию — те,
        // с которыми де-факто работает звук. Явный выбор сильнее дефолта.
        let mut audio = LobbyAudio::start(false, false, None);
        assert_eq!(
            audio.effective_choice(),
            (None, None),
            "дефолтов без ответа запроса ещё нет"
        );
        audio.defaults = (Some("m1".into()), Some("out1".into()));
        assert_eq!(
            audio.effective_choice(),
            (Some("m1".into()), Some("out1".into())),
            "дефолт отмечен, пока выбор не сделан"
        );
        audio.choice.microphone = Some("m2".into());
        audio.choice.output = Some("out2".into());
        assert_eq!(
            audio.effective_choice(),
            (Some("m2".into()), Some("out2".into())),
            "явный выбор сильнее дефолта"
        );
    }
}
