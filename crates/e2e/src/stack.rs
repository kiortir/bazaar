//! Стек приёмки: контейнер livekit + сервис на временной базе + заводка состояния
//! настоящими командами CLI (спека У7, Р6 — «та же цепочка, что у человека»).
//! Один сценарий — один стек; уборка — в `Drop` частей и файла базы.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use clap::Parser as _;
use kiotalk_admin::api::AdminApi;
use kiotalk_admin::cli::{Cli, dispatch};
use kiotalk_admin::error::AdminError;
use kiotalk_admin::transport::{Transport, UreqTransport};
use kiotalk_client::session::Target;
use kiotalk_link_service::serve::Running;
use serde_json::Value;

use crate::{docker::Container, service};

/// Логин первого администратора заводки (заводится `create-admin` у базы).
pub const ADMIN_LOGIN: &str = "root";
/// Один фиксированный тестовый пароль всем учёткам заводки (зонтик §14.3).
pub const TEST_PASSWORD: &str = "parol-12345";
/// Имя сервера заводки: им называется папка записи в сценариях.
const SERVER_NAME: &str = "Приёмка";

/// Столько ждём всю заводку по API: первые вызовы могут прийти раньше, чем axum
/// начал принимать после возврата `serve::start`, — повторяем до дедлайна.
const SEED_TIMEOUT: Duration = Duration::from_secs(10);

/// Итог заводки: адресуемые части сервера для сборки `Target` участникам.
pub struct Seeded {
    pub server_id: String,
    pub room_id: String,
    pub room_name: String,
    pub server_name: String,
}

/// Поднятый стек: сервис и заводка готовы, участники входят через [`Stack::login`].
pub struct Stack {
    /// Порядок разбора задаёт [`Drop`] для `Stack`: сервис и контейнер останавливаются
    /// до удаления файла базы (`Option` — поля вынимаются внутри `drop`).
    container: Option<Container>,
    service: Option<Running>,
    /// Временная база стека: путь — для уборки в `Drop` и проверок сценариев.
    db: PathBuf,
    /// Адрес сервиса: база для логина участников.
    pub base: String,
    /// Сервер и его единственная комната: идентификаторы и имена из заводки.
    pub server_id: String,
    pub room_id: String,
    pub room_name: String,
    pub server_name: String,
}

/// Столько ждём, пока остановленные сервис и контейнер отпустят файл базы.
const DB_REMOVE_TIMEOUT: Duration = Duration::from_secs(2);

impl Drop for Stack {
    fn drop(&mut self) {
        drop(self.service.take());
        drop(self.container.take());
        let deadline = Instant::now() + DB_REMOVE_TIMEOUT;
        loop {
            match std::fs::remove_file(&self.db) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                // Успех, нет файла или время вышло: уборка — гигиена, не условие сценария.
                _ => break,
            }
        }
    }
}

impl Stack {
    /// Поднимает стек целиком: контейнер (движок Docker должен быть поднят),
    /// администратор у временной базы до старта сервиса (зонтик §13.2, п. 1),
    /// сервис на случайном порту, заводка учёток, сервера и состава через CLI.
    ///
    /// # Errors
    ///
    /// Возвращает текст первой несостоявшейся части: Docker, база, слушатель, заводка.
    pub async fn start() -> Result<Self, String> {
        Self::configured(false).await
    }

    /// Стенд с доставкой событий из контейнера в локальный сервис Docker Desktop.
    /// # Errors
    /// Не удалось запустить или подготовить сервис либо контейнер.
    pub async fn with_events() -> Result<Self, String> {
        Self::configured(true).await
    }

    async fn configured(events: bool) -> Result<Self, String> {
        let listen_port = free_port().await?;
        let container = tokio::task::spawn_blocking(move || Container::configured(events.then_some(listen_port)))
            .await
            .map_err(|error| format!("задача Docker: {error}"))??;
        let livekit_port = container
            .signaling_port()
            .map_err(|error| format!("контейнер без сигналинга: {error}"))?;
        let db = temp_db();
        create_admin(&db)?;
        let service = service::start(service::Parts {
            listen_port,
            livekit_port,
            db: db.clone(),
        })
        .await?;
        let base = format!("http://127.0.0.1:{}", service.addr.port());
        let seed_base = base.clone();
        let seeded = tokio::task::spawn_blocking(move || seed(&seed_base))
            .await
            .map_err(|error| format!("задача заводки: {error}"))??;
        Ok(Self {
            container: Some(container),
            service: Some(service),
            db,
            base,
            server_id: seeded.server_id,
            room_id: seeded.room_id,
            room_name: seeded.room_name,
            server_name: seeded.server_name,
        })
    }

    /// Путь временной базы стека: сценарии проверяют по нему уборку в `Drop`.
    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.db
    }

    /// Перезапуск на том же адресе с выбранной копией базы и режимом выдачи.
    /// Без переезда адреса клиент повторно использует ключи устройства.
    ///
    /// # Errors
    /// Не удалось получить порт контейнера или поднять службу на выбранной базе.
    pub async fn restart(
        &mut self,
        db: &Path,
        mode: Option<kiotalk_link_service::config::Rollout>,
    ) -> Result<(), String> {
        let current = self.service.as_mut().ok_or("служба не запущена")?;
        let mut cfg = service::config(&service::Parts {
            db: db.to_owned(),
            listen_port: current.addr.port(),
            livekit_port: self
                .container
                .as_ref()
                .ok_or("контейнер не запущен")?
                .signaling_port()?,
        })?;
        // Подписанные команды привязаны к адресу клиента. При измерении
        // трафика это локальный адрес счётчика перед службой.
        cfg.public_url = Some(self.base.clone());
        if let Some(mode) = mode {
            cfg.rollout = mode;
        }
        current.stop();
        current.stopped().await;
        self.service = Some(kiotalk_link_service::serve::start(cfg).await?);
        Ok(())
    }

    /// Цель входа для [`crate::room::Member::join`]: настоящий логин учётки заводки,
    /// токен — сессия этой учётки (личность и имя ставит сервис, не приёмка).
    ///
    /// # Panics
    ///
    /// Паникует, если вход учётки заводки не удался: без участника сценарий не имеет смысла.
    #[must_use]
    pub fn login(&self, username: &str) -> Target {
        let seeded = Seeded {
            server_id: self.server_id.clone(),
            room_id: self.room_id.clone(),
            room_name: self.room_name.clone(),
            server_name: self.server_name.clone(),
        };
        login_target(&self.base, username, &seeded).expect("вход учётки заводки")
    }
}

/// Заводит первого администратора настоящей командой CLI у базы **до** старта
/// сервиса: как человек при переходе (зонтик §13.2, п. 1).
///
/// # Errors
///
/// Возвращает текст отказа CLI (разбор аргументов, база, заводка).
pub fn create_admin(db: &Path) -> Result<(), String> {
    let db = db.display().to_string();
    command(&[
        "create-admin",
        "--db",
        &db,
        "--login",
        ADMIN_LOGIN,
        "--admin-password",
        TEST_PASSWORD,
        "--json",
    ])
    .map(|_| ())
}

/// Заводит состояние по API настоящими командами CLI: учётки `anna`/`boris`,
/// сервер «Приёмка», состав. Повторяет неудачу каждой команды до дедлайна —
/// первые могут прийти раньше, чем axum начал принимать (приём старого посева).
///
/// # Errors
///
/// Возвращает текст последней неудачи заводки после дедлайна.
///
/// # Panics
///
/// Паникует при нечитаемом `--json`-ответе `create-server`: сервис сломан,
/// продолжать заводку бессмысленно.
pub fn seed(base: &str) -> Result<Seeded, String> {
    let deadline = Instant::now() + SEED_TIMEOUT;
    let api = [
        "--url",
        base,
        "--login",
        ADMIN_LOGIN,
        "--admin-password",
        TEST_PASSWORD,
        "--json",
    ];

    let create_account = |username: &str, name: &str| -> Result<String, String> {
        let mut args = vec![
            "create-account",
            "--username",
            username,
            "--name",
            name,
            "--password",
            TEST_PASSWORD,
        ];
        args.extend_from_slice(&api);
        with_retries(&format!("create-account {username}"), deadline, || command(&args))
    };
    create_account("anna", "Анна")?;
    create_account("boris", "Борис")?;

    let mut create_server = vec!["create-server", "--name", SERVER_NAME];
    create_server.extend_from_slice(&api);
    let created = with_retries("create-server", deadline, || command(&create_server))?;
    let value: Value = serde_json::from_str(&created)
        .unwrap_or_else(|error| panic!("create-server прислал нечитаемый JSON: {error}: {created}"));
    let server_id = value["id"]
        .as_str()
        .ok_or_else(|| format!("в ответе create-server нет идентификатора сервера: {created}"))?;
    let room = &value["rooms"][0];
    let room_id = room["id"]
        .as_str()
        .ok_or_else(|| format!("в ответе create-server нет комнаты: {created}"))?;
    let room_name = room["name"]
        .as_str()
        .ok_or_else(|| format!("в ответе create-server у комнаты нет имени: {created}"))?;

    let add_member = |username: &str| -> Result<String, String> {
        let mut args = vec!["add-member", "--server", server_id, "--username", username];
        args.extend_from_slice(&api);
        with_retries(&format!("add-member {username}"), deadline, || command(&args))
    };
    add_member("anna")?;
    add_member("boris")?;

    Ok(Seeded {
        server_id: server_id.to_string(),
        room_id: room_id.to_string(),
        room_name: room_name.to_string(),
        server_name: SERVER_NAME.to_string(),
    })
}

/// Входит под учёткой настоящим логином (`POST /api/login` через боевой
/// `UreqTransport`) и собирает `Target`: токен — сессия этой учётки.
///
/// # Errors
///
/// Возвращает ошибку входа (`AdminError`) — отказ сервиса или транспорт.
///
/// # Panics
///
/// Паникует, если сервис после удачного входа не отдал токен — для
/// фикстуры приёмки это неисправимый ход стека.
pub fn login_target(base: &str, username: &str, seeded: &Seeded) -> Result<Target, AdminError> {
    let mut api = AdminApi::new(UreqTransport::new(base));
    api.login(username, TEST_PASSWORD)?;
    let token = api.session_token().expect("токен сессии после удачного входа");
    Ok(Target {
        service_url: base.to_string(),
        session_token: token.to_string(),
        server_id: seeded.server_id.clone(),
        room_id: seeded.room_id.clone(),
        room_name: seeded.room_name.clone(),
        server_name: seeded.server_name.clone(),
        journal: None,
    })
}

/// Один настоящий вызов CLI: полный путь разбора аргументов и транспорта, как
/// у человека в терминале. Текст ответа — `--json`-тело (`None` — команда без
/// тела ответа).
fn command(arguments: &[&str]) -> Result<Option<String>, String> {
    let mut argv = vec!["kiotalk-admin".to_string()];
    argv.extend(arguments.iter().map(ToString::to_string));
    let cli = Cli::try_parse_from(argv).map_err(|error| format!("аргументы CLI: {error}"))?;
    dispatch(&cli, &|url| Box::new(UreqTransport::new(url)) as Box<dyn Transport>).map_err(|error| error.to_string())
}

/// Повторяет команду до дедлайна; между попытками пауза. Первые попытки могут
/// прийти раньше, чем сервис начал принимать (приём старого посева).
fn with_retries(
    what: &str,
    deadline: Instant,
    mut run: impl FnMut() -> Result<Option<String>, String>,
) -> Result<String, String> {
    loop {
        match run() {
            Ok(text) => return Ok(text.unwrap_or_default()),
            Err(error) if Instant::now() >= deadline => {
                return Err(format!("{what} не удался: {error}"));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(300)),
        }
    }
}

/// Свободный TCP-порт: слушаем порт `0` и читаем назначение. Классическая гонка
/// «отпустили — заняли»: между `Drop` и запуском сервиса порт может отнять, но
/// `serve::start` честно откажет, и сценарий упадёт с внятной ошибкой.
async fn free_port() -> Result<u16, String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|error| format!("свободный порт: {error}"))?;
    listener
        .local_addr()
        .map(|addr| addr.port())
        .map_err(|error| format!("адрес свободного порта: {error}"))
}

/// Имя временной базы стека и теста фикстуры: наносекунды в имени — переиспользованный
/// pid чужого остатка не должен совпасть с живым путём (класс гонки, починенный в admin).
#[must_use]
pub fn temp_db() -> PathBuf {
    std::env::temp_dir().join(format!(
        "kiotalk-e2e-{}.db",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |passed| passed.as_nanos())
    ))
}
