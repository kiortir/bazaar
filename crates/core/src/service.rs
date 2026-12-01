/// Адрес сервиса: схема и хост из адреса. Ссылкой не является — переживёт удаление ссылок (спека У2, раздел 7)
#[must_use]
pub fn service_base(url: &str) -> Option<String> {
    let (scheme, rest) = url.trim().split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.split(['/', '#', '?']).next().filter(|value| !value.is_empty())?;
    Some(format!("{scheme}://{authority}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq";

    #[test]
    fn service_base_is_scheme_and_authority() {
        assert_eq!(service_base(URL).as_deref(), Some("https://<service-domain>"));
        assert_eq!(
            service_base(" http://127.0.0.1:8080 ").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            service_base("http://127.0.0.1:8080/j#s=x").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(service_base("ftp://<service-domain>"), None);
        assert_eq!(service_base("<service-domain>"), None);
        assert_eq!(service_base("http://"), None);
    }
}
