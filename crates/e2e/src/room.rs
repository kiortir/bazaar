//! Участник приёмки: одна настоящая сессия клиента (`session::spawn`) со своим
//! runtime, каналом команд и очередью событий. Без аудиоустройств: `audio: None`,
//! микрофон — синтетическое устройство приёмки (`synthetic:…`, спека 2026-11-27-e2e).

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use egui::Context;
use kiotalk_client::session::{
    self, ParticipantRow, RecordingState, SessionCommand, SessionSink, Sharing, Target, UiEvent,
};
use kiotalk_client::share::cursor::CursorState;
use kiotalk_client::share::view::{LatestFrame, ScreenTarget};

/// Идущий участник: сессия жива, пока жив `Member`; конец встречи — события
/// `Left`/`JoinFailed` в очереди, а не состояние структуры.
pub struct Member {
    commands: tokio::sync::mpsc::UnboundedSender<SessionCommand>,
    events: tokio::sync::mpsc::UnboundedReceiver<UiEvent>,
    /// Runtime живёт вместе с участником: задача сессии крутится в нём.
    rt: tokio::runtime::Runtime,
}

impl Member {
    /// Входит в комнату: токен сессия берёт сама, у сервиса по секрету ссылки.
    ///
    /// # Panics
    ///
    /// Паникует, если runtime приёмки не поднялся: без него участника нет.
    #[must_use]
    pub fn join(target: &Target, name: &str, microphone_on: bool) -> Self {
        let rt = tokio::runtime::Runtime::new().expect("runtime приёмки");
        let (commands, commands_rx) = tokio::sync::mpsc::unbounded_channel();
        let (events_tx, events) = tokio::sync::mpsc::unbounded_channel();
        let sink = SessionSink {
            events: events_tx,
            repaint: Context::default(),
            frame: Arc::new(LatestFrame::default()),
            screen: Arc::new(ScreenTarget::default()),
            cursor: Arc::new(CursorState::default()),
            preview: Arc::new(LatestFrame::default()),
            preview_target: Arc::new(ScreenTarget::default()),
        };
        // Handle не держится — как в окне (`app/actions.rs`): конец приходит событием.
        drop(session::spawn(
            target.clone(),
            name.to_string(),
            microphone_on,
            false,
            None,
            sink,
            commands_rx,
            rt.handle(),
        ));
        Self { commands, events, rt }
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
            let waited = tokio::time::timeout(left, self.events.recv());
            // Тайм-аут и закрытый канал означают одно: ожидаемого не будет.
            let Some(event) = self.rt.block_on(waited).unwrap_or(None) else {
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

    /// Ждёт `Recording`; в значении — состояние записи.
    pub fn recording(&mut self) -> RecordingState {
        self.expect("Recording", Duration::from_secs(10), |event| match event {
            UiEvent::Recording(state) => Some(state.clone()),
            _ => None,
        })
    }

    /// Ждёт `Sharing`; в значении — состояние показа.
    pub fn sharing(&mut self) -> Sharing {
        self.expect("Sharing", Duration::from_secs(20), |event| match event {
            UiEvent::Sharing(sharing) => Some(sharing.clone()),
            _ => None,
        })
    }

    /// Ждёт `Left`; в значении — заметка выхода (пустая при самостоятельном выходе).
    pub fn left(&mut self) -> String {
        self.expect("Left", Duration::from_secs(15), |event| match event {
            UiEvent::Left { notice } => Some(notice.clone()),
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
