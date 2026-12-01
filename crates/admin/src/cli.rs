//! Разбор команд `kiotalk-admin` и диспетчер.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use kiotalk_link_service::store::StoredAccount;

use crate::error::AdminError;
use crate::local;

/// Аргументы `kiotalk-admin`.
#[derive(Parser)]
pub struct Cli {
    #[command(subcommand)]
    pub command: CliCommand,
}

/// Команды инструмента (спека У3, раздел 6).
#[derive(Subcommand)]
pub enum CliCommand {
    /// Создать администратора у базы (сервис может не работать)
    CreateAdmin(LocalCreate),
    /// Сбросить пароль логина у базы и отозвать его сессии
    ResetPassword(LocalReset),
    // Команды API-режима — задачи 8–10 плана У3.
}

/// Аргументы `create-admin`.
#[derive(Args)]
pub struct LocalCreate {
    /// Путь к файлу базы
    #[arg(long)]
    pub db: PathBuf,
    /// Логин нового администратора
    #[arg(long)]
    pub login: String,
    /// Отображаемое имя (по умолчанию — логин)
    #[arg(long)]
    pub name: Option<String>,
    /// Пароль (иначе переменная `KIOTALK_ADMIN_PASSWORD` или скрытый ввод)
    #[arg(long)]
    pub password: Option<String>,
    /// Машинный вывод (JSON)
    #[arg(long)]
    pub json: bool,
}

/// Аргументы `reset-password`.
#[derive(Args)]
pub struct LocalReset {
    /// Путь к файлу базы
    #[arg(long)]
    pub db: PathBuf,
    /// Чей пароль сбросить
    #[arg(long)]
    pub login: String,
    /// Новый пароль (иначе переменная `KIOTALK_ADMIN_PASSWORD` или скрытый ввод)
    #[arg(long)]
    pub password: Option<String>,
    /// Машинный вывод (JSON)
    #[arg(long)]
    pub json: bool,
}

/// Вид учётки для машинного вывода — без хеша пароля.
fn account_json(account: &StoredAccount) -> String {
    serde_json::json!({
        "id": account.id,
        "username": account.username,
        "display_name": account.display_name,
        "is_admin": account.is_admin,
    })
    .to_string()
}

/// Строка результата: машинный JSON или человекочитаемый текст.
fn output(json: bool, account: &StoredAccount, human: &str) -> String {
    if json {
        account_json(account)
    } else {
        format!("{human}: {}", account.username)
    }
}

/// Выполнить команду; строка — что печатать, `None` — тишина.
///
/// # Errors
///
/// Операция не принята: отказ валидации, занятый логин, ошибка базы.
pub fn execute(cli: &Cli) -> Result<Option<String>, AdminError> {
    match &cli.command {
        CliCommand::CreateAdmin(args) => {
            let account = local::create_admin(&args.db, &args.login, args.name.as_deref(), args.password.as_deref())?;
            Ok(Some(output(args.json, &account, "Администратор создан")))
        }
        CliCommand::ResetPassword(args) => {
            let account = local::reset_password(&args.db, &args.login, args.password.as_deref())?;
            Ok(Some(output(args.json, &account, "Пароль изменён")))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use kiotalk_link_service::auth::{hash_password, verify_password};
    use kiotalk_link_service::ident::{random_account_id, random_session_token};
    use kiotalk_link_service::sqlite::SqliteStore;
    use kiotalk_link_service::store::{Store, StoredAccount, StoredSession, now_unix, session_token_hash};

    use crate::run;

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    /// Свой файл базы на тест: тесты идут параллельно.
    fn temp_path() -> PathBuf {
        let unique = format!(
            "kiotalk-admin-{}-{}.db",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        std::env::temp_dir().join(unique)
    }

    /// Windows может держать файл мгновение после закрытия соединения —
    /// удаление повторяется с паузой; остаток в temp не считается ошибкой.
    fn remove_file_wait(path: &Path) {
        for _ in 0..20 {
            if std::fs::remove_file(path).is_ok() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    fn run_args(args: &[&str]) -> i32 {
        let owned: Vec<String> = args.iter().copied().map(String::from).collect();
        run(&owned)
    }

    fn open(path: &Path) -> SqliteStore {
        SqliteStore::open(path).unwrap()
    }

    fn seeded_session(db: &Path) -> [u8; 32] {
        let store = open(db);
        let account = StoredAccount {
            id: random_account_id(),
            username: "boris".to_string(),
            display_name: "Борис".to_string(),
            password_hash: hash_password("старый-пароль").unwrap(),
            is_admin: false,
        };
        store.create_account(&account, now_unix()).unwrap();
        let session = StoredSession {
            token_hash: session_token_hash(&random_session_token()),
            account_id: account.id.clone(),
            created_at: now_unix(),
            last_used: now_unix(),
        };
        store.create_session(&session).unwrap();
        session.token_hash
    }

    #[test]
    fn create_admin_makes_an_admin_that_can_log_in() {
        let db = temp_path();
        let code = run_args(&[
            "create-admin",
            "--db",
            db.to_str().unwrap(),
            "--login",
            "Anna",
            "--password",
            "parol-12345",
        ]);
        assert_eq!(code, 0);
        let store = open(&db);
        let account = store.account_by_username("anna").unwrap().unwrap();
        assert!(account.is_admin);
        assert_eq!(account.display_name, "Anna");
        assert!(verify_password(&account.password_hash, "parol-12345"));
        remove_file_wait(&db);
    }

    #[test]
    fn create_admin_reads_the_password_from_the_environment() {
        let db = temp_path();
        // SAFETY: nextest запускает каждый тест в своём процессе; других
        // потоков, читающих окружение параллельно с этой записью, нет.
        unsafe { std::env::set_var("KIOTALK_ADMIN_PASSWORD", "parol-12345") };
        let code = run_args(&["create-admin", "--db", db.to_str().unwrap(), "--login", "boris"]);
        assert_eq!(code, 0);
        let store = open(&db);
        let account = store.account_by_username("boris").unwrap().unwrap();
        assert!(verify_password(&account.password_hash, "parol-12345"));
        remove_file_wait(&db);
    }

    #[test]
    fn create_admin_refuses_an_occupied_login() {
        let db = temp_path();
        let arguments = ["create-admin", "--db", db.to_str().unwrap()];
        let first = run_args(&[
            arguments[0],
            arguments[1],
            arguments[2],
            "--login",
            "anna",
            "--password",
            "parol-12345",
        ]);
        assert_eq!(first, 0);
        let second = run_args(&[
            arguments[0],
            arguments[1],
            arguments[2],
            "--login",
            "anna",
            "--password",
            "другой-пароль",
        ]);
        assert_eq!(second, 1);
        remove_file_wait(&db);
    }

    #[test]
    fn create_admin_refuses_invalid_input() {
        let db = temp_path();
        // Кириллица в логине — вне допустимого набора.
        let bad_login = run_args(&[
            "create-admin",
            "--db",
            db.to_str().unwrap(),
            "--login",
            "анна",
            "--password",
            "parol-12345",
        ]);
        assert_eq!(bad_login, 1);
        // Слишком короткий пароль.
        let short_password = run_args(&[
            "create-admin",
            "--db",
            db.to_str().unwrap(),
            "--login",
            "anna",
            "--password",
            "коро",
        ]);
        assert_eq!(short_password, 1);
        // Отказ случился до открытия базы — файла нет.
        assert!(!db.exists());
    }

    #[test]
    fn reset_password_replaces_the_hash_and_revokes_sessions() {
        let db = temp_path();
        let token_hash = seeded_session(&db);
        let code = run_args(&[
            "reset-password",
            "--db",
            db.to_str().unwrap(),
            "--login",
            "boris",
            "--password",
            "новый-пароль-123",
        ]);
        assert_eq!(code, 0);
        let store = open(&db);
        // Сессия, посаженная до сброса, отозвана.
        assert!(store.session_by_token(&token_hash).unwrap().is_none());
        let updated = store.account_by_username("boris").unwrap().unwrap();
        assert!(verify_password(&updated.password_hash, "новый-пароль-123"));
        assert!(!verify_password(&updated.password_hash, "старый-пароль"));
        remove_file_wait(&db);
    }

    #[test]
    fn reset_password_refuses_an_unknown_login() {
        let db = temp_path();
        let code = run_args(&[
            "reset-password",
            "--db",
            db.to_str().unwrap(),
            "--login",
            "ghost",
            "--password",
            "parol-12345",
        ]);
        assert_eq!(code, 1);
        remove_file_wait(&db);
    }
}
