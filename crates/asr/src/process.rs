//! Блокирующий диспетчер для фонового потока. Обрабатывает одну дорожку за раз.
//! Путь передаёт локальный владелец установленного пакета, никогда удалённая сторона.

#[cfg(test)]
mod tests;
mod windows;

use std::{
    env,
    io::{self, BufReader, Seek},
    os::windows::{io::OwnedHandle, process::CommandExt},
    path::Path,
    process::{Child, ChildStdin, Command as Process, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    time::{Duration, Instant},
};

use kiotalk_core::transcript::worker::TrackResult;
use serde::Deserialize;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::{
    bundle::Track,
    protocol::{Backend, Code, Command, Language, Model, read_line, send},
};
use windows::Remote;

const IDLE: Duration = Duration::from_secs(120);
const CANCEL: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(100);
const MAX_RESPONSE: usize = 32 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Ошибка канала модуля распознавания")]
    Channel(#[from] io::Error),
    #[error("Неверный ответ модуля распознавания")]
    Protocol,
    #[error("Модуль распознавания сообщил об ошибке {0:?}")]
    Worker(Code),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    protocol: u32,
    request_id: String,
    #[serde(rename = "type")]
    kind: String,
    pub engine: String,
    pub build: String,
    pub model: Model,
    pub backend: Backend,
    pub device: String,
    pub device_index: u16,
    capabilities: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    protocol: u32,
    request_id: String,
    track_id: String,
    #[serde(rename = "type")]
    kind: String,
    processed_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Failure {
    protocol: u32,
    request_id: String,
    #[serde(rename = "type")]
    kind: String,
    code: Code,
}

#[derive(Deserialize)]
struct Header<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    protocol: u32,
    request_id: String,
}

fn parse<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, Error> {
    serde_json::from_slice(bytes).map_err(|_| Error::Protocol)
}

fn kind<'a>(line: &'a [u8], id: &str) -> Result<&'a str, Error> {
    let header: Header<'_> = parse(line)?;
    if header.protocol != 1 || header.request_id != id {
        return Err(Error::Protocol);
    }
    if header.kind == "error" {
        let error: Failure = parse(line)?;
        if error.protocol != 1 || error.kind != "error" || error.request_id != id {
            return Err(Error::Protocol);
        }
        return Err(Error::Worker(error.code));
    }
    Ok(header.kind)
}

struct Channel<W = ChildStdin> {
    input: W,
    output: Receiver<Vec<u8>>,
}

impl<W: io::Write> Channel<W> {
    fn handshake(&self, cancel: &AtomicBool, timeout: Duration) -> Result<Vec<u8>, Error> {
        let deadline = Instant::now() + timeout;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Worker(Code::Cancelled));
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(Error::Worker(Code::Timeout));
            }
            if let Some(line) = self.receive(POLL.min(deadline - now))? {
                return Ok(line);
            }
        }
    }

    fn receive(&self, wait: Duration) -> Result<Option<Vec<u8>>, Error> {
        match self.output.recv_timeout(wait) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }

    fn result(
        &mut self,
        id: &str,
        track: &Track<impl Sized>,
        cancelled: impl Fn() -> bool,
        mut report: impl FnMut(u64),
    ) -> Result<TrackResult, Error> {
        let mut bytes = 0;
        let mut replies = Vec::new();
        let mut processed = None;
        let mut deadline = Instant::now() + IDLE;
        let mut stopping = false;
        loop {
            if !stopping && cancelled() {
                send(
                    &mut self.input,
                    &Command::Cancel {
                        protocol: 1,
                        request_id: id.into(),
                    },
                )?;
                stopping = true;
                deadline = Instant::now() + CANCEL;
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(Error::Worker(if stopping { Code::Cancelled } else { Code::Timeout }));
            }
            let Some(line) = self.receive(POLL.min(deadline - now))? else {
                continue;
            };
            let kind = kind(&line, id)?;
            match kind {
                "progress" => {
                    let p: Progress = parse(&line)?;
                    if p.protocol != 1
                        || p.kind != kind
                        || p.request_id != id
                        || p.track_id != track.track_id
                        || p.processed_ms > track.sample_count.div_ceil(48) + 1
                        || processed.is_some_and(|last| p.processed_ms < last)
                    {
                        return Err(Error::Protocol);
                    }
                    if !stopping && processed != Some(p.processed_ms) {
                        processed = Some(p.processed_ms);
                        deadline = Instant::now() + IDLE;
                        report(p.processed_ms);
                    }
                }
                "segments" | "result" => {
                    bytes += line.len();
                    if bytes > MAX_RESPONSE {
                        return Err(Error::Protocol);
                    }
                    let done = kind == "result";
                    replies.push(line);
                    if done {
                        if stopping || cancelled() {
                            return Err(Error::Worker(Code::Cancelled));
                        }
                        return TrackResult::read(id, &track.track_id, replies.iter().map(Vec::as_slice))
                            .map_err(|_| Error::Protocol);
                    }
                }
                _ => return Err(Error::Protocol),
            }
        }
    }
}

impl From<io::ErrorKind> for Error {
    fn from(kind: io::ErrorKind) -> Self {
        Self::Channel(kind.into())
    }
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub struct Worker {
    child: ChildGuard,
    _job: OwnedHandle,
    channel: Channel,
    hello: Hello,
    next: u64,
}

impl Worker {
    /// Запускает локальный пакет стенда и сверяет выбранную конфигурацию.
    ///
    /// # Errors
    /// Не удалось запустить, ограничить процесс, загрузить модель или согласовать протокол.
    pub fn start(exe: &Path, backend: Backend, model: Model, device: u16) -> Result<Self, Error> {
        Self::start_limited(exe, backend, model, device, None, &AtomicBool::new(false))
    }

    /// Как `start`, с дополнительным лимитом памяти процесса в байтах для стенда.
    ///
    /// # Errors
    /// Не удалось запустить процесс, задать квоту Windows или загрузить модель.
    pub fn start_limited(
        exe: &Path,
        backend: Backend,
        model: Model,
        device: u16,
        memory_limit: Option<usize>,
        cancel: &AtomicBool,
    ) -> Result<Self, Error> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Worker(Code::Cancelled));
        }
        if !exe.is_absolute() || exe.file_name().is_none_or(|n| n != "kiotalk-asr.exe") {
            return Err(Error::Protocol);
        }
        let dir = exe.parent().ok_or(Error::Protocol)?;
        let system = env::var_os("SystemRoot").ok_or(Error::Protocol)?;
        let mut command = Process::new(exe);
        command.current_dir(dir).env_clear();
        if backend == Backend::Vulkan {
            // По умолчанию ggml скрывает встроенную графику при наличии дискретной.
            command.env("GGML_VK_VISIBLE_DEVICES", device.to_string());
        }
        let mut child = ChildGuard(
            command
                .env("SystemRoot", &system)
                .env("WINDIR", &system)
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?,
        );
        let job = windows::bind(&child.0, memory_limit)?;
        let mut input = child.0.stdin.take().ok_or(Error::Protocol)?;
        let mut reader = BufReader::new(child.0.stdout.take().ok_or(Error::Protocol)?);
        let (tx, output) = mpsc::sync_channel(2);
        std::thread::Builder::new().name("asr-output".into()).spawn(move || {
            while let Ok(Some(bytes)) = read_line(&mut reader) {
                if tx.send(bytes).is_err() {
                    break;
                }
            }
        })?;
        send(
            &mut input,
            &Command::Hello {
                protocol: 1,
                request_id: "hello".into(),
                backend,
                model,
                device,
            },
        )?;
        let channel = Channel { input, output };
        let line = channel.handshake(cancel, IDLE)?;
        if kind(&line, "hello")? != "hello" {
            return Err(Error::Protocol);
        }
        let hello: Hello = parse(&line)?;
        if hello.protocol != 1
            || hello.kind != "hello"
            || hello.request_id != "hello"
            || hello.engine != "whisper.cpp"
            || hello.build != "b5907"
            || hello.model != model
            || hello.backend != backend
            || hello.device_index != device
            || hello.device.trim().is_empty()
            || !["cancel", "segments", "flac_s16_mono_16000"]
                .iter()
                .all(|c| hello.capabilities.iter().any(|v| v == c))
        {
            return Err(Error::Protocol);
        }
        Ok(Self {
            child,
            _job: job,
            channel,
            hello,
            next: 0,
        })
    }

    #[must_use]
    pub fn hello(&self) -> &Hello {
        &self.hello
    }

    #[must_use]
    pub fn pid(&self) -> u32 {
        self.child.0.id()
    }

    #[must_use]
    pub fn supports_stream(&self) -> bool {
        self.hello.capabilities.iter().any(|s| s == "flac_pipe")
    }

    /// Передаёт дорожку уже загруженной модели. При любом сбое завершает процесс.
    ///
    /// # Errors
    /// Отмена, зависание, неверный ответ или ошибка обработки дорожки.
    pub fn recognize(
        &mut self,
        track: &mut Track,
        language: Language,
        cancel: &AtomicBool,
        report: impl FnMut(u64),
    ) -> Result<TrackResult, Error> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Worker(Code::Cancelled));
        }
        track.audio.rewind()?;
        self.run(
            track,
            &track.audio,
            false,
            language,
            || cancel.load(Ordering::Acquire),
            report,
        )
    }

    /// Расшифрованная дорожка передаётся порциями без промежуточного файла.
    /// # Errors
    /// Модуль не поддерживает канал, источник недоступен или обработка прервана.
    pub fn recognize_stream(
        &mut self,
        track: &Track<()>,
        write: impl FnOnce(&mut dyn io::Write) -> io::Result<()> + Send,
        language: Language,
        cancelled: impl Fn() -> bool,
        report: impl FnMut(u64),
    ) -> Result<TrackResult, Error> {
        if cancelled() {
            return Err(Error::Worker(Code::Cancelled));
        }
        if !self.supports_stream() {
            return Err(Error::Protocol);
        }
        let (read, mut out) = windows::pipe()?;
        std::thread::scope(move |scope| {
            let writer = std::thread::Builder::new()
                .name("asr-input".into())
                .spawn_scoped(scope, move || write(&mut out))?;
            let result = self.run(track, &read, true, language, cancelled, report);
            // Закрыть оба конца чтения до join. Даже если модуль отказал
            // до первого чтения, заполненный канал разблокирует писателя.
            drop(read);
            let sent = writer.join().map_err(|_| Error::Protocol)?;
            let value = result?;
            sent?;
            Ok(value)
        })
    }

    fn run<A>(
        &mut self,
        track: &Track<A>,
        file: &std::fs::File,
        pipe: bool,
        language: Language,
        cancelled: impl Fn() -> bool,
        report: impl FnMut(u64),
    ) -> Result<TrackResult, Error> {
        let remote = Remote::new(&self.child.0, file)?;
        self.next += 1;
        let id = format!("asr-{}-{}", self.pid(), self.next);
        send(
            &mut self.channel.input,
            &Command::Recognize {
                protocol: 1,
                request_id: id.clone(),
                track_id: track.track_id.clone(),
                input: remote.input(pipe),
                language,
                model: self.hello.model,
                backend: self.hello.backend,
            },
        )?;
        let result = self.channel.result(&id, track, cancelled, report);
        drop(remote);
        if result.is_err() {
            let _ = self.child.0.kill();
            let _ = self.child.0.wait();
        }
        result
    }
}
