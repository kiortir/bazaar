use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::files;

/// Запомненный сервер: на него уже входили по этой ссылке.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RememberedServer {
    pub id: String,
    pub name: String,
    /// Ссылка на сервер целиком: `https://<адрес сервиса>/j#s=<секрет>`.
    pub url: String,
}

/// Настройки приложения. Хранятся в `%APPDATA%\kiotalk\config.toml`.
/// Отсутствующие ключи читаются как пустые строки, поэтому файл можно дописывать руками.
///
/// Файл получает ту же чувствительность, что и сама ссылка: в нём лежат ссылки на серверы,
/// а ссылка открывает доступ к разговорам.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Имя участника.
    pub name: String,
    /// Адрес сервиса ссылок, например `http://127.0.0.1:8080`. Заполняется из первой ссылки,
    /// по которой вошли, или из первого созданного сервера.
    pub server_url: String,
    /// Секрет организатора. Лежит открытым текстом: он только разрешает создавать серверы.
    pub organizer_secret: String,
    /// Включён ли микрофон при входе. Запоминается при переключении во время встречи:
    /// вход сразу публикует или не публикует трек, без публикации с немедленным снятием.
    pub microphone_on: bool,
    /// Запомненные серверы. Первый — последний открытый; уникальны по `id`.
    pub servers: Vec<RememberedServer>,
    /// Улучшенное шумоподавление микрофона (`DeepFilterNet` 3, шаг 12). Запоминается при
    /// переключении во время встречи.
    pub enhanced_noise_suppression_on: bool,
}

impl Default for Settings {
    /// Микрофон при входе включён: так ведёт себя и первая встреча без файла настроек,
    /// и старый файл без этого ключа.
    fn default() -> Self {
        Self {
            name: String::new(),
            server_url: String::new(),
            organizer_secret: String::new(),
            microphone_on: true,
            servers: Vec::new(),
            // Улучшенное шумоподавление выключено: стоит 4,5 % ядра и 30 мс задержки
            // (спека A9); старый файл без ключа тоже читается как выключенное.
            enhanced_noise_suppression_on: false,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("не удалось прочитать {0}: {1}")]
    Read(PathBuf, #[source] std::io::Error),
    #[error("{0}")]
    Parse(String),
    #[error("{0}")]
    Serialize(String),
    #[error("не удалось сохранить {0}: {1}")]
    Write(PathBuf, #[source] std::io::Error),
}

impl Settings {
    /// Читает настройки из текста TOML.
    ///
    /// # Errors
    ///
    /// Текст не разбирается как настройки — `SettingsError::Parse`.
    pub fn parse(text: &str) -> Result<Self, SettingsError> {
        toml::from_str(text).map_err(|error| SettingsError::Parse(format!("файл настроек испорчен: {error}")))
    }

    /// Сериализует настройки в текст TOML.
    ///
    /// # Errors
    ///
    /// Настройки не сериализуются — `SettingsError::Serialize` (для корректных значений
    /// не встречается: все поля — строки и булевы).
    pub fn to_toml(&self) -> Result<String, SettingsError> {
        toml::to_string(self).map_err(|error| SettingsError::Serialize(error.to_string()))
    }

    /// Нет файла — пустые настройки, а не ошибка: так выглядит первый запуск.
    ///
    /// # Errors
    ///
    /// Файл есть, но не прочитался — `SettingsError::Read`; содержимое не разобралось —
    /// `SettingsError::Parse`.
    pub fn load(path: &Path) -> Result<Self, SettingsError> {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(SettingsError::Read(path.to_path_buf(), error)),
        }
    }

    /// Создаёт недостающие каталоги и перезаписывает файл целиком.
    ///
    /// # Errors
    ///
    /// Настройки не сериализовались — `SettingsError::Serialize`; каталог не создался
    /// или файл не записался — `SettingsError::Write`.
    pub fn save(&self, path: &Path) -> Result<(), SettingsError> {
        let text = self.to_toml()?;
        let dir = path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(dir).map_err(|error| SettingsError::Write(dir.to_path_buf(), error))?;
        files::replace_file(path, text.as_bytes()).map_err(|error| SettingsError::Write(path.to_path_buf(), error))
    }

    /// Ставит сервер первым в списке — новый добавляет. Имя и ссылку обновляет по аргументам:
    /// имя в списке — то, что ответил сервис. Возвращает `true`, если список изменился.
    pub fn touch_server(&mut self, id: &str, name: &str, url: &str) -> bool {
        let known = self.servers.iter().position(|server| server.id == id);
        let fresh = RememberedServer {
            id: id.to_string(),
            name: name.to_string(),
            url: url.to_string(),
        };
        if let Some(index) = known {
            if index == 0 && self.servers[0] == fresh {
                return false;
            }
            self.servers.remove(index);
        }
        self.servers.insert(0, fresh);
        true
    }

    /// Убирает сервер из списка. Возвращает `true`, если он там был.
    pub fn forget_server(&mut self, id: &str) -> bool {
        let before = self.servers.len();
        self.servers.retain(|server| server.id != id);
        self.servers.len() != before
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use super::*;

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    /// Свой каталог на тест: тесты идут параллельно.
    fn temp_path() -> PathBuf {
        let unique = format!(
            "kiotalk-settings-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        std::env::temp_dir().join(unique).join("kiotalk").join("config.toml")
    }

    const SECRET_A: &str = "Ab3xYzQwEr12Cd5LmNo9Pq";
    const SECRET_B: &str = "Kl9mNopQrSt8Uv7Wx6Yz5Q";
    const URL_A: &str = "https://<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq";
    const URL_B: &str = "https://<service-domain>/j#s=Kl9mNopQrSt8Uv7Wx6Yz5Q";

    fn server(id: &str, name: &str, secret: &str) -> RememberedServer {
        RememberedServer {
            id: id.to_string(),
            name: name.to_string(),
            url: format!("https://<service-domain>/j#s={secret}"),
        }
    }

    fn ids(settings: &Settings) -> Vec<&str> {
        settings.servers.iter().map(|server| server.id.as_str()).collect()
    }

    #[test]
    fn round_trip_keeps_all_fields() {
        let settings = Settings {
            name: "Анна".into(),
            server_url: "http://127.0.0.1:8080".into(),
            organizer_secret: "s3cret".into(),
            microphone_on: false,
            servers: Vec::new(),
            enhanced_noise_suppression_on: false,
        };
        assert_eq!(Settings::parse(&settings.to_toml().unwrap()).unwrap(), settings);
    }

    #[test]
    fn missing_keys_are_empty() {
        let parsed = Settings::parse("name = \"Борис\"\n").unwrap();
        assert_eq!(
            parsed,
            Settings {
                name: "Борис".into(),
                ..Default::default()
            }
        );
    }

    #[test]
    fn unknown_key_is_ignored() {
        assert_eq!(Settings::parse("future_option = true\n").unwrap(), Settings::default());
    }

    #[test]
    fn quotes_and_backslashes_survive_round_trip() {
        let settings = Settings {
            name: "C:\\Users\\\"Анна\"".into(),
            ..Default::default()
        };
        assert_eq!(Settings::parse(&settings.to_toml().unwrap()).unwrap(), settings);
    }

    #[test]
    fn microphone_is_on_by_default_and_survives_round_trip() {
        assert!(
            Settings::default().microphone_on,
            "по умолчанию микрофон при входе включён"
        );
        let settings = Settings {
            microphone_on: false,
            ..Default::default()
        };
        assert_eq!(Settings::parse(&settings.to_toml().unwrap()).unwrap(), settings);
    }

    #[test]
    fn microphone_in_old_file_without_the_key_is_on() {
        assert!(Settings::parse("name = \"Борис\"\n").unwrap().microphone_on);
    }

    #[test]
    fn old_file_with_the_noise_suppression_key_is_read_without_it() {
        // Выключателя RNNoise больше нет: ключ прежних файлов читается, но ни на что не влияет.
        let parsed = Settings::parse("name = \"Борис\"\nnoise_suppression_on = false\n").unwrap();
        assert_eq!(
            parsed,
            Settings {
                name: "Борис".into(),
                ..Default::default()
            }
        );
        // По строкам файла: соседний ключ `enhanced_noise_suppression_on` содержит ту же подстроку.
        assert!(
            !parsed
                .to_toml()
                .unwrap()
                .lines()
                .any(|line| line.starts_with("noise_suppression_on")),
            "ключ больше не пишется в файл"
        );
    }

    #[test]
    fn enhanced_noise_suppression_is_off_by_default_and_survives_round_trip() {
        assert!(
            !Settings::default().enhanced_noise_suppression_on,
            "по умолчанию улучшенное выключено"
        );
        let settings = Settings {
            enhanced_noise_suppression_on: true,
            ..Default::default()
        };
        assert_eq!(Settings::parse(&settings.to_toml().unwrap()).unwrap(), settings);
    }

    #[test]
    fn enhanced_noise_suppression_in_old_file_without_the_key_is_off() {
        assert!(
            !Settings::parse("name = \"Борис\"\n")
                .unwrap()
                .enhanced_noise_suppression_on
        );
    }

    #[test]
    fn servers_survive_round_trip_and_keep_order() {
        let settings = Settings {
            name: "Дима".into(),
            servers: vec![server("b", "Кладовка", SECRET_B), server("a", "Штаб", SECRET_A)],
            ..Default::default()
        };
        let text = settings.to_toml().unwrap();
        assert!(text.contains("[[servers]]"), "{text}");
        assert_eq!(Settings::parse(&text).unwrap(), settings);
    }

    #[test]
    fn old_file_without_servers_reads_as_empty_list() {
        let parsed = Settings::parse("name = \"Борис\"\nserver_url = \"https://<service-domain>\"\n").unwrap();
        assert_eq!(parsed.servers, [] as [RememberedServer; 0]);
    }

    #[test]
    fn opened_server_comes_first_and_a_new_one_is_added() {
        let mut settings = Settings::default();
        assert!(settings.touch_server("a", "Штаб", URL_A));
        assert!(settings.touch_server("b", "Кладовка", URL_B));
        assert_eq!(ids(&settings), ["b", "a"], "последний открытый — первый");
        assert!(settings.touch_server("a", "Штаб", URL_A));
        assert_eq!(ids(&settings), ["a", "b"], "вошедший сервер встал первым");
        assert!(
            !settings.touch_server("a", "Штаб", URL_A),
            "тот же сервер первым — список не изменился"
        );
        assert_eq!(settings.servers.len(), 2, "тот же сервер не дублируется");
    }

    #[test]
    fn reopened_server_takes_the_new_name_and_link() {
        let mut settings = Settings::default();
        settings.touch_server("a", "Штаб", URL_A);
        assert!(settings.touch_server("a", "Штаб квартиры", URL_B));
        assert_eq!(settings.servers, vec![server("a", "Штаб квартиры", SECRET_B)]);
    }

    #[test]
    fn forgetting_removes_only_that_server() {
        let mut settings = Settings::default();
        settings.touch_server("a", "Штаб", URL_A);
        settings.touch_server("b", "Кладовка", URL_B);
        assert!(settings.forget_server("a"));
        assert!(!settings.forget_server("a"), "его уже нет");
        assert_eq!(settings.servers, vec![server("b", "Кладовка", SECRET_B)]);
    }

    #[test]
    fn broken_file_is_reported() {
        let error = Settings::parse("name = ").unwrap_err();
        assert!(matches!(error, SettingsError::Parse(_)), "{error}");
        assert!(error.to_string().contains("файл настроек испорчен"), "{error}");
    }

    #[test]
    fn load_of_missing_file_gives_defaults() {
        assert_eq!(Settings::load(&temp_path()).unwrap(), Settings::default());
    }

    #[test]
    fn save_creates_directories_and_load_reads_back() {
        let path = temp_path();
        let settings = Settings {
            organizer_secret: "dev-organizer-secret".into(),
            servers: vec![server("Ab3xYzQwEr12", "Штаб", SECRET_A)],
            ..Default::default()
        };
        settings.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("organizer_secret = \"dev-organizer-secret\""), "{text}");
        // Файл заменяется временным: временного после сохранения не остаётся.
        assert!(!path.with_file_name(".config.toml.tmp").exists());
        assert_eq!(Settings::load(&path).unwrap(), settings);
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }
}
