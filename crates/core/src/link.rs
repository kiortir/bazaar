//! Ссылка на сервер: `https://<адрес сервиса>/j#s=<секрет>`.

/// Длина секрета ссылки в символах: 16 байтов в base64url без заполнения.
pub const SECRET_LEN: usize = 22;

/// Ссылка на сервер. Вечная: срока и отзыва у неё нет, сервис признаёт только секрет из своей базы.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// Адрес сервиса ссылок — схема и authority: `https://<service-domain>`.
    pub base: String,
    /// Секрет ссылки: `SECRET_LEN` символов base64url без заполнения.
    pub secret: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkError {
    NotServerLink,
    MissingSecret,
    InvalidSecret,
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotServerLink => f.write_str("это не ссылка на сервер"),
            Self::MissingSecret => f.write_str("в ссылке нет секрета"),
            Self::InvalidSecret => f.write_str("секрет испорчен"),
        }
    }
}

impl Link {
    /// Разбирает ссылку, полученную от участника: путь кончается на `/j`, после `#` есть
    /// `s=<секрет>` ровно из `SECRET_LEN` символов base64url. Пробелы по краям отбрасываются,
    /// остальные параметры не читаются.
    ///
    /// # Errors
    ///
    /// Нет схемы `http`/`https` или путь не кончается на `/j` — `LinkError::NotServerLink`;
    /// после `#` нет параметра `s=` — `LinkError::MissingSecret`; секрет не `SECRET_LEN`
    /// символов base64url — `LinkError::InvalidSecret`.
    pub fn parse(url: &str) -> Result<Self, LinkError> {
        let url = url.trim();
        let base = service_base(url).ok_or(LinkError::NotServerLink)?;
        // `base` собран из начала той же строки: за ним идут путь, запрос и фрагмент,
        // поэтому префикс всегда совпадает — отказ здесь переживается как «не ссылка».
        let rest = url.strip_prefix(base.as_str()).ok_or(LinkError::NotServerLink)?;
        let (before_fragment, fragment) = rest.split_once('#').unwrap_or((rest, ""));
        let path = before_fragment.split('?').next().unwrap_or_default();
        if !path.ends_with("/j") {
            return Err(LinkError::NotServerLink);
        }
        let secret = fragment
            .split('&')
            .find_map(|pair| pair.strip_prefix("s="))
            .ok_or(LinkError::MissingSecret)?;
        if secret.len() != SECRET_LEN
            || !secret
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err(LinkError::InvalidSecret);
        }
        Ok(Self {
            base,
            secret: secret.to_string(),
        })
    }

    /// Собирает ссылку: её сервис показывает один раз — в ответе на создание сервера.
    #[must_use]
    pub fn url(&self) -> String {
        format!("{}/j#s={}", self.base.trim_end_matches('/'), self.secret)
    }
}

/// Адрес сервиса ссылок: схема `http` или `https` и хвост до первого `/`, `#` или `?`.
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

    const SECRET: &str = "Ab3xYzQwEr12Cd5LmNo9Pq";
    const URL: &str = "https://<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq";

    #[test]
    fn full_link_is_split_into_address_and_secret() {
        assert_eq!(
            Link::parse(URL).unwrap(),
            Link {
                base: "https://<service-domain>".to_string(),
                secret: SECRET.to_string()
            }
        );
        // Схема и порт остаются в адресе сервиса: так выглядит разработка.
        let dev = Link::parse("http://127.0.0.1:8080/j#s=Ab3xYzQwEr12Cd5LmNo9Pq").unwrap();
        assert_eq!(dev.base, "http://127.0.0.1:8080");
        assert_eq!(dev.secret, SECRET);
    }

    #[test]
    fn link_without_fragment_has_no_secret() {
        assert_eq!(Link::parse("https://<service-domain>/j"), Err(LinkError::MissingSecret));
        assert_eq!(Link::parse("https://<service-domain>/j#"), Err(LinkError::MissingSecret));
        assert_eq!(
            Link::parse("https://<service-domain>/j#r=1&e=2"),
            Err(LinkError::MissingSecret)
        );
    }

    #[test]
    fn foreign_path_is_not_a_server_link() {
        for url in [
            "https://<service-domain>/other#s=Ab3xYzQwEr12Cd5LmNo9Pq",
            "https://<service-domain>/#s=Ab3xYzQwEr12Cd5LmNo9Pq",
            "https://<service-domain>/j/#s=Ab3xYzQwEr12Cd5LmNo9Pq",
            "https://<service-domain>/jj#s=Ab3xYzQwEr12Cd5LmNo9Pq",
            "https:///j#s=Ab3xYzQwEr12Cd5LmNo9Pq",
            "<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq",
            "ftp://<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq",
            "не ссылка",
            "",
        ] {
            assert_eq!(Link::parse(url), Err(LinkError::NotServerLink), "{url}");
        }
    }

    #[test]
    fn secret_must_be_22_base64url_characters() {
        // Короче 22, длиннее 22, знак равенства и восклицательный вне алфавита base64url, пустой.
        for secret in [
            "short",
            "Ab3xYzQwEr12Cd5LmNo9PqX",
            "Ab3xYzQwEr12Cd5LmNo9P!",
            "Ab3xYzQwEr12Cd5LmNo9Pq=",
            "",
        ] {
            assert_eq!(
                Link::parse(&format!("https://<service-domain>/j#s={secret}")),
                Err(LinkError::InvalidSecret),
                "секрет {secret:?}"
            );
        }
        // `_` и `-` — тоже символы base64url.
        let dashed = format!("_-{}", &SECRET[2..]);
        assert_eq!(
            Link::parse(&format!("https://<service-domain>/j#s={dashed}"))
                .unwrap()
                .secret,
            dashed
        );
    }

    #[test]
    fn spaces_around_link_are_dropped() {
        assert_eq!(Link::parse(&format!("  {URL}\r\n")).unwrap(), Link::parse(URL).unwrap());
    }

    #[test]
    fn other_parameters_are_ignored() {
        let after = Link::parse(&format!("https://<service-domain>/j#s={SECRET}&foo=bar")).unwrap();
        assert_eq!(after.secret, SECRET);
        let before = Link::parse(&format!("https://<service-domain>/j#foo=bar&s={SECRET}")).unwrap();
        assert_eq!(before.secret, SECRET);
        let query = Link::parse(&format!("https://<service-domain>/j?x=1#s={SECRET}")).unwrap();
        assert_eq!(query.secret, SECRET);
    }

    #[test]
    fn url_is_built_from_address_and_secret() {
        let link = Link {
            base: "https://<service-domain>".to_string(),
            secret: SECRET.to_string(),
        };
        assert_eq!(link.url(), URL);
        // Завершающий слэш в адресе сервиса не даёт двойного слэша в пути.
        let slashed = Link {
            base: "https://<service-domain>/".to_string(),
            secret: SECRET.to_string(),
        };
        assert_eq!(slashed.url(), URL);
    }

    #[test]
    fn parse_and_build_round_trip() {
        assert_eq!(Link::parse(URL).unwrap().url(), URL);
    }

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

    #[test]
    fn errors_name_their_cause() {
        assert_eq!(LinkError::NotServerLink.to_string(), "это не ссылка на сервер");
        assert_eq!(LinkError::MissingSecret.to_string(), "в ссылке нет секрета");
        assert_eq!(LinkError::InvalidSecret.to_string(), "секрет испорчен");
    }
}
