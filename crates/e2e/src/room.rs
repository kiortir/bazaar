//! Участник приёмки: одна настоящая сессия клиента (`session::spawn`) со своим
//! runtime, каналом команд и очередью событий. Без аудиоустройств: `audio: None`,
//! микрофон — синтетическое устройство приёмки (`synthetic:…`, спека 2026-11-27-e2e).
//! «Тёплый» вход (`join_warm`) поднимает настоящий лобби-тракт (`LobbyAudio`) на
//! синтетике — путь проверки У8.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use egui::Context;
use kiotalk_client::audio::devices::LobbyAudio;
use kiotalk_client::session::{
    self, ParticipantRow, RecordingState, SessionCommand, SessionSink, Sharing, Target, UiEvent, WarmMic,
};
use kiotalk_client::share::cursor::CursorState;
use kiotalk_client::share::view::{LatestFrame, ScreenTarget};

/// Идущий участник: сессия жива, пока жив `Member`; конец встречи — события
/// `Left`/`JoinFailed` в очереди, а не состояние структуры.
pub struct Member {
    commands: tokio::sync::mpsc::UnboundedSender<SessionCommand>,
    events: tokio::sync::mpsc::UnboundedReceiver<UiEvent>,
    /// Последний декодированный кадр позволяет отличить объявленный показ от работающего.
    pub frame: Arc<LatestFrame>,
    /// Собственное изображение и размер области предпросмотра в окне отправителя.
    pub preview: Arc<LatestFrame>,
    pub preview_target: Arc<ScreenTarget>,
    /// Runtime живёт вместе с участником: задача сессии крутится в нём.
    rt: tokio::runtime::Runtime,
}

impl Member {
    /// Входит в комнату: личность и имя ставит сервис по сессии учётки —
    /// окно их не выбирает (спека У7, Р7).
    ///
    /// # Panics
    ///
    /// Паникует, если runtime приёмки не поднялся: без него участника нет.
    #[must_use]
    pub fn join(target: Target, microphone_on: bool) -> Self {
        let rt = tokio::runtime::Runtime::new().expect("runtime приёмки");
        Self::start_session(target, microphone_on, None, rt)
    }

    /// Входит в комнату с тёплым трактом на заданном устройстве — путь проверки
    /// «устройство выдернуто» (спека У8): тракт стартует в настоящем лобби
    /// (`LobbyAudio`), сессия получает его живым тем же handover, что и окно
    /// (`take_tract` → `WarmMic`); отказы перепривязываются с лобби на сессию
    /// по-настоящему. Микрофон включён, улучшенное шумоподавление выключено,
    /// платформенного аудио нет.
    ///
    /// # Panics
    ///
    /// Паникует, если тёплый тракт на `device` не стартовал: без тракта сценарий
    /// не имеет смысла; причина — в журнале лобби.
    #[must_use]
    pub fn join_warm(target: Target, device: &str) -> Self {
        let rt = tokio::runtime::Runtime::new().expect("runtime приёмки");
        let mut lobby = LobbyAudio::start(false, false, None);
        // Тракт и задача отказов спавнятся из контекста runtime — как в окне
        // (`_guard = rt.handle().enter()` в `App`).
        {
            let _guard = rt.handle().enter();
            lobby.start_tract_for_device(Some(device.to_string()), false);
        }
        let warm = lobby
            .take_tract()
            .expect("тёплый тракт приёмки стартовал (причина — в журнале)");
        Self::start_session(target, true, Some(warm), rt)
    }

    /// Общий хвост входа: канал команд, приёмник событий и стартовая задача сессии.
    /// Тёплый тракт приходит от `join_warm` (`Some`), обычный вход идёт без него
    /// (`None`); улучшенное шумоподавление выключено, платформенного аудио нет.
    fn start_session(target: Target, microphone_on: bool, warm: Option<WarmMic>, rt: tokio::runtime::Runtime) -> Self {
        let (commands, commands_rx) = tokio::sync::mpsc::unbounded_channel();
        let (events_tx, events) = tokio::sync::mpsc::unbounded_channel();
        let frame = Arc::new(LatestFrame::default());
        let preview = Arc::new(LatestFrame::default());
        let preview_target = Arc::new(ScreenTarget::default());
        let sink = SessionSink {
            events: events_tx,
            repaint: Context::default(),
            frame: Arc::clone(&frame),
            screen: Arc::new(ScreenTarget::default()),
            cursor: Arc::new(CursorState::default()),
            preview: Arc::clone(&preview),
            preview_target: Arc::clone(&preview_target),
        };
        // Handle не держится — как в окне (`app/actions.rs`): конец приходит событием.
        // Номер встречи 0: у приёмки одна сессия на клиента, тег ни с чем не путается.
        drop(session::spawn(
            target,
            microphone_on,
            false,
            warm,
            None,
            sink,
            commands_rx,
            0,
            rt.handle(),
        ));
        Self {
            commands,
            events,
            frame,
            preview,
            preview_target,
            rt,
        }
    }

    /// Шлёт команду сессии.
    ///
    /// # Panics
    ///
    /// Паникует, если канал команд закрыт: сессия умерла раньше команды — сценарий
    /// уже не имеет смысла.
    pub fn cmd(&self, command: SessionCommand) {
        self.commands
            .send(command)
            .expect("сессия жива: канал команд не закрыт");
    }

    /// Ждёт событие по предикату. Не подошедшие копятся в дамп паники: по нему видно,
    /// что сессия делала вместо ожидаемого.
    ///
    /// # Panics
    ///
    /// Паникует по тайм-ауту с дампом всех неподошедших событий.
    pub fn expect<T>(&mut self, what: &str, timeout: Duration, parse: impl Fn(&UiEvent) -> Option<T>) -> T {
        let deadline = Instant::now() + timeout;
        let mut ignored: Vec<String> = Vec::new();
        let panic_message = |ignored: &[String]| {
            format!(
                "событие не пришло за {timeout:?}: {what}\nполучено вместо него:\n{}",
                ignored.join("\n")
            )
        };
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            // Таймер конструируется ВНУТРИ block_on: таймеры tokio требуют контекста
            // runtime, а вычисление аргументов до `block_on` идёт вне его.
            // Тайм-аут и закрытый канал означают одно: ожидаемого не будет.
            let waited = self
                .rt
                .block_on(async { tokio::time::timeout(left, self.events.recv()).await });
            let Some(event) = waited.unwrap_or(None) else {
                panic!("{}", panic_message(&ignored));
            };
            if let Some(value) = parse(&event) {
                return value;
            }
            ignored.push(format!("{event:?}"));
            assert!(Instant::now() < deadline, "{}", panic_message(&ignored));
        }
    }

    /// Ждёт `Connected`; в значении — имя комнаты.
    pub fn connected(&mut self) -> String {
        self.expect("Connected", Duration::from_secs(20), |event| match event {
            UiEvent::Connected { room } => Some(room.clone()),
            _ => None,
        })
    }

    /// Ждёт `Participants`; в значении — список.
    pub fn participants(&mut self) -> Vec<ParticipantRow> {
        self.expect("Participants", Duration::from_secs(10), |event| match event {
            UiEvent::Participants(rows) => Some(rows.clone()),
            _ => None,
        })
    }

    /// Ждёт `Participants`, где список удовлетворяет `pred`; в значении — список.
    ///
    /// # Panics
    ///
    /// Паникует по тайм-ауту с дампом неподошедших событий.
    pub fn participants_where(
        &mut self,
        what: &str,
        timeout: Duration,
        pred: impl Fn(&[ParticipantRow]) -> bool,
    ) -> Vec<ParticipantRow> {
        self.expect(what, timeout, |event| match event {
            UiEvent::Participants(rows) if pred(rows) => Some(rows.clone()),
            _ => None,
        })
    }

    /// Ждёт `Recording`; в значении — состояние записи.
    pub fn recording(&mut self) -> RecordingState {
        self.expect("Recording", Duration::from_secs(10), |event| match event {
            UiEvent::Recording(state) => Some(state.clone()),
            _ => None,
        })
    }

    /// Ждёт `Recorders` с подходящим списком; в значении — кто пишет встречу.
    ///
    /// # Panics
    ///
    /// Паникует по тайм-ауту с дампом неподошедших событий.
    pub fn recorders_where(&mut self, what: &str, timeout: Duration, pred: impl Fn(&[String]) -> bool) -> Vec<String> {
        self.expect(what, timeout, |event| match event {
            UiEvent::Recorders(names) if pred(names) => Some(names.clone()),
            _ => None,
        })
    }

    /// Ждёт `NoticeFolder`; в значении — папка с файлами записи.
    pub fn notice_folder(&mut self) -> std::path::PathBuf {
        self.expect("NoticeFolder", Duration::from_secs(15), |event| match event {
            UiEvent::NoticeFolder { folder, .. } => Some(folder.clone()),
            _ => None,
        })
    }

    /// Ждёт уровень микрофона выше `threshold`; в значении — уровень.
    ///
    /// # Panics
    ///
    /// Паникует по тайм-ауту: тон не доходит до индикатора.
    pub fn mic_level_above(&mut self, threshold: f32) -> f32 {
        self.expect("MicLevel выше порога", Duration::from_secs(10), |event| match event {
            UiEvent::MicLevel(level) if *level > threshold => Some(*level),
            _ => None,
        })
    }

    /// Ждёт `Sharing::Active`; в значении — подпись показа.
    pub fn sharing_active(&mut self) -> String {
        self.expect("Sharing::Active", Duration::from_secs(25), |event| match event {
            UiEvent::Sharing {
                state: Sharing::Active(label),
                ..
            } => Some(label.clone()),
            _ => None,
        })
    }

    /// Ждёт `Sharing::Idle`.
    pub fn sharing_idle(&mut self) {
        self.expect("Sharing::Idle", Duration::from_secs(15), |event| match event {
            UiEvent::Sharing {
                state: Sharing::Idle, ..
            } => Some(()),
            _ => None,
        });
    }

    /// Ждёт `Watching`; в значении — чей экран смотрят.
    pub fn watching(&mut self) -> Option<String> {
        self.expect("Watching", Duration::from_secs(15), |event| match event {
            UiEvent::Watching(identity) => Some(identity.clone()),
            _ => None,
        })
    }

    /// Ждёт `Left`; в значении — заметка выхода (пустая при самостоятельном выходе).
    /// Тег сессии не проверяется: у приёмки одна сессия на клиента.
    pub fn left(&mut self) -> String {
        self.expect("Left", Duration::from_secs(15), |event| match event {
            UiEvent::Left { notice, .. } => Some(notice.clone()),
            _ => None,
        })
    }

    /// Собирает всё, что накопилось в очереди без ожидания.
    pub fn drain(&mut self) -> Vec<UiEvent> {
        let mut rest = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            rest.push(event);
        }
        rest
    }
}
