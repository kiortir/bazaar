//! Комнаты на сервере `LiveKit` за интерфейсом `RoomGate`: рабочая `LiveKitGate`
//! через Room API и ошибка комнаты `RoomError`.

use std::{future::Future, pin::Pin, sync::Arc};

use livekit_api::services::room::CreateRoomOptions;
use livekit_api::services::{LiveKitApi, ServerError, ServerErrorCode, ServiceError};
use livekit_protocol as proto;

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug)]
pub struct RoomError(pub String);

/// Комнаты на сервере `LiveKit`: создание и участники. В тестах подменяется.
pub trait RoomGate: Send + Sync {
    /// Создаёт комнату или убеждается, что она уже есть.
    fn ensure(&self, room: String) -> BoxFut<'static, Result<(), RoomError>>;
    /// Участники комнаты по Room API. Комнаты `LiveKit` ещё нет — пустой список.
    fn participants(&self, room: String) -> BoxFut<'static, Result<Vec<proto::ParticipantInfo>, RoomError>>;
}

#[derive(Clone)]

/// Создаёт комнаты и читает участников через Server API `LiveKit`.
pub struct LiveKitGate {
    pub api: Arc<LiveKitApi>,
}

/// Настройки комнаты `LiveKit`: закрывается через 5 минут пустой, предела участников нет.
/// Следующая выдача токена создаёт закрывшуюся комнату заново.
pub(crate) fn room_options() -> CreateRoomOptions {
    CreateRoomOptions {
        empty_timeout: 300,
        ..Default::default()
    }
}

/// Комнаты `LiveKit` ещё нет — пустой список, а не ошибка: первое подключение создаст её.
pub(crate) fn listed(
    result: Result<Vec<proto::ParticipantInfo>, ServiceError>,
) -> Result<Vec<proto::ParticipantInfo>, RoomError> {
    match result {
        Ok(participants) => Ok(participants),
        Err(ServiceError::Twirp(ServerError::Twirp(code))) if code.code == ServerErrorCode::NOT_FOUND => Ok(Vec::new()),
        Err(error) => Err(RoomError(error.to_string())),
    }
}

impl RoomGate for LiveKitGate {
    fn ensure(&self, room: String) -> BoxFut<'static, Result<(), RoomError>> {
        let api = Arc::clone(&self.api);
        Box::pin(async move {
            match api.room().create_room(&room, room_options()).await {
                Ok(_) => Ok(()),
                // Комната уже создана: так бывает при каждой выдаче токена после первой.
                Err(ServiceError::Twirp(ServerError::Twirp(code))) if code.code == ServerErrorCode::ALREADY_EXISTS => {
                    Ok(())
                }
                Err(error) => Err(RoomError(error.to_string())),
            }
        })
    }

    fn participants(&self, room: String) -> BoxFut<'static, Result<Vec<proto::ParticipantInfo>, RoomError>> {
        let api = Arc::clone(&self.api);
        Box::pin(async move { listed(api.room().list_participants(&room).await) })
    }
}
