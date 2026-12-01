//! Ошибки `kiotalk-admin`: готовые русские сообщения для человека в терминале
//! (conventions.md, раздел 11; спека У3, раздел 5).

#[derive(Debug, thiserror::Error)]
pub enum AdminError {
    #[error("Неверный логин или пароль")]
    BadCredentials,
    #[error("Сессия недействительна")]
    SessionInvalid,
    #[error("Доступно только администратору")]
    Forbidden,
    #[error("Учётка не найдена")]
    UnknownAccount,
    #[error("Сервер не найден")]
    UnknownServer,
    #[error("Участия в составе нет")]
    UnknownMembership,
    #[error("Сервис отклонил операцию")]
    Rejected,
    #[error("Сервис недоступен: {0}")]
    ServiceUnreachable(String),
    /// Локальная валидация и состояния самого инструмента: текст — сообщение.
    #[error("{0}")]
    Invalid(String),
}
