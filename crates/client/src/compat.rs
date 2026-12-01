//! Временная совместимость клиента со ссылками на время У2–У5 (спека У2, раздел 7):
//! тип переехал из удалённого `kiotalk_core::link`, разбор выключен честной заглушкой.
//! Снято в У6 — клиент перейдёт на учётные записи.

/// Адрес сервиса и секрет: клиентские структуры держат его до перехода (У6).
///
/// `Clone` — открытый сервер и лобби клонируют ссылку для запросов токена и опроса;
/// `Debug` — тест заглушки разворачивает `Result` через `expect_err`.
#[derive(Clone, Debug)]
pub struct Link {
    pub base: String,
    pub secret: String,
}

/// Разбор ссылок выключен; текст — то, что видит человек.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkError;

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Вход по ссылке выключен: серверы теперь выдаёт администратор")
    }
}

impl Link {
    /// Любая строка — отказ: вход по ссылке мёртв (спека У2, раздел 7).
    ///
    /// # Errors
    ///
    /// Всегда: возвращает `LinkError` с честным сообщением для человека.
    pub fn parse(_url: &str) -> Result<Link, LinkError> {
        Err(LinkError)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing_is_disabled_and_names_the_reason() {
        let error =
            Link::parse("https://<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq").expect_err("разбор ссылок выключен");
        assert_eq!(
            error.to_string(),
            "Вход по ссылке выключен: серверы теперь выдаёт администратор"
        );
    }
}
