//! Контейнер `livekit-server` приёмки: подъём и уборка через `docker` CLI.
//!
//! CLI вместо testcontainers — ноль новых зависимостей (§16). Движок должен быть
//! поднят (Docker Desktop); недоступен — внятная ошибка, а не тайм-аут. Уборка —
//! `docker rm -f` в `Drop`: срабатывает и при панике теста.

use std::{
    net::TcpStream,
    process::Command,
    time::{Duration, Instant},
};

/// Образ и тег: приёмка на воспроизводимом сервере, тег меняется осознанно.
const IMAGE: &str = "livekit/livekit-server:v1.13.11";
/// Сигналинг в контейнере; порт на хосте — случайный, ищется после запуска: URL
/// сигналинга раздаёт сам тест, серверу его анонсировать не нужно.
const SIGNALING: u16 = 7880;
/// TCP-фолбэк ICE в контейнере и на хосте. Сервер в `--dev --node-ip=127.0.0.1`
/// анонсирует кандидатов со СВОИМИ портами, поэтому отображение 1:1.
const ICE_TCP: u16 = 7881;
/// Диапазон UDP-медиы `LiveKit` по умолчанию, отображение 1:1 — причина та же.
const UDP_FIRST: u16 = 7882;
const UDP_LAST: u16 = 7890;
/// Столько ждём готовности сигналинга после старта контейнера (образ уже вытянут).
const READY_TIMEOUT: Duration = Duration::from_secs(30);

/// Идущий контейнер. Остановка — при `Drop`.
pub struct Container {
    id: String,
}

impl Container {
    /// Запускает контейнер в режиме `--dev` с закреплённым `--node-ip` и ждёт
    /// готовности сигналинга. Порт сигналинга на хосте — в `signaling_port`.
    ///
    /// # Errors
    ///
    /// Возвращает текст: Docker не отвечает, образ не вытянулся, контейнер не
    /// запустился или сигналинг не открылся.
    pub fn start() -> Result<Self, String> {
        Self::configured(None)
    }

    pub(crate) fn configured(events: Option<u16>) -> Result<Self, String> {
        docker(&["info"]).map_err(|error| {
            format!("Docker не отвечает: поднимите Docker Desktop и дождитесь зелёного статуса ({error})")
        })?;
        // Первый запуск образа может качать сотни мегабайт: отдельно, чтобы тайм-ауты
        // готовности не зависели от сети.
        docker(&["pull", "--quiet", IMAGE]).map_err(|error| format!("не удалось вытянуть {IMAGE}: {error}"))?;
        let config = events.map_or_else(|| "{}".to_owned(),|port|format!(
            "keys: {{devkey: secret}}\nwebhook:\n  api_key: devkey\n  urls: [http://host.docker.internal:{port}/api/v1/events/livekit]"
        ));
        let id = docker(&[
            "run",
            "--rm",
            "-d",
            "-p",
            "127.0.0.1::7880",
            "-p",
            &format!("127.0.0.1:{ICE_TCP}:{ICE_TCP}"),
            "-p",
            &format!("{UDP_FIRST}-{UDP_LAST}:{UDP_FIRST}-{UDP_LAST}/udp"),
            IMAGE,
            "--dev",
            "--config-body",
            &config,
            "--node-ip=127.0.0.1",
            // `--node-ip` в v1.13 задаёт и адрес слушателя: без `--bind` сервер слушает
            // контейнерный loopback, до которого проброс портов не достаёт (первый живой
            // прогон 2026-11-27).
            "--bind=0.0.0.0",
        ])
        .map_err(|error| format!("не удалось запустить {IMAGE}: {error}"))?;
        let container = Self {
            id: id.trim().to_string(),
        };
        container.wait_signaling()?;
        Ok(container)
    }

    /// Порт сигналинга на хосте.
    ///
    /// # Errors
    ///
    /// Возвращает текст: `docker port` отказал или ответ не разобрался.
    pub fn signaling_port(&self) -> Result<u16, String> {
        let mapping = docker(&["port", &self.id, &format!("{SIGNALING}/tcp")])?;
        mapping
            .lines()
            .next()
            .and_then(|line| line.rsplit(':').next())
            .and_then(|port| port.trim().parse().ok())
            .ok_or_else(|| format!("не удалось разобрать отображение порта: {mapping:?}"))
    }

    /// Готовность: TCP-соединение к сигналингу принимается. Слушатель занят сервером
    /// до его полной готовности принимать запросы — этого достаточно.
    fn wait_signaling(&self) -> Result<(), String> {
        let port = self.signaling_port()?;
        let deadline = Instant::now() + READY_TIMEOUT;
        while Instant::now() < deadline {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        Err(format!(
            "сигналинг контейнера не открылся за {READY_TIMEOUT:?} (порт {port})"
        ))
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        // Контейнер запущен с --rm: remove останавливает и убирает его целиком.
        let _ = docker(&["rm", "-f", &self.id]);
    }
}

/// Один вызов `docker`; stdout при успехе, текст ошибки — при отказе.
fn docker(args: &[&str]) -> Result<String, String> {
    let mut command = Command::new(docker_cli());
    // Credential-helper'ы CLI живут рядом с ним; PATH процесса может быть старее
    // установки Docker — дочернему процессу путь CLI добавляется к наследуемому.
    if let Some(bin_dir) = std::path::Path::new(&docker_cli()).parent()
        && let Ok(inherited) = std::env::var("PATH")
    {
        let augmented =
            std::env::join_paths(std::iter::once(bin_dir.to_path_buf()).chain(std::env::split_paths(&inherited)));
        if let Ok(augmented) = augmented {
            command.env("PATH", augmented);
        }
    }
    let output = command
        .args(args)
        .output()
        .map_err(|error| format!("запуск docker: {error}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

/// Путь к CLI `docker`. Окружение `KIOTALK_DOCKER` перекрывает всё; дальше — PATH;
/// известные пути установки на случай, когда PATH процесса старее установки
/// (Docker Desktop кладёт CLI туда, где его видят только свежие оболочки).
const KNOWN_DOCKER_LOCATIONS: [(&str, &str); 2] = [
    // Per-user установка Docker Desktop 4.35+.
    ("LOCALAPPDATA", r"Programs\DockerDesktop\resources\bin\docker.exe"),
    // Классическая установка «для всех».
    ("ProgramFiles", r"Docker\Docker\resources\bin\docker.exe"),
];

fn docker_cli() -> String {
    if let Ok(overridden) = std::env::var("KIOTALK_DOCKER") {
        return overridden;
    }
    if let Ok(path) = std::env::var("PATH")
        && std::env::split_paths(&path).any(|dir| dir.join("docker.exe").is_file())
    {
        return "docker".to_string();
    }
    for (variable, relative) in KNOWN_DOCKER_LOCATIONS {
        if let Ok(base) = std::env::var(variable) {
            let candidate = std::path::Path::new(&base).join(relative);
            if candidate.is_file() {
                return candidate.display().to_string();
            }
        }
    }
    "docker".to_string()
}
