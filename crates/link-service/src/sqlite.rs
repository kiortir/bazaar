//! SQLite — единственная реализация `Store`. Обычный SQL без особенностей SQLite,
//! время — целые unix-секунды, байты — BLOB: переход на Postgres не тронет запросы.

use std::{
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError},
};

use rusqlite::{Connection, OptionalExtension, params};

use crate::store::{Store, StoreError, StoredAccount, StoredRoom, StoredServer, StoredSession};

/// Версия схемы в `PRAGMA user_version`: проверяется при старте.
const SCHEMA_VERSION: i64 = 2;

/// Свежая схема (версия 2): серверы и комнаты плюс учётные записи и сессии.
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
    CREATE TABLE accounts (
        id            TEXT PRIMARY KEY,
        username      TEXT NOT NULL UNIQUE,
        display_name  TEXT NOT NULL,
        password_hash TEXT NOT NULL,
        is_admin      INTEGER NOT NULL,
        created_at    INTEGER NOT NULL
    );
    CREATE TABLE sessions (
        token_hash BLOB NOT NULL UNIQUE,
        account_id TEXT NOT NULL REFERENCES accounts(id),
        created_at INTEGER NOT NULL,
        last_used  INTEGER NOT NULL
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
            1 => {
                // Доработка базы версии 1: таблицы учётных записей и сессий.
                // Серверы и комнаты остаются — старый клиент работает до шага У2.
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS accounts (
                        id            TEXT PRIMARY KEY,
                        username      TEXT NOT NULL UNIQUE,
                        display_name  TEXT NOT NULL,
                        password_hash TEXT NOT NULL,
                        is_admin      INTEGER NOT NULL,
                        created_at    INTEGER NOT NULL
                    );
                    CREATE TABLE IF NOT EXISTS sessions (
                        token_hash BLOB NOT NULL UNIQUE,
                        account_id TEXT NOT NULL REFERENCES accounts(id),
                        created_at INTEGER NOT NULL,
                        last_used  INTEGER NOT NULL
                    );",
                )?;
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

    #[expect(clippy::cast_possible_wrap, reason = "unix-секунды укладываются в i64 до 2262 года")]
    fn create_account(&self, account: &StoredAccount, created_at: u64) -> Result<(), StoreError> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO accounts (id, username, display_name, password_hash, is_admin, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                account.id,
                account.username,
                account.display_name,
                account.password_hash,
                i64::from(account.is_admin),
                created_at as i64
            ],
        )
        .map(|_| ())
        .map_err(error)
    }

    fn account_by_username(&self, username: &str) -> Result<Option<StoredAccount>, StoreError> {
        let conn = self.lock();
        let found = conn
            .query_row(
                "SELECT id, username, display_name, password_hash, is_admin \
                 FROM accounts WHERE username = ?1",
                params![username],
                |row| {
                    Ok(StoredAccount {
                        id: row.get(0)?,
                        username: row.get(1)?,
                        display_name: row.get(2)?,
                        password_hash: row.get(3)?,
                        is_admin: row.get::<_, i64>(4)? != 0,
                    })
                },
            )
            .optional()
            .map_err(error)?;
        Ok(found)
    }

    fn set_password(&self, account_id: &str, password_hash: &str) -> Result<(), StoreError> {
        let conn = self.lock();
        let updated = conn
            .execute(
                "UPDATE accounts SET password_hash = ?2 WHERE id = ?1",
                params![account_id, password_hash],
            )
            .map_err(error)?;
        if updated == 0 {
            return Err(StoreError(format!("учётной записи {account_id} нет")));
        }
        Ok(())
    }

    #[expect(clippy::cast_possible_wrap, reason = "unix-секунды укладываются в i64 до 2262 года")]
    fn create_session(&self, session: &StoredSession) -> Result<(), StoreError> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO sessions (token_hash, account_id, created_at, last_used) VALUES (?1, ?2, ?3, ?4)",
            params![
                session.token_hash.as_slice(),
                session.account_id,
                session.created_at as i64,
                session.last_used as i64
            ],
        )
        .map(|_| ())
        .map_err(error)
    }

    fn session_by_token(&self, token_hash: &[u8; 32]) -> Result<Option<(StoredAccount, u64)>, StoreError> {
        let conn = self.lock();
        let found = conn
            .query_row(
                "SELECT a.id, a.username, a.display_name, a.password_hash, a.is_admin, s.last_used \
                 FROM sessions s JOIN accounts a ON a.id = s.account_id WHERE s.token_hash = ?1",
                params![token_hash.as_slice()],
                |row| {
                    Ok((
                        StoredAccount {
                            id: row.get(0)?,
                            username: row.get(1)?,
                            display_name: row.get(2)?,
                            password_hash: row.get(3)?,
                            is_admin: row.get::<_, i64>(4)? != 0,
                        },
                        row.get::<_, i64>(5)?,
                    ))
                },
            )
            .optional()
            .map_err(error)?;
        Ok(found.map(|(account, last_used)| {
            #[expect(clippy::cast_sign_loss, reason = "unix-секунды неотрицательны")]
            let last_used = last_used as u64;
            (account, last_used)
        }))
    }

    #[expect(clippy::cast_possible_wrap, reason = "unix-секунды укладываются в i64 до 2262 года")]
    fn touch_session(&self, token_hash: &[u8; 32], last_used: u64) -> Result<(), StoreError> {
        let conn = self.lock();
        conn.execute(
            "UPDATE sessions SET last_used = ?2 WHERE token_hash = ?1",
            params![token_hash.as_slice(), last_used as i64],
        )
        .map(|_| ())
        .map_err(error)
    }

    fn revoke_session(&self, token_hash: &[u8; 32]) -> Result<(), StoreError> {
        let conn = self.lock();
        conn.execute(
            "DELETE FROM sessions WHERE token_hash = ?1",
            params![token_hash.as_slice()],
        )
        .map(|_| ())
        .map_err(error)
    }

    fn revoke_account_sessions(&self, account_id: &str) -> Result<(), StoreError> {
        let conn = self.lock();
        conn.execute("DELETE FROM sessions WHERE account_id = ?1", params![account_id])
            .map(|_| ())
            .map_err(error)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use super::*;
    use crate::store::{DEFAULT_ROOM_ID, DEFAULT_ROOM_NAME, StoredSession, link_hash};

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
            conn.execute_batch("PRAGMA user_version = 3").unwrap();
        }
        let error = SqliteStore::open(&path).unwrap_err();
        assert!(error.to_string().contains("версии 3"), "{error}");
        remove_file_wait(&path);
    }

    fn user(username: &str) -> StoredAccount {
        StoredAccount {
            id: "019543c0-0000-7000-8000-000000000001".to_string(),
            username: username.to_string(),
            display_name: "Анна".to_string(),
            password_hash: "$argon2id$placeholder".to_string(),
            is_admin: false,
        }
    }

    #[test]
    fn accounts_round_trip_by_username() {
        let store = SqliteStore::open_in_memory().unwrap();
        store.create_account(&user("anna"), 1_700_000_000).unwrap();
        let found = store.account_by_username("anna").unwrap().unwrap();
        assert_eq!(found.id, user("anna").id);
        assert_eq!(found.display_name, "Анна");
        assert!(!found.is_admin);
        assert_eq!(store.account_by_username("peter").unwrap(), None, "чужой логин");
    }

    #[test]
    fn duplicate_username_is_refused() {
        let store = SqliteStore::open_in_memory().unwrap();
        store.create_account(&user("anna"), 0).unwrap();
        assert!(store.create_account(&user("anna"), 0).is_err(), "логин уникален");
    }

    #[test]
    fn password_is_replaced_and_admin_flag_kept() {
        let store = SqliteStore::open_in_memory().unwrap();
        let mut admin = user("root");
        admin.is_admin = true;
        store.create_account(&admin, 0).unwrap();
        store.set_password(&admin.id, "$argon2id$new").unwrap();
        let found = store.account_by_username("root").unwrap().unwrap();
        assert_eq!(found.password_hash, "$argon2id$new");
        assert!(found.is_admin, "флаг администратора пережил смену пароля");
    }

    #[test]
    fn accounts_survive_reopen() {
        let path = temp_path();
        {
            let store = SqliteStore::open(&path).unwrap();
            store.create_account(&user("anna"), 0).unwrap();
        }
        let reopened = SqliteStore::open(&path).unwrap();
        assert_eq!(
            reopened.account_by_username("anna").unwrap().unwrap().display_name,
            "Анна"
        );
        drop(reopened);
        remove_file_wait(&path);
    }

    #[test]
    fn version_1_database_gains_accounts_and_keeps_servers() {
        let path = temp_path();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("PRAGMA user_version = 1").unwrap();
            conn.execute_batch(
                "CREATE TABLE servers (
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
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO servers (id, name, key, link_hash, created_at) VALUES ('srv', 'Штаб', ?1, ?2, 0)",
                params![vec![7u8; 32], vec![1u8; 32]],
            )
            .unwrap();
        }
        let store = SqliteStore::open(&path).unwrap();
        store.create_account(&user("anna"), 0).unwrap();
        assert!(store.account_by_username("anna").unwrap().is_some());
        // Серверы версии 1 живы: запрос по ссылке отвечает (комнат не заводили).
        assert_eq!(
            store.server_by_link(&[1; 32]).unwrap().map(|s| s.name),
            Some("Штаб".to_string())
        );
        drop(store);
        remove_file_wait(&path);
    }

    fn session(account: &StoredAccount, token_hash: [u8; 32]) -> StoredSession {
        StoredSession {
            token_hash,
            account_id: account.id.clone(),
            created_at: 100,
            last_used: 100,
        }
    }

    #[test]
    fn sessions_round_trip_by_token_hash() {
        let store = SqliteStore::open_in_memory().unwrap();
        let anna = user("anna");
        store.create_account(&anna, 0).unwrap();
        let token_hash = [1u8; 32];
        store.create_session(&session(&anna, token_hash)).unwrap();
        let (found, last_used) = store.session_by_token(&token_hash).unwrap().unwrap();
        assert_eq!(found.username, "anna");
        assert_eq!(last_used, 100);
        assert_eq!(store.session_by_token(&[2; 32]).unwrap(), None, "чужой токен");
    }

    #[test]
    fn touch_updates_last_used_and_revocation_removes_the_session() {
        let store = SqliteStore::open_in_memory().unwrap();
        let anna = user("anna");
        store.create_account(&anna, 0).unwrap();
        let token_hash = [1u8; 32];
        store.create_session(&session(&anna, token_hash)).unwrap();
        store.touch_session(&token_hash, 200).unwrap();
        assert_eq!(store.session_by_token(&token_hash).unwrap().unwrap().1, 200);
        store.revoke_session(&token_hash).unwrap();
        assert_eq!(store.session_by_token(&token_hash).unwrap(), None, "сессия отозвана");
    }

    #[test]
    fn revoking_account_sessions_removes_all_of_them() {
        let store = SqliteStore::open_in_memory().unwrap();
        let anna = user("anna");
        store.create_account(&anna, 0).unwrap();
        for byte in 1..=3u8 {
            store.create_session(&session(&anna, [byte; 32])).unwrap();
        }
        store.revoke_account_sessions(&anna.id).unwrap();
        for byte in 1..=3u8 {
            assert_eq!(store.session_by_token(&[byte; 32]).unwrap(), None);
        }
    }

    #[test]
    fn session_of_missing_account_is_refused() {
        let store = SqliteStore::open_in_memory().unwrap();
        let ghost = user("ghost");
        let orphan = session(&ghost, [9; 32]);
        assert!(store.create_session(&orphan).is_err(), "нет учётки — нет сессии");
    }
}
