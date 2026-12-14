//! `SQLite` — единственная реализация `Store`. Обычный SQL без особенностей `SQLite`,
//! В старых таблицах время в секундах Unix, в новых полях с суффиксом _ms — в миллисекундах.

use std::{
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError},
};

use rusqlite::{Connection, OptionalExtension, params};

use crate::store::{Store, StoreError, StoredAccount, StoredMember, StoredRoom, StoredServer, StoredSession};

/// Версия схемы в `PRAGMA user_version`: проверяется при старте.
const SCHEMA_VERSION: i64 = 5;
const MEETINGS_SCHEMA: &str = include_str!("sqlite/meetings.sql");

pub mod backup;
mod devices;
mod history;
mod inputs;
mod jobs;
mod meetings;
mod presence;
mod workers;

/// Серверы и комнаты: единственный блок — свежая база. У `servers`
/// нет внешнего ключа на учётки: ссылочную целостность состава держит `members`.
const SERVERS_SCHEMA: &str = "
    CREATE TABLE servers (
        id                 TEXT PRIMARY KEY,
        name               TEXT NOT NULL,
        key                BLOB NOT NULL,
        creator_account_id TEXT,
        created_at         INTEGER NOT NULL
    );
    CREATE TABLE rooms (
        server_id TEXT NOT NULL,
        id        TEXT NOT NULL,
        name      TEXT NOT NULL,
        PRIMARY KEY (server_id, id)
    );
";

/// Учётные записи и сессии: один блок на свежую базу и доработку базы версии 1 —
/// без дублирования SQL, дрейф невозможен.
const ACCOUNTS_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS accounts (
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
    );
";

/// Состав участников: пара «сервер ↔ учётка» уникальна. Один и тот же блок идёт
/// и на свежую базу, и в миграцию 2→3 — дрейф SQL невозможен.
const MEMBERS_SCHEMA: &str = "
    CREATE TABLE members (
        server_id  TEXT NOT NULL REFERENCES servers(id)  ON DELETE CASCADE,
        account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (server_id, account_id)
    );
";

#[derive(Debug)]
pub struct SqliteStore(Mutex<Connection>);

impl SqliteStore {
    /// Открывает файл `path`; схема создаётся при первом старте.
    ///
    /// # Errors
    ///
    /// Возвращает ошибку `SQLite`, если файл базы не открылся, схема не создаётся
    /// или версия схемы в базе новее, чем знает сервис.
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        Self::connect(Connection::open(path)?)
    }

    /// База в памяти — для тестов.
    ///
    /// # Errors
    ///
    /// Возвращает ошибку `SQLite`, если базу в памяти не удалось создать или
    /// инициализировать схемой.
    pub fn open_in_memory() -> rusqlite::Result<Self> {
        Self::connect(Connection::open_in_memory()?)
    }

    /// Журнал и синхронизация — по умолчанию `SQLite`: один файл и полная синхронизация,
    /// сбои переживает из коробки.
    fn connect(mut conn: Connection) -> rusqlite::Result<Self> {
        // Внешние ключи — явное включение: не зависим от флагов сборки SQLite.
        conn.execute_batch("PRAGMA foreign_keys = ON")?;
        // CLI работает у базы параллельно с сервисом: короткое ожидание
        // снимает спорные блокировки (спека У3, раздел 3).
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // Читаем версию под блокировкой записи. При одновременном старте
        // CLI и службы миграцию выполнит только одно соединение.
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if !(0..=SCHEMA_VERSION).contains(&version) {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "схема базы версии {version}, а сервис знает до {SCHEMA_VERSION}: обновите сервис"
            )));
        }
        if version == 0 {
            tx.execute_batch(SERVERS_SCHEMA)?;
            tx.execute_batch(ACCOUNTS_SCHEMA)?;
            tx.execute_batch(MEMBERS_SCHEMA)?;
        } else if version < 3 {
            if version == 1 {
                tx.execute_batch(ACCOUNTS_SCHEMA)?;
                tx.pragma_update(None, "user_version", 2)?;
            }
            Self::migrate_2_to_3(&tx)?;
        }
        if version < 4 {
            tx.execute_batch(MEETINGS_SCHEMA)?;
            tx.pragma_update(None, "user_version", 4)?;
        }
        if version < 5 {
            // На стендах v4 набор дополнительных таблиц различался.
            // Достраиваем недостающее и обновляем представления один раз.
            tx.execute_batch(include_str!("sqlite/challenges.sql"))?;
            tx.execute_batch(include_str!("sqlite/presence.sql"))?;
            tx.execute_batch(include_str!("sqlite/registration.sql"))?;
            tx.execute_batch(include_str!("sqlite/workers.sql"))?;
            tx.execute_batch(include_str!("sqlite/inputs.sql"))?;
            tx.execute_batch(include_str!("sqlite/history.sql"))?;
            tx.execute_batch(include_str!("sqlite/originals.sql"))?;
            tx.execute_batch(include_str!("sqlite/jobs.sql"))?;
            tx.pragma_update(None, "user_version", 5)?;
        }
        tx.commit()?;
        Ok(Self(Mutex::new(conn)))
    }

    /// Переход 2→3: `servers` пересоздаётся без `link_hash` и с `creator_account_id`,
    /// заводится состав. Пересоздание, а не `DROP COLUMN`: у `link_hash` было
    /// ограничение `UNIQUE`, то есть неявный автоиндекс `sqlite_autoindex` — `SQLite`
    /// отказывается удалять индексированные колонки независимо от версии.
    /// Учётные записи к этому моменту уже есть: внешние ключи состава выполнятся.
    fn migrate_2_to_3(conn: &Connection) -> rusqlite::Result<()> {
        conn.execute_batch(&format!(
            "CREATE TABLE servers_new (
                 id                 TEXT PRIMARY KEY,
                 name               TEXT NOT NULL,
                 key                BLOB NOT NULL,
                 creator_account_id TEXT,
                 created_at         INTEGER NOT NULL
             );
             INSERT INTO servers_new (id, name, key, creator_account_id, created_at)
                 SELECT id, name, key, NULL, created_at FROM servers;
             DROP TABLE servers;
             ALTER TABLE servers_new RENAME TO servers;
             {MEMBERS_SCHEMA}
             PRAGMA user_version = 3;"
        ))
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn error(error: impl std::fmt::Display) -> StoreError {
    StoreError::Storage(error.to_string())
}

/// Комнаты сервера в порядке их идентификаторов.
fn rooms_of(conn: &Connection, server_id: &str) -> Result<Vec<StoredRoom>, StoreError> {
    let mut statement = conn
        .prepare("SELECT id, name FROM rooms WHERE server_id = ?1 ORDER BY id")
        .map_err(error)?;
    statement
        .query_map(params![server_id], |row| {
            Ok(StoredRoom {
                id: row.get(0)?,
                name: row.get(1)?,
            })
        })
        .map_err(error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(error)
}

/// Ключ сервера из `BLOB`: длина проверяется при чтении, не при хранении.
fn server_key(id: &str, key: Vec<u8>) -> Result<[u8; 32], StoreError> {
    key.try_into()
        .map_err(|_| StoreError::Storage(format!("ключ сервера {id} не из 32 байтов")))
}

impl Store for SqliteStore {
    fn server_by_id(&self, id: &str) -> Result<Option<StoredServer>, StoreError> {
        let conn = self.lock();
        let found = conn
            .query_row("SELECT name, key FROM servers WHERE id = ?1", params![id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
            })
            .optional()
            .map_err(error)?;
        let Some((name, key)) = found else {
            return Ok(None);
        };
        let rooms = rooms_of(&conn, id)?;
        Ok(Some(StoredServer {
            id: id.to_string(),
            name,
            key: server_key(id, key)?,
            rooms,
        }))
    }

    #[expect(clippy::cast_possible_wrap, reason = "unix-секунды укладываются в i64 до 2262 года")]
    fn create_server(
        &self,
        server: &StoredServer,
        creator_account_id: &str,
        created_at: u64,
    ) -> Result<(), StoreError> {
        let mut conn = self.lock();
        let transaction = conn.transaction().map_err(error)?;
        let result = (|| {
            transaction
                .execute(
                    "INSERT INTO servers (id, name, key, creator_account_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        server.id,
                        server.name,
                        server.key.as_slice(),
                        creator_account_id,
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
            transaction
                .execute(
                    "INSERT INTO members (server_id, account_id, created_at) VALUES (?1, ?2, ?3)",
                    params![server.id, creator_account_id, created_at as i64],
                )
                .map_err(error)?;
            Ok(())
        })();
        // Провал любой вставки откатывает всё: и сервер, и комнаты, и состав.
        match result {
            Ok(()) => transaction.commit().map_err(error),
            Err(rollback) => {
                transaction.rollback().map_err(error)?;
                Err(rollback)
            }
        }
    }

    fn my_servers(&self, account_id: &str) -> Result<Vec<StoredServer>, StoreError> {
        let conn = self.lock();
        let mut statement = conn
            .prepare(
                "SELECT s.id, s.name, s.key FROM servers s \
                 JOIN members m ON m.server_id = s.id \
                 WHERE m.account_id = ?1 ORDER BY s.id",
            )
            .map_err(error)?;
        let rows = statement
            .query_map(params![account_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            })
            .map_err(error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(error)?;
        let mut servers = Vec::with_capacity(rows.len());
        for (id, name, key) in rows {
            let rooms = rooms_of(&conn, &id)?;
            servers.push(StoredServer {
                id: id.clone(),
                name,
                key: server_key(&id, key)?,
                rooms,
            });
        }
        Ok(servers)
    }

    fn accounts(&self) -> Result<Vec<StoredAccount>, StoreError> {
        let conn = self.lock();
        let mut statement = conn
            .prepare("SELECT id, username, display_name, password_hash, is_admin FROM accounts ORDER BY username")
            .map_err(error)?;
        statement
            .query_map([], |row| {
                Ok(StoredAccount {
                    id: row.get(0)?,
                    username: row.get(1)?,
                    display_name: row.get(2)?,
                    password_hash: row.get(3)?,
                    is_admin: row.get::<_, i64>(4)? != 0,
                })
            })
            .map_err(error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(error)
    }

    fn servers(&self) -> Result<Vec<StoredServer>, StoreError> {
        let conn = self.lock();
        let mut statement = conn
            .prepare("SELECT id, name, key FROM servers ORDER BY id")
            .map_err(error)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            })
            .map_err(error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(error)?;
        let mut servers = Vec::with_capacity(rows.len());
        for (id, name, key) in rows {
            let rooms = rooms_of(&conn, &id)?;
            servers.push(StoredServer {
                id: id.clone(),
                name,
                key: server_key(&id, key)?,
                rooms,
            });
        }
        Ok(servers)
    }

    fn members_of(&self, server_id: &str) -> Result<Vec<StoredMember>, StoreError> {
        let conn = self.lock();
        let mut statement = conn
            .prepare(
                "SELECT m.account_id, a.username, a.display_name, a.is_admin \
                 FROM members m JOIN accounts a ON a.id = m.account_id \
                 WHERE m.server_id = ?1 ORDER BY m.created_at, m.account_id",
            )
            .map_err(error)?;
        statement
            .query_map(params![server_id], |row| {
                Ok(StoredMember {
                    account_id: row.get(0)?,
                    username: row.get(1)?,
                    display_name: row.get(2)?,
                    is_admin: row.get::<_, i64>(3)? != 0,
                })
            })
            .map_err(error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(error)
    }

    #[expect(clippy::cast_possible_wrap, reason = "unix-секунды укладываются в i64 до 2262 года")]
    fn add_member(&self, server_id: &str, account_id: &str, created_at: u64) -> Result<(), StoreError> {
        let conn = self.lock();
        match conn.execute(
            "INSERT INTO members (server_id, account_id, created_at) VALUES (?1, ?2, ?3)",
            params![server_id, account_id, created_at as i64],
        ) {
            Ok(_) => Ok(()),
            Err(rusqlite::Error::SqliteFailure(failure, details))
                if failure.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                // Нарушения ограничений различаются расширенным кодом (OW-17a):
                // 1555 и 2067 — уникальность пары «сервер ↔ учётка» (она живёт в
                // PRIMARY KEY, SQLite даёт 1555, а не 2067), 787 — внешний ключ,
                // несуществующая учётка или сервер — не «уже в составе».
                let details = details.unwrap_or_else(|| "без сообщения от SQLite".to_string());
                match failure.extended_code {
                    rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY | rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE => {
                        Err(StoreError::AlreadyMember)
                    }
                    rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY => Err(StoreError::Storage(format!(
                        "участника или сервера не существует: {details}"
                    ))),
                    _ => Err(StoreError::Storage(format!("нарушение ограничений базы: {details}"))),
                }
            }
            Err(other) => Err(error(other)),
        }
    }

    fn remove_member(&self, server_id: &str, account_id: &str) -> Result<bool, StoreError> {
        let mut db = self.lock();
        let conn = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(error)?;
        let removed = conn
            .execute(
                "DELETE FROM members WHERE server_id = ?1 AND account_id = ?2",
                params![server_id, account_id],
            )
            .map_err(error)?;
        if removed == 1 {
            workers::remove_member(
                &conn,
                server_id,
                account_id,
                i64::try_from(crate::store::now_ms()).unwrap_or(i64::MAX),
            )
            .map_err(error)?;
        }
        conn.commit().map_err(error)?;
        Ok(removed == 1)
    }

    fn is_member(&self, server_id: &str, account_id: &str) -> Result<bool, StoreError> {
        let conn = self.lock();
        let found: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM members WHERE server_id = ?1 AND account_id = ?2 LIMIT 1",
                params![server_id, account_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(error)?;
        Ok(found.is_some())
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
            return Err(StoreError::Storage(format!("учётной записи {account_id} нет")));
        }
        Ok(())
    }

    fn update_display_name(&self, account_id: &str, display_name: &str) -> Result<(), StoreError> {
        let conn = self.lock();
        let updated = conn
            .execute(
                "UPDATE accounts SET display_name = ?2 WHERE id = ?1",
                params![account_id, display_name],
            )
            .map_err(error)?;
        if updated == 0 {
            return Err(StoreError::Storage(format!("учётной записи {account_id} нет")));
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

/// Тестовый зонд: колонки базы, которых нет в `Store`.
#[cfg(test)]
impl SqliteStore {
    pub(crate) fn test_connection(&self) -> MutexGuard<'_, Connection> {
        self.lock()
    }

    /// Прямой зонд колонки `creator_account_id`: база в памяти заново не открывается,
    /// тестам остаётся коннекшн самого хранилища.
    ///
    /// # Errors
    ///
    /// Возвращает ошибку `SQLite`, если запрос не выполнился.
    pub fn creator_account_id_of(&self, server_id: &str) -> rusqlite::Result<Option<String>> {
        self.lock()
            .query_row(
                "SELECT creator_account_id FROM servers WHERE id = ?1",
                params![server_id],
                |row| row.get(0),
            )
            .optional()
    }
}

#[cfg(test)]
mod migration_tests;

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use super::*;
    use crate::store::{DEFAULT_ROOM_ID, DEFAULT_ROOM_NAME};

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
    fn schema_is_created_on_first_start_and_survives_reopen() {
        let path = temp_path();
        let anna = user("anna");
        {
            let store = SqliteStore::open(&path).unwrap();
            store.create_account(&anna, 0).unwrap();
            store
                .create_server(&server("Ab3xYzQwEr12", "Штаб"), &anna.id, 0)
                .unwrap();
        }
        // Свежая база сразу схемы v5.
        {
            let probe = Connection::open(&path).unwrap();
            let version: i64 = probe.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
            assert_eq!(version, SCHEMA_VERSION, "свежая база — схема v5");
        }
        let reopened = SqliteStore::open(&path).unwrap();
        assert_eq!(
            reopened.server_by_id("Ab3xYzQwEr12").unwrap().unwrap().name,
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
            conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1).unwrap();
        }
        let error = SqliteStore::open(&path).unwrap_err();
        assert!(
            error.to_string().contains(&format!("версии {}", SCHEMA_VERSION + 1)),
            "{error}"
        );
        let db = Connection::open(&path).unwrap();
        assert_eq!(
            db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(),
            SCHEMA_VERSION + 1
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        drop(db);
        remove_file_wait(&path);
    }

    /// Сеет таблицы серверов версии 2: у `servers` был `link_hash`, у `rooms` — составной ключ.
    fn seed_servers_with_link_hash(conn: &Connection) {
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
        conn.execute(
            "INSERT INTO rooms (server_id, id, name) VALUES ('srv', 'default', 'Default')",
            [],
        )
        .unwrap();
    }

    #[test]
    fn version_2_database_gains_members_and_loses_link_hash() {
        let path = temp_path();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("PRAGMA user_version = 2").unwrap();
            seed_servers_with_link_hash(&conn);
            // Учётки и сессии в базе версии 2 уже есть (шаг У1).
            conn.execute_batch(ACCOUNTS_SCHEMA).unwrap();
        }
        let store = SqliteStore::open(&path).unwrap();
        // После шага 2→3 колонки пересозданы: `link_hash` исчезла, `creator_account_id` появилась.
        let probe = Connection::open(&path).unwrap();
        let version: i64 = probe.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let columns: Vec<String> = probe
            .prepare("PRAGMA table_info(servers)")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(!columns.iter().any(|name| name == "link_hash"), "{columns:?}");
        assert!(columns.iter().any(|name| name == "creator_account_id"), "{columns:?}");
        // У старых серверов создатель пуст: миграция сознательно не восстанавливает связь.
        let creator: Option<String> = probe
            .query_row("SELECT creator_account_id FROM servers WHERE id = 'srv'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(creator, None, "у старого сервера создатель не заполнен");
        assert_eq!(
            probe
                .query_row("SELECT COUNT(*) FROM members", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0,
            "состав пуст: участники заводятся через новое API"
        );
        drop(probe);
        // Сеянный сервер найден по идентификатору, с комнатами.
        let stored = store.server_by_id("srv").unwrap().unwrap();
        assert_eq!(stored.name, "Штаб");
        assert_eq!(stored.rooms.len(), 1);
        assert_eq!(stored.rooms[0].id, "default");
        // Учётки и сессии работают после миграции.
        let anna = user("anna");
        store.create_account(&anna, 0).unwrap();
        assert!(store.account_by_username("anna").unwrap().is_some());
        store.create_session(&session(&anna, [1; 32])).unwrap();
        assert!(store.session_by_token(&[1; 32]).unwrap().is_some());
        drop(store);
        remove_file_wait(&path);
    }

    #[test]
    fn version_1_database_runs_the_whole_chain_to_the_roster() {
        let path = temp_path();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("PRAGMA user_version = 1").unwrap();
            seed_servers_with_link_hash(&conn);
        }
        let store = SqliteStore::open(&path).unwrap();
        // Вся цепочка 1→2→3: учётки заводятся, сервер цел, состав существует.
        store.create_account(&user("anna"), 0).unwrap();
        assert!(store.account_by_username("anna").unwrap().is_some());
        assert_eq!(store.server_by_id("srv").unwrap().unwrap().name, "Штаб");
        let probe = Connection::open(&path).unwrap();
        let version: i64 = probe.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
        assert_eq!(version, SCHEMA_VERSION, "цепочка миграций довела базу до v5");
        assert_eq!(
            probe
                .query_row("SELECT COUNT(*) FROM members", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
        drop(probe);
        drop(store);
        remove_file_wait(&path);
    }

    /// Учётка для сеяния: идентификатор выводится из номера, чтобы в одном
    /// хранилище жили несколько участников.
    fn user_with_id(username: &str, number: u16) -> StoredAccount {
        StoredAccount {
            id: format!("019543c0-0000-7000-8000-{number:012}"),
            username: username.to_string(),
            display_name: "Анна".to_string(),
            password_hash: "$argon2id$placeholder".to_string(),
            is_admin: false,
        }
    }

    fn user(username: &str) -> StoredAccount {
        user_with_id(username, 1)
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
    fn update_display_name_changes_only_the_name() {
        let store = SqliteStore::open_in_memory().unwrap();
        let mut admin = user("root");
        admin.is_admin = true;
        store.create_account(&admin, 0).unwrap();
        store
            .create_server(&server("Ab3xYzQwEr12", "Штаб"), &admin.id, 0)
            .unwrap();
        store.update_display_name(&admin.id, "Корень").unwrap();
        let found = store.account_by_username("root").unwrap().unwrap();
        assert_eq!(found.display_name, "Корень");
        assert_eq!(found.password_hash, admin.password_hash, "пароль не тронут");
        assert!(found.is_admin, "флаг администратора пережил смену имени");
        // Состав не тронут, а список участников показывает уже новое имя.
        let members = store.members_of("Ab3xYzQwEr12").unwrap();
        assert_eq!(members.len(), 1, "состав пережил смену имени");
        assert_eq!(members[0].display_name, "Корень", "состав показывает новое имя");
    }

    #[test]
    fn display_name_of_a_missing_account_is_refused() {
        let store = SqliteStore::open_in_memory().unwrap();
        let ghost = "019543c0-0000-7000-8000-000000000099";
        assert!(
            matches!(
                store.update_display_name(ghost, "Призрак").unwrap_err(),
                StoreError::Storage(_)
            ),
            "нет учётки — имя менять некому"
        );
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
    fn creation_writes_server_room_and_creator_member_in_one_operation() {
        let store = SqliteStore::open_in_memory().unwrap();
        let anna = user("anna");
        store.create_account(&anna, 0).unwrap();
        store
            .create_server(&server("Ab3xYzQwEr12", "Штаб"), &anna.id, 1_700_000_000)
            .unwrap();
        let stored = store.server_by_id("Ab3xYzQwEr12").unwrap().unwrap();
        assert_eq!(stored.name, "Штаб");
        assert_eq!(
            (stored.rooms[0].id.as_str(), stored.rooms[0].name.as_str()),
            (DEFAULT_ROOM_ID, DEFAULT_ROOM_NAME)
        );
        let members = store.members_of("Ab3xYzQwEr12").unwrap();
        assert_eq!(members.len(), 1, "создатель попал в состав при создании");
        assert_eq!(members[0].account_id, anna.id);
        // Тот же идентификатор снова: операция целиком откатывается — комната не создана.
        let mut clashing = server("Ab3xYzQwEr12", "Другой");
        clashing.rooms.push(StoredRoom {
            id: "extra".to_string(),
            name: "Лишняя".to_string(),
        });
        assert!(store.create_server(&clashing, &anna.id, 0).is_err());
        let after = store.server_by_id("Ab3xYzQwEr12").unwrap().unwrap();
        assert_eq!(after.name, "Штаб", "сервер не перезаписан");
        assert_eq!(after.rooms.len(), 1, "лишняя комната не попала в базу");
    }

    #[test]
    fn duplicate_membership_is_refused() {
        let store = SqliteStore::open_in_memory().unwrap();
        let anna = user("anna");
        store.create_account(&anna, 0).unwrap();
        store
            .create_server(&server("Ab3xYzQwEr12", "Штаб"), &anna.id, 0)
            .unwrap();
        let peter = user_with_id("peter", 2);
        store.create_account(&peter, 0).unwrap();
        store.add_member("Ab3xYzQwEr12", &peter.id, 0).unwrap();
        assert!(
            store.add_member("Ab3xYzQwEr12", &peter.id, 0).is_err(),
            "второй add_member той же пары — ошибка"
        );
    }

    #[test]
    fn adding_the_same_member_twice_reports_already_member() {
        let store = SqliteStore::open_in_memory().unwrap();
        let anna = user("anna");
        store.create_account(&anna, 0).unwrap();
        store
            .create_server(&server("Ab3xYzQwEr12", "Штаб"), &anna.id, 0)
            .unwrap();
        let peter = user_with_id("peter", 2);
        store.create_account(&peter, 0).unwrap();
        store.add_member("Ab3xYzQwEr12", &peter.id, 0).unwrap();
        assert!(
            matches!(
                store.add_member("Ab3xYzQwEr12", &peter.id, 0).unwrap_err(),
                StoreError::AlreadyMember
            ),
            "повторное добавление — «уже в составе», не общий сбой"
        );
    }

    #[test]
    fn adding_a_member_to_a_missing_server_reports_storage() {
        let store = SqliteStore::open_in_memory().unwrap();
        let anna = user("anna");
        store.create_account(&anna, 0).unwrap();
        // Внешний ключ на servers(id) при foreign_keys = ON: нарушение 787 —
        // не «уже в составе» (OW-17a, спека У3, раздел 4).
        assert!(matches!(
            store.add_member("нет-такого-сервера", &anna.id, 0).unwrap_err(),
            StoreError::Storage(_)
        ));
    }

    #[test]
    fn adding_a_missing_account_reports_storage() {
        let store = SqliteStore::open_in_memory().unwrap();
        let anna = user("anna");
        store.create_account(&anna, 0).unwrap();
        store
            .create_server(&server("Ab3xYzQwEr12", "Штаб"), &anna.id, 0)
            .unwrap();
        let ghost = "019543c0-0000-7000-8000-000000000099";
        assert!(matches!(
            store.add_member("Ab3xYzQwEr12", ghost, 0).unwrap_err(),
            StoreError::Storage(_)
        ));
    }

    #[test]
    fn membership_round_trip_add_find_remove() {
        let store = SqliteStore::open_in_memory().unwrap();
        let anna = user("anna");
        store.create_account(&anna, 0).unwrap();
        store
            .create_server(&server("Ab3xYzQwEr12", "Штаб"), &anna.id, 0)
            .unwrap();
        let peter = user_with_id("peter", 2);
        store.create_account(&peter, 0).unwrap();
        store.add_member("Ab3xYzQwEr12", &peter.id, 0).unwrap();
        assert!(store.is_member("Ab3xYzQwEr12", &peter.id).unwrap());
        let members = store.members_of("Ab3xYzQwEr12").unwrap();
        let peter_in_roster = members
            .iter()
            .find(|member| member.account_id == peter.id)
            .expect("peter в составе");
        assert_eq!(peter_in_roster.username, "peter");
        assert!(!peter_in_roster.is_admin);
        assert!(
            store.remove_member("Ab3xYzQwEr12", &peter.id).unwrap(),
            "первое убирание — удалён"
        );
        assert!(
            !store.remove_member("Ab3xYzQwEr12", &peter.id).unwrap(),
            "повторного участия нет"
        );
        assert!(!store.is_member("Ab3xYzQwEr12", &peter.id).unwrap());
    }

    #[test]
    fn my_servers_keeps_a_stable_order() {
        let store = SqliteStore::open_in_memory().unwrap();
        let anna = user("anna");
        store.create_account(&anna, 0).unwrap();
        // Создание в порядке «B», «A»: выдача — по servers.id, не по времени создания.
        store.create_server(&server("Bsrv", "Второй"), &anna.id, 0).unwrap();
        store.create_server(&server("Asrv", "Первый"), &anna.id, 0).unwrap();
        let servers = store.my_servers(&anna.id).unwrap();
        let ids: Vec<_> = servers.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["Asrv", "Bsrv"], "порядок по servers.id");
        // Чужой состав пуст.
        let peter = user_with_id("peter", 2);
        store.create_account(&peter, 0).unwrap();
        assert_eq!(store.my_servers(&peter.id).unwrap(), Vec::new(), "чужих серверов нет");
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
