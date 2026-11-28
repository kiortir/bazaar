//! Стек приёмки: контейнер livekit + сервис ссылок + посев сервера. Один сценарий —
//! один стек; уборка — в `Drop` частей.

use std::time::Duration;

use kiotalk_client::api::{self, Created};
use kiotalk_client::session::Target;
use kiotalk_core::link::Link;
use kiotalk_link_service::serve::Running;

use crate::{docker::Container, service};

/// Столько ждём ответа посева: сервис может ещё поднимать axum после возврата
/// `serve::start`.
const SEED_TIMEOUT: Duration = Duration::from_secs(10);

/// Поднятый стек: ссылка на засеянный сервер готова к входу участников.
pub struct Stack {
    /// Порядок полей = порядок уборки (снизу вверх): сначала контейнер, потом сервис.
    #[expect(
        dead_code,
        reason = "поле держит контейнер живым: остановка — в `Drop` при разборке стека"
    )]
    container: Container,
    _service: Running,
    /// Ссылка на засеянный сервер: вход через настоящий `fetch_token`.
    pub link: Link,
    /// Имя сервера: им называется папка записи.
    pub server_name: String,
    /// Единственная комната нового сервера: идентификатор и имя.
    pub room_id: String,
    pub room_name: String,
}

impl Stack {
    /// Поднимает стек целиком: контейнер (движок Docker должен быть поднят), сервис
    /// на случайном порту, посев сервера запросом организатора.
    ///
    /// # Errors
    ///
    /// Возвращает текст первой несостоявшейся части: Docker, слушатель, посев.
    pub async fn start() -> Result<Self, String> {
        let container = tokio::task::spawn_blocking(Container::start)
            .await
            .map_err(|error| format!("задача Docker: {error}"))??;
        let livekit_port = container
            .signaling_port()
            .map_err(|error| format!("контейнер без сигналинга: {error}"))?;
        let listen_port = free_port().await?;
        let service = service::start(service::Parts {
            listen_port,
            livekit_port,
        })
        .await?;
        let base = format!("http://127.0.0.1:{}", service.addr.port());
        let created = seed(&base).await?;
        let link = Link::parse(&created.url).map_err(|error| format!("сервис прислал нечитаемую ссылку: {error}"))?;
        let Some(room) = created.rooms.first() else {
            return Err("новый сервер без комнаты: посев неполный".to_string());
        };
        Ok(Self {
            container,
            _service: service,
            link,
            server_name: created.server.name,
            room_id: room.id.clone(),
            room_name: room.name.clone(),
        })
    }

    /// Цель входа для [`crate::room::Member::join`].
    #[must_use]
    pub fn target(&self) -> Target {
        Target {
            link: self.link.clone(),
            server_name: self.server_name.clone(),
            room_id: self.room_id.clone(),
            room_name: self.room_name.clone(),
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

/// Сеет сервер настоящим запросом организатора; первые ответы могут прийти раньше,
/// чем axum начал принимать — повторяем до тайм-аута.
async fn seed(base: &str) -> Result<Created, String> {
    let base = base.to_string();
    let deadline = tokio::time::Instant::now() + SEED_TIMEOUT;
    loop {
        let request_base = base.clone();
        let attempt = tokio::task::spawn_blocking(move || {
            api::create_server(&request_base, service::ORGANIZER_SECRET, "Приёмка")
        })
        .await
        .map_err(|error| format!("задача посева: {error}"))?;
        match attempt {
            Ok(created) => return Ok(created),
            Err(error) if tokio::time::Instant::now() >= deadline => {
                return Err(format!("посев не удался: {}", error.text()));
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(300)).await,
        }
    }
}
