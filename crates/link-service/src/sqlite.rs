//! SQLite — единственная реализация `Store`. Обычный SQL без особенностей SQLite,
//! время — целые unix-секунды, байты — BLOB: переход на Postgres не тронет запросы.

use std::{
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError},
};

use rusqlite::{Connection, OptionalExtension, params};

use crate::store::{Store, StoreError, StoredRoom, StoredServer};

/// Версия схемы в `PRAGMA user_version`: проверяется при старте, пока одна.
const SCHEMA_VERSION: i64 = 1;

const SCHEMA: &str = "
    CREATE TABLE servers (
        id         TEXT PRIMARY KEY,
        name       TEXT NOT NULL,
        key        BLOB NOT NULL,
        link_hash  BLOB NOT NULL UNIQUE,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE rooms (
        server_id TEXT NOT NULL,
        id        TEXT NOT NULL,
        name      TEXT NOT NULL,
        PRIMARY KEY (server_id, id)
    );
";

#[derive(Debug)]
pub struct SqliteStore(Mutex<Connection>);

impl SqliteStore {
    /// Открывает файл `path`; схема создаётся при первом старте.
    ///
    /// # Errors
    ///
    /// Возвращает ошибку SQLite, если файл базы не открылся, схема не создаётся
    /// или версия схемы в базе новее, чем знает сервис.
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        Self::connect(Connection::open(path)?)
    }

    /// База в памяти — для тестов.
    ///
    /// # Errors
    ///
    /// Возвращает ошибку SQLite, если базу в памяти не удалось создать или
    /// инициализировать схемой.
    pub fn open_in_memory() -> rusqlite::Result<Self> {
        Self::connect(Connection::open_in_memory()?)
    }

    /// Журнал и синхронизация — по умолчанию SQLite: один файл и полная синхронизация,
    /// сбои переживает из коробки.
    fn connect(conn: Connection) -> rusqlite::Result<Self> {
        let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        match version {
            0 => {
                conn.execute_batch(SCHEMA)?;
                conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))?;
            }
            SCHEMA_VERSION => {}
            newer => {
                return Err(rusqlite::Error::InvalidParameterName(format!(
                    "схема базы версии {newer}, а сервис знает до {SCHEMA_VERSION}: обновите сервис"
                )));
            }
        }
        Ok(Self(Mutex::new(conn)))
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn error(error: impl std::fmt::Display) -> StoreError {
    StoreError(error.to_string())
}

impl Store for SqliteStore {
    fn server_by_link(&self, link_hash: &[u8; 32]) -> Result<Option<StoredServer>, StoreError> {
        let conn = self.lock();
        let found = conn
            .query_row(
                "SELECT id, name, key FROM servers WHERE link_hash = ?1",
                params![link_hash.as_slice()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(error)?;
        let Some((id, name, key)) = found else {
            return Ok(None);
        };
        let mut statement = conn
            .prepare("SELECT id, name FROM rooms WHERE server_id = ?1 ORDER BY id")
            .map_err(error)?;
        let rooms = statement
            .query_map(params![id], |row| {
                Ok(StoredRoom {
                    id: row.get(0)?,
                    name: row.get(1)?,
                })
            })
            .map_err(error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(error)?;
        let key: [u8; 32] = key
            .try_into()
            .map_err(|_| StoreError(format!("ключ сервера {id} не из 32 байтов")))?;
        Ok(Some(StoredServer { id, name, key, rooms }))
    }

    #[expect(clippy::cast_possible_wrap, reason = "unix-секунды укладываются в i64 до 2262 года")]
    fn create_server(&self, server: &StoredServer, link_hash: &[u8; 32], created_at: u64) -> Result<(), StoreError> {
        let mut conn = self.lock();
        let transaction = conn.transaction().map_err(error)?;
        transaction
            .execute(
                "INSERT INTO servers (id, name, key, link_hash, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    server.id,
                    server.name,
                    server.key.as_slice(),
                    link_hash.as_slice(),
                    created_at as i64
                ],
            )
            .map_err(error)?;
        for room in &server.rooms {
            transaction
                .execute(
                    "INSERT INTO rooms (server_id, id, name) VALUES (?1, ?2, ?3)",
                    params![server.id, room.id, room.name],
                )
                .map_err(error)?;
        }
        transaction.commit().map_err(error)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use super::*;
    use crate::store::{DEFAULT_ROOM_ID, DEFAULT_ROOM_NAME, link_hash};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    /// Свой файл на тест: тесты идут параллельно.
    fn temp_path() -> PathBuf {
        let unique = format!(
            "kiotalk-sqlite-{}-{}.db",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        std::env::temp_dir().join(unique)
    }

    /// Windows может держать файл базы мгновение после закрытия соединения — антивирус и
    /// индексатор: удаление повторяется с паузой, чтобы тест не зависел от этой гонки.
    fn remove_file_wait(path: &Path) {
        for attempt in 0..20 {
            match std::fs::remove_file(path) {
                Ok(()) => return,
                Err(error) if attempt == 19 => panic!("файл {} не освободился: {error}", path.display()),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        }
    }

    fn hash(byte: u8) -> [u8; 32] {
        [byte; 32]
    }

    fn server(id: &str, name: &str) -> StoredServer {
        StoredServer {
            id: id.to_string(),
            name: name.to_string(),
            key: [7; 32],
            rooms: vec![StoredRoom {
                id: DEFAULT_ROOM_ID.to_string(),
                name: DEFAULT_ROOM_NAME.to_string(),
            }],
        }
    }

    #[test]
    fn created_server_is_found_by_link_hash_with_its_room() {
        let store = SqliteStore::open_in_memory().unwrap();
        store
            .create_server(&server("Ab3xYzQwEr12", "Штаб"), &hash(1), 1_700_000_000)
            .unwrap();
        assert_eq!(
            store.server_by_link(&hash(1)).unwrap(),
            Some(server("Ab3xYzQwEr12", "Штаб"))
        );
        assert_eq!(store.server_by_link(&hash(2)).unwrap(), None, "чужой хеш");
    }

    #[test]
    fn creation_is_one_operation() {
        let store = SqliteStore::open_in_memory().unwrap();
        store
            .create_server(&server("Ab3xYzQwEr12", "Штаб"), &hash(1), 0)
            .unwrap();
        // Тот же идентификатор снова: сервер не создан — и его комната тоже.
        let mut clashing = server("Ab3xYzQwEr12", "Другой");
        clashing.rooms.push(StoredRoom {
            id: "extra".to_string(),
            name: "Лишняя".to_string(),
        });
        assert!(store.create_server(&clashing, &hash(3), 0).is_err());
        assert_eq!(store.server_by_link(&hash(3)).unwrap(), None, "сервер не создан");
        let first = store.server_by_link(&hash(1)).unwrap().unwrap();
        assert_eq!(first.name, "Штаб");
        assert_eq!(first.rooms.len(), 1, "лишняя комната не попала в базу");
        // Хеш ссылки уникален: две ссылки на один хеш не заводятся.
        assert!(
            store
                .create_server(&server("Kl9mNopQrSt8", "Кладовка"), &hash(1), 0)
                .is_err()
        );
    }

    #[test]
    fn link_hash_matches_the_service_function() {
        let store = SqliteStore::open_in_memory().unwrap();
        store
            .create_server(&server("Ab3xYzQwEr12", "Штаб"), &link_hash("Ab3xYzQwEr12Cd5LmNo9Pq"), 0)
            .unwrap();
        assert!(
            store
                .server_by_link(&link_hash("Ab3xYzQwEr12Cd5LmNo9Pq"))
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .server_by_link(&link_hash("Kl9mNopQrSt8Uv7Wx6Yz5Q"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn schema_is_created_on_first_start_and_survives_reopen() {
        let path = temp_path();
        {
            let store = SqliteStore::open(&path).unwrap();
            store
                .create_server(&server("Ab3xYzQwEr12", "Штаб"), &hash(1), 0)
                .unwrap();
        }
        let reopened = SqliteStore::open(&path).unwrap();
        assert_eq!(
            reopened.server_by_link(&hash(1)).unwrap().unwrap().name,
            "Штаб",
            "данные пережили перезапуск"
        );
        // Соединение закрывается до удаления: Windows не даёт удалить открытый файл.
        drop(reopened);
        remove_file_wait(&path);
    }

    #[test]
    fn newer_schema_is_refused() {
        let path = temp_path();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("PRAGMA user_version = 2").unwrap();
        }
        let error = SqliteStore::open(&path).unwrap_err();
        assert!(error.to_string().contains("версии 2"), "{error}");
        remove_file_wait(&path);
    }
}
