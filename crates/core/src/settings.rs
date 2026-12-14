use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Deserializer, Serialize};

use crate::files;

mod queue;
pub use queue::{QueueSettings, TeamModes};

/// Настройки приложения. Хранятся в `%APPDATA%\kiotalk\config.toml`.
/// Отсутствующие ключи читаются значениями по умолчанию, лишние игнорируются: файл
/// можно дописывать руками, а файл мира ссылок (`name`, `server_url`,
/// `organizer_secret`, таблицы `[[servers]]`) читается без ошибки (спека У6, Р1).
///
/// Файл получает ту же чувствительность, что и пароль учётной записи: в нём лежит
/// токен сессии, который открывает доступ к разговорам (Р2).
///
/// `default` стоит на структуре, а не на полях: отсутствующий ключ читается из
/// `Settings::default()` — так `microphone_on` без ключа включён, а не `false`
/// от `bool::default()`; `servers` без ключа — пустой список.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Разрешения привязаны к публичному идентификатору устройства профиля.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub queues: std::collections::BTreeMap<String, QueueSettings>,
    /// Адрес сервиса, как его ввели на «Входе»; без схемы считается `https://`.
    /// Пустой — адрес ещё не вводили, поле «Входа» пустое с подсказкой.
    pub service_url: String,
    /// Токен сессии учётной записи; пустой — сессии нет, открывается «Вход».
    pub session_token: String,
    /// Включён ли микрофон при входе. Запоминается при переключении во время встречи:
    /// вход сразу публикует или не публикует трек, без публикации с немедленным снятием.
    pub microphone_on: bool,
    /// Улучшенное шумоподавление микрофона (`DeepFilterNet` 3, шаг 12). Запоминается при
    /// переключении во время встречи.
    pub enhanced_noise_suppression_on: bool,
    /// Проверять обновления при старте. Отключается пользователем; старый файл без ключа
    /// читается как включённая проверка — новый релиз должен находиться без действий.
    pub update_check_on: bool,
    /// Порядок серверов в «Ваших серверах» — идентификаторы; первый — последний открытый.
    /// Имена и состав приходят с сервиса, в файле только привычный порядок (Р10).
    #[serde(deserialize_with = "deserialize_servers")]
    pub servers: Vec<String>,
}

impl Default for Settings {
    /// Микрофон при входе включён: так ведёт себя и первая встреча без файла настроек,
    /// и старый файл без этого ключа.
    fn default() -> Self {
        Self {
            queues: std::collections::BTreeMap::new(),
            service_url: String::new(),
            session_token: String::new(),
            microphone_on: true,
            // Улучшенное шумоподавление выключено: стоит 4,5 % ядра и 30 мс задержки
            // (спека A9); старый файл без ключа тоже читается как выключенное.
            enhanced_noise_suppression_on: false,
            // Проверка обновлений включена; старый файл без ключа — тоже.
            update_check_on: true,
            servers: Vec::new(),
        }
    }
}

/// Порядок серверов читается терпимо (Р1): новые файлы хранят строки-идентификаторы,
/// старые — таблицы `[[servers]]` с `id`/`name`/`url` мира ссылок. Таблицы отбрасываются
/// по одной: несовпадение типа на поле целиком считало бы весь файл испорченным.
fn deserialize_servers<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let entries = Vec::<toml::Value>::deserialize(deserializer)?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| match entry {
            toml::Value::String(id) => Some(id),
            _ => None,
        })
        .collect())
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
    /// не встречается: все поля — строки, булевы и массив строк).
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

    /// Поднимает сервер наверх порядка — последний открытый стоит первым; нового
    /// добавляет первым же.
    pub fn touch_server(&mut self, id: &str) {
        self.servers.retain(|known| known != id);
        self.servers.insert(0, id.to_string());
    }

    /// Убирает сервер из порядка.
    pub fn forget_server(&mut self, id: &str) {
        self.servers.retain(|known| known != id);
    }

    /// Сводит порядок с ответом сервиса: в порядке остаются только присланные серверы —
    /// знакомые в прежнем порядке, незнакомые добавляются в конец (Р10).
    pub fn sync_server_order(&mut self, fetched: &[String]) {
        let mut next: Vec<String> = self
            .servers
            .iter()
            .filter(|known| fetched.contains(known))
            .cloned()
            .collect();
        for id in fetched {
            if !next.contains(id) {
                next.push(id.clone());
            }
        }
        self.servers = next;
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

    /// Файл мира ссылок: ключи, которых больше нет, и таблицы `[[servers]]`.
    const OLD_FILE: &str = "name = \"Борис\"\n\
        server_url = \"https://service.example\"\n\
        organizer_secret = \"s3cret\"\n\
        microphone_on = false\n\
        \n\
        [[servers]]\n\
        id = \"a\"\n\
        name = \"Штаб\"\n\
        url = \"https://service.example/j#s=Ab3xYzQwEr12Cd5LmNo9Pq\"\n\
        \n\
        [[servers]]\n\
        id = \"b\"\n\
        name = \"Кладовка\"\n\
        url = \"https://service.example/j#s=Kl9mNopQrSt8Uv7Wx6Yz5Q\"\n";

    fn ids(settings: &Settings) -> Vec<&str> {
        settings.servers.iter().map(String::as_str).collect()
    }

    #[test]
    fn parses_new_config_and_roundtrips() {
        let path = temp_path();
        let settings = Settings {
            service_url: "https://talk.example.com/sub".into(),
            queues: std::collections::BTreeMap::new(),
            session_token: "s3ss10n-t0ken".into(),
            microphone_on: false,
            enhanced_noise_suppression_on: true,
            update_check_on: true,
            servers: vec!["b".into(), "a".into(), "c".into()],
        };
        settings.save(&path).unwrap();
        assert_eq!(
            Settings::load(&path).unwrap(),
            settings,
            "все поля и порядок серверов на месте"
        );
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("servers = [\"b\", \"a\", \"c\"]"),
            "порядок лежит строками-идентификаторами: {text}"
        );
        assert!(!text.contains("[[servers]]"), "таблиц мира ссылок в файле нет: {text}");
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn missing_keys_use_defaults() {
        assert_eq!(
            Settings::parse("").unwrap(),
            Settings::default(),
            "пустой файл — дефолты"
        );
        assert_eq!(
            Settings::parse("microphone_on = false\n").unwrap(),
            Settings {
                microphone_on: false,
                ..Settings::default()
            },
            "отсутствующие ключи не мешают прочитанным"
        );
        assert!(Settings::default().servers.is_empty(), "порядок серверов пуст");
        assert!(Settings::default().session_token.is_empty(), "сессии нет");
        assert!(Settings::default().service_url.is_empty(), "адрес ещё не вводили");
    }

    #[test]
    fn tolerates_old_servers_tables() {
        let parsed = Settings::parse(OLD_FILE).unwrap();
        assert_eq!(
            parsed,
            Settings {
                microphone_on: false,
                ..Settings::default()
            },
            "таблицы `[[servers]]` и старые ключи отброшены, остальные поля на месте"
        );
    }

    /// Смешанный файл: строка-идентификатор рядом с таблицей мира ссылок читается,
    /// таблица отбрасывается, идентификатор остаётся.
    #[test]
    fn mixed_servers_keep_only_identifiers() {
        let text = "servers = [\"a\"]\n";
        assert_eq!(Settings::parse(text).unwrap().servers, ["a"]);
    }

    /// Порядок расходится с сервисом (Review Focus 2): новый у сервиса сервер уходит
    /// в конец, исчезнувший вычищается, привычный порядок знакомых сохраняется —
    /// и переживает запись с чтением.
    #[test]
    fn sync_server_order_appends_unknown_and_drops_vanished() {
        let mut settings = Settings {
            servers: vec!["a".into(), "b".into(), "c".into()],
            ..Settings::default()
        };
        let fetched = vec!["c".to_string(), "x".to_string(), "a".to_string()];
        settings.sync_server_order(&fetched);
        assert_eq!(
            ids(&settings),
            ["a", "c", "x"],
            "знакомые в прежнем порядке, незнакомый в конец, исчезнувший (`b`) вычищен"
        );
        let text = settings.to_toml().unwrap();
        assert_eq!(Settings::parse(&text).unwrap().servers, ["a", "c", "x"]);
    }

    /// Порядок переживает сохранение и чтение файла (Review Focus 2).
    #[test]
    fn settings_roundtrip_preserves_server_order() {
        let path = temp_path();
        let mut settings = Settings::default();
        settings.touch_server("b");
        settings.touch_server("a");
        settings.sync_server_order(&["c".to_string(), "a".to_string(), "b".to_string()]);
        settings.save(&path).unwrap();
        assert_eq!(ids(&settings), ["a", "b", "c"]);
        assert_eq!(
            ids(&Settings::load(&path).unwrap()),
            ["a", "b", "c"],
            "порядок после чтения — тот же"
        );
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn touch_server_moves_to_front() {
        let mut settings = Settings::default();
        settings.touch_server("a");
        settings.touch_server("b");
        assert_eq!(ids(&settings), ["b", "a"], "последний открытый — первый");
        settings.touch_server("a");
        assert_eq!(ids(&settings), ["a", "b"], "вошедший сервер встал первым");
        assert_eq!(settings.servers.len(), 2, "тот же сервер не дублируется");
    }

    #[test]
    fn forget_server_removes() {
        let mut settings = Settings::default();
        settings.touch_server("a");
        settings.touch_server("b");
        settings.forget_server("a");
        assert_eq!(ids(&settings), ["b"], "сервер убран из порядка");
        settings.forget_server("a");
        assert_eq!(ids(&settings), ["b"], "повторное удаление ничего не меняет");
    }

    #[test]
    fn unknown_key_is_ignored() {
        assert_eq!(Settings::parse("future_option = true\n").unwrap(), Settings::default());
    }

    #[test]
    fn quotes_and_backslashes_survive_round_trip() {
        let settings = Settings {
            service_url: "https://host/C:\\Users\\\"Анна\"".into(),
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
        assert!(Settings::parse("service_url = \"https://x\"\n").unwrap().microphone_on);
    }

    #[test]
    fn old_file_with_the_noise_suppression_key_is_read_without_it() {
        // Выключателя RNNoise больше нет: ключ прежних файлов читается, но ни на что не влияет.
        let parsed = Settings::parse("service_url = \"https://x\"\nnoise_suppression_on = false\n").unwrap();
        assert_eq!(
            parsed,
            Settings {
                service_url: "https://x".into(),
                ..Settings::default()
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
            !Settings::parse("service_url = \"https://x\"\n")
                .unwrap()
                .enhanced_noise_suppression_on
        );
    }

    #[test]
    fn update_check_is_on_by_default_and_survives_round_trip() {
        assert!(
            Settings::default().update_check_on,
            "по умолчанию проверка обновлений включена"
        );
        let settings = Settings {
            update_check_on: false,
            ..Default::default()
        };
        assert_eq!(Settings::parse(&settings.to_toml().unwrap()).unwrap(), settings);
    }

    #[test]
    fn update_check_in_old_file_without_the_key_is_on() {
        assert!(
            Settings::parse("service_url = \"https://x\"\n")
                .unwrap()
                .update_check_on
        );
    }

    #[test]
    fn broken_file_is_reported() {
        let error = Settings::parse("service_url = ").unwrap_err();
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
            session_token: "dev-session-token".into(),
            servers: vec!["Ab3xYzQwEr12".to_string()],
            ..Default::default()
        };
        settings.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("session_token = \"dev-session-token\""), "{text}");
        // Файл заменяется временным: временного после сохранения не остаётся.
        assert!(!path.with_file_name(".config.toml.tmp").exists());
        assert_eq!(Settings::load(&path).unwrap(), settings);
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }
}
