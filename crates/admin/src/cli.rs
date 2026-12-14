//! Разбор команд `kiotalk-admin` и диспетчер.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use kiotalk_link_service::store::StoredAccount;

use crate::api::AdminApi;
use crate::error::AdminError;
use crate::local;
use crate::transport::Transport;

/// Аргументы `kiotalk-admin`.
#[derive(Parser)]
pub struct Cli {
    #[command(subcommand)]
    pub command: CliCommand,
}

/// Команды инструмента (спека У3, раздел 6).
#[derive(Subcommand)]
pub enum CliCommand {
    /// Создать и проверить копию базы без миграции и перезаписи файлов
    Backup {
        /// Исходная база
        #[arg(long)]
        db: PathBuf,
        /// Новый файл в закрытом каталоге
        #[arg(long)]
        output: PathBuf,
        /// Версия схемы и количество строк по таблицам в JSON
        #[arg(long)]
        json: bool,
    },
    /// Создать администратора у базы (сервис может не работать)
    CreateAdmin(LocalCreate),
    /// Сбросить пароль логина у базы и отозвать его сессии
    ResetPassword(LocalReset),
    /// Создать учётку участника по API
    CreateAccount(AccountCreate),
    /// Задать пароль учётке по API
    SetPassword(AccountPassword),
    /// Создать сервер по API
    CreateServer(ServerCreate),
    /// Добавить участника в состав сервера по API
    AddMember(MemberAdd),
    /// Убрать участника из состава сервера по API
    RemoveMember(MemberRemove),
    /// Список всех учёток по API
    ListAccounts(ApiArgs),
    /// Список всех серверов по API
    ListServers(ApiArgs),
    /// Состав сервера по API
    ListMembers(MemberList),
    /// Подтверждённые компьютеры участников и состояния назначений
    ListWorkers(MemberList),
    /// Предложить владельцу компьютера обрабатывать записи команды
    AssignWorker(WorkerArgs),
    /// Отозвать конкретное назначение и прекратить работу по нему
    RevokeWorker(WorkerArgs),
}

#[derive(Args)]
pub struct WorkerArgs {
    #[command(flatten)]
    pub api: ApiArgs,
    #[arg(long, allow_hyphen_values = true)]
    pub server: String,
    /// Идентификатор учётной записи из list-workers
    #[arg(long)]
    pub account: String,
    /// Идентификатор компьютера из list-workers
    #[arg(long)]
    pub device: String,
    /// Номер назначения из list-workers, для нового компьютера 0
    #[arg(long)]
    pub generation: u32,
}

impl WorkerArgs {
    fn apply(&self, api: &mut AdminApi, enable: bool) -> Result<Option<String>, AdminError> {
        let changed = api.set_worker(&self.server, &self.account, &self.device, self.generation, enable)?;
        Ok(Some(text(self.api.json, &changed, worker_line(&changed))))
    }
}

fn worker_line(value: &serde_json::Value) -> String {
    let status = match value["status"].as_str() {
        Some("active") => "разрешено",
        Some("paused") => "на паузе",
        Some("pending") => "ждём согласия",
        Some("unassigned") => "не назначен",
        _ => "?",
    };
    format!(
        "{} · {} · {} · №{} · {status}",
        value["username"].as_str().unwrap_or("?"),
        value["account_id"].as_str().unwrap_or("?"),
        value["device_id"].as_str().unwrap_or("?"),
        value["generation"]
    )
}

/// Общие флаги работы по API.
#[derive(Args)]
pub struct ApiArgs {
    /// Адрес сервиса, например `https://talk.example`
    #[arg(long)]
    pub url: String,
    /// Логин администратора
    #[arg(long)]
    pub login: String,
    /// Пароль администратора: флаг, затем `KIOTALK_ADMIN_PASSWORD`, затем скрытый ввод
    #[arg(long)]
    pub admin_password: Option<String>,
    /// Машинный вывод (JSON)
    #[arg(long)]
    pub json: bool,
}

/// Аргументы `create-account`.
#[derive(Args)]
pub struct AccountCreate {
    #[command(flatten)]
    pub api: ApiArgs,
    /// Логин новой учётки
    #[arg(long)]
    pub username: String,
    /// Отображаемое имя
    #[arg(long)]
    pub name: String,
    /// Пароль учётки
    #[arg(long)]
    pub password: String,
}

/// Аргументы `set-password`.
#[derive(Args)]
pub struct AccountPassword {
    #[command(flatten)]
    pub api: ApiArgs,
    /// Логин учётки
    #[arg(long)]
    pub username: String,
    /// Новый пароль учётки
    #[arg(long)]
    pub password: String,
}

/// Аргументы `create-server`.
#[derive(Args)]
pub struct ServerCreate {
    #[command(flatten)]
    pub api: ApiArgs,
    /// Название сервера
    #[arg(long)]
    pub name: String,
}

/// Аргументы `add-member`.
#[derive(Args)]
pub struct MemberAdd {
    #[command(flatten)]
    pub api: ApiArgs,
    /// Идентификатор сервера
    #[arg(long, allow_hyphen_values = true)]
    pub server: String,
    /// Логин участника
    #[arg(long)]
    pub username: String,
}

/// Аргументы `remove-member`.
#[derive(Args)]
pub struct MemberRemove {
    #[command(flatten)]
    pub api: ApiArgs,
    /// Идентификатор сервера
    #[arg(long, allow_hyphen_values = true)]
    pub server: String,
    /// Логин участника
    #[arg(long)]
    pub username: String,
}

/// Аргументы `list-members`.
#[derive(Args)]
pub struct MemberList {
    #[command(flatten)]
    pub api: ApiArgs,
    /// Идентификатор сервера
    #[arg(long, allow_hyphen_values = true)]
    pub server: String,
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
    /// Пароль администратора (иначе переменная `KIOTALK_ADMIN_PASSWORD` или скрытый ввод)
    #[arg(long)]
    pub admin_password: Option<String>,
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

/// Строка результата API-команды: тело ответа как есть при `--json`,
/// иначе человекочитаемый текст.
fn text(json: bool, value: &serde_json::Value, human: String) -> String {
    if json { value.to_string() } else { human }
}

fn backup(db: &std::path::Path, output: &std::path::Path, json: bool) -> Result<Option<String>, AdminError> {
    let report = kiotalk_link_service::sqlite::backup::create(db, output)
        .map_err(|error| AdminError::Invalid(format!("Копия не создана. {error}")))?;
    let human = format!(
        "Копия проверена. Версия схемы {}. Таблиц {}. Всего строк {}.",
        report.version,
        report.rows.len(),
        report.rows.values().sum::<i64>()
    );
    Ok(Some(text(json, &serde_json::json!(report), human)))
}

/// Выполнить команду; строка — что печатать, `None` — тишина.
///
/// Локальные команды работают с базой напрямую; API-команды входят под
/// учёткой администратора через `remote` (боевой — сеть, тестовый — роутер).
///
/// # Errors
///
/// Операция не принята: отказ валидации, занятый логин, ошибка базы,
/// отказ сервиса или недоступная сеть.
pub fn dispatch(cli: &Cli, remote: &dyn Fn(&str) -> Box<dyn Transport>) -> Result<Option<String>, AdminError> {
    match &cli.command {
        CliCommand::Backup { db, output, json } => backup(db, output, *json),
        CliCommand::CreateAdmin(args) => {
            let account = local::create_admin(
                &args.db,
                &args.login,
                args.name.as_deref(),
                args.admin_password.as_deref(),
            )?;
            Ok(Some(output(args.json, &account, "Администратор создан")))
        }
        CliCommand::ResetPassword(args) => {
            let account = local::reset_password(&args.db, &args.login, args.password.as_deref())?;
            Ok(Some(output(args.json, &account, "Пароль изменён")))
        }
        CliCommand::CreateAccount(args) => with_session(&args.api, remote, |api| {
            let created = api.create_account(&args.username, &args.name, &args.password)?;
            let username = created["username"].as_str().unwrap_or("?");
            Ok(Some(text(
                args.api.json,
                &created,
                format!("Учётка создана: {username}"),
            )))
        }),
        CliCommand::SetPassword(args) => with_session(&args.api, remote, |api| {
            api.set_password(&args.username, &args.password)?;
            Ok(None)
        }),
        CliCommand::CreateServer(args) => with_session(&args.api, remote, |api| {
            let created = api.create_server(&args.name)?;
            let id = created["id"].as_str().unwrap_or("?");
            Ok(Some(text(args.api.json, &created, format!("Сервер создан: {id}"))))
        }),
        CliCommand::AddMember(args) => with_session(&args.api, remote, |api| {
            let added = api.add_member(&args.server, &args.username)?;
            let username = added["username"].as_str().unwrap_or(&args.username);
            Ok(Some(text(
                args.api.json,
                &added,
                format!("Участник добавлен: {username}"),
            )))
        }),
        CliCommand::RemoveMember(args) => with_session(&args.api, remote, |api| {
            api.remove_member(&args.server, &args.username)?;
            // Тела у ответа нет: при --json ничего не печатаем.
            if args.api.json {
                Ok(None)
            } else {
                Ok(Some(format!("Участник убран: {}", args.username)))
            }
        }),
        CliCommand::ListAccounts(args) => with_session(args, remote, |api| {
            let listed = api.list_accounts()?;
            Ok(Some(text_or_lines(args.json, &listed, &listed["accounts"], |entry| {
                format!(
                    "{} — {}{}",
                    entry["username"].as_str().unwrap_or("?"),
                    entry["display_name"].as_str().unwrap_or("?"),
                    administrator_mark(entry)
                )
            })))
        }),
        CliCommand::ListServers(args) => with_session(args, remote, |api| {
            let listed = api.list_servers()?;
            Ok(Some(text_or_lines(args.json, &listed, &listed["servers"], |entry| {
                format!(
                    "{} — {}",
                    entry["id"].as_str().unwrap_or("?"),
                    entry["name"].as_str().unwrap_or("?")
                )
            })))
        }),
        CliCommand::ListWorkers(args) => with_session(&args.api, remote, |api| {
            let list = api.list_workers(&args.server)?;
            Ok(Some(text_or_lines(args.api.json, &list, &list["items"], worker_line)))
        }),
        CliCommand::AssignWorker(args) | CliCommand::RevokeWorker(args) => with_session(&args.api, remote, |api| {
            args.apply(api, matches!(cli.command, CliCommand::AssignWorker(_)))
        }),
        CliCommand::ListMembers(args) => with_session(&args.api, remote, |api| {
            let listed = api.list_members(&args.server)?;
            Ok(Some(text_or_lines(
                args.api.json,
                &listed,
                &listed["members"],
                |entry| {
                    format!(
                        "{} — {}{}",
                        entry["username"].as_str().unwrap_or("?"),
                        entry["display_name"].as_str().unwrap_or("?"),
                        administrator_mark(entry)
                    )
                },
            )))
        }),
    }
}

/// Пометка администратора в человекочитаемом списке.
fn administrator_mark(entry: &serde_json::Value) -> &'static str {
    if entry["is_admin"].as_bool().unwrap_or(false) {
        " (администратор)"
    } else {
        ""
    }
}

/// Строка результата списка: тело как есть при `--json`, иначе по строке
/// на запись; пустой список — «Пусто».
fn text_or_lines(
    json: bool,
    answer: &serde_json::Value,
    entries: &serde_json::Value,
    render: impl Fn(&serde_json::Value) -> String,
) -> String {
    if json {
        return answer.to_string();
    }
    match entries.as_array() {
        Some(list) if !list.is_empty() => list.iter().map(render).collect::<Vec<_>>().join("\n"),
        _ => "Пусто".to_string(),
    }
}

/// Войти под администратором, выполнить операцию, выйти (выход — по
/// возможности: ошибка `logout` не проваливает команду).
fn with_session(
    args: &ApiArgs,
    remote: &dyn Fn(&str) -> Box<dyn Transport>,
    operation: impl FnOnce(&mut AdminApi) -> Result<Option<String>, AdminError>,
) -> Result<Option<String>, AdminError> {
    let password = local::resolve_password(args.admin_password.as_deref())?;
    let mut api = AdminApi::new(remote(&args.url));
    api.login(&args.login, &password)?;
    let outcome = operation(&mut api);
    api.logout();
    outcome
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use kiotalk_link_service::auth::{hash_password, verify_password};
    use kiotalk_link_service::ident::{random_account_id, random_id, random_session_token};
    use kiotalk_link_service::sqlite::SqliteStore;
    use kiotalk_link_service::store::{
        DEFAULT_ROOM_ID, DEFAULT_ROOM_NAME, Store, StoredAccount, StoredRoom, StoredServer, StoredSession, now_unix,
        session_token_hash,
    };

    use crate::cli::Cli;
    use crate::run;
    use clap::Parser as _;

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn base64url_server_id_can_start_with_a_hyphen() {
        for command in [
            "list-members",
            "add-member",
            "remove-member",
            "list-workers",
            "assign-worker",
            "revoke-worker",
        ] {
            let mut args = vec![
                "kiotalk-admin",
                command,
                "--url",
                "http://unused",
                "--login",
                "root",
                "--server",
                "-f0_Bar236H9",
            ];
            match command {
                "add-member" | "remove-member" => args.extend(["--username", "anna"]),
                "assign-worker" | "revoke-worker" => {
                    args.extend(["--account", "a", "--device", "pc", "--generation", "1"]);
                }
                _ => {}
            }
            Cli::try_parse_from(args).unwrap();
        }
    }

    /// Свой файл базы на тест: тесты идут параллельно. К pid и счётчику —
    /// наносекунды: pid в Windows переиспользуется, а файл от убитого процесса
    /// (отмена по fail-fast, сбой сборки) может остаться в temp — совпадение
    /// путей давало гонку «занятый логин» в полных прогонах (шаг У7).
    fn temp_path() -> PathBuf {
        let unique = format!(
            "kiotalk-admin-{}-{}-{}.db",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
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
    fn backup_preserves_the_seeded_account_and_never_overwrites_a_file() {
        let db = temp_path();
        let copy = temp_path();
        seeded_session(&db);
        let backup = || {
            run_args(&[
                "backup",
                "--db",
                db.to_str().unwrap(),
                "--output",
                copy.to_str().unwrap(),
                "--json",
            ])
        };
        assert_eq!(backup(), 0);
        assert_eq!(
            open(&copy).account_by_username("boris").unwrap().unwrap().display_name,
            "Борис"
        );
        std::fs::write(&copy, b"keep").unwrap();
        assert_eq!(backup(), 1);
        assert_eq!(std::fs::read(&copy).unwrap(), b"keep");
        remove_file_wait(&db);
        remove_file_wait(&copy);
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
            "--admin-password",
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
            "--admin-password",
            "parol-12345",
        ]);
        assert_eq!(first, 0);
        let second = run_args(&[
            arguments[0],
            arguments[1],
            arguments[2],
            "--login",
            "anna",
            "--admin-password",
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
            "--admin-password",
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
            "--admin-password",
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

    // --- API-режим: команды против настоящего роутера сервиса, без сети. ---

    use crate::testing::{ADMIN_ID, MEMBER_ID, PASSWORD, account, admin_api, test_service};
    use crate::transport::{RouterTransport, Transport};

    /// Прогон команды CLI против настоящего роутера сервиса: тот же разбор
    /// аргументов и тот же код выхода, что у боевого `run`, но транспорт —
    /// роутер, а не сеть.
    fn run_with_router(args: &[&str], app: &axum::Router) -> i32 {
        let owned = std::iter::once("kiotalk-admin".to_string()).chain(args.iter().copied().map(String::from));
        let cli = Cli::try_parse_from(owned).unwrap();
        let remote = |_: &str| Box::new(RouterTransport::new(app.clone())) as Box<dyn Transport>;
        crate::finish(super::dispatch(&cli, &remote))
    }

    #[test]
    fn create_account_makes_a_working_login() {
        let (app, store, root) = test_service();
        let code = run_with_router(
            &[
                "create-account",
                "--url",
                "http://unused",
                "--login",
                root,
                "--admin-password",
                PASSWORD,
                "--username",
                "boris",
                "--name",
                "Борис",
                "--password",
                "parol-12345",
            ],
            &app,
        );
        assert_eq!(code, 0);
        let created = store.account_by_username("boris").unwrap().unwrap();
        assert!(!created.is_admin);
        // Созданная учётка может войти в сервис.
        let mut probe = admin_api(&app);
        assert!(probe.login("boris", "parol-12345").is_ok());
    }

    #[test]
    fn set_password_replaces_the_password_and_revokes_sessions() {
        let (app, store, root) = test_service();
        let member = StoredAccount {
            id: MEMBER_ID.to_string(),
            username: "boris".to_string(),
            display_name: "Борис".to_string(),
            password_hash: hash_password("старый-пароль").unwrap(),
            is_admin: false,
        };
        store.create_account(&member, now_unix()).unwrap();
        let token = random_session_token();
        let session = StoredSession {
            token_hash: session_token_hash(&token),
            account_id: member.id.clone(),
            created_at: now_unix(),
            last_used: now_unix(),
        };
        store.create_session(&session).unwrap();

        let code = run_with_router(
            &[
                "set-password",
                "--url",
                "http://unused",
                "--login",
                root,
                "--admin-password",
                PASSWORD,
                "--username",
                "boris",
                "--password",
                "новый-пароль-123",
            ],
            &app,
        );
        assert_eq!(code, 0);
        // Сессия, посаженная до смены пароля, отозвана.
        assert!(store.session_by_token(&session.token_hash).unwrap().is_none());
        let updated = store.account_by_username("boris").unwrap().unwrap();
        assert!(verify_password(&updated.password_hash, "новый-пароль-123"));
        assert!(!verify_password(&updated.password_hash, "старый-пароль"));
    }

    #[test]
    fn set_password_for_an_unknown_account_exits_with_one() {
        let (app, _, root) = test_service();
        let code = run_with_router(
            &[
                "set-password",
                "--url",
                "http://unused",
                "--login",
                root,
                "--admin-password",
                PASSWORD,
                "--username",
                "ghost",
                "--password",
                "parol-12345",
            ],
            &app,
        );
        assert_eq!(code, 1);
    }

    /// Сервер в хранилище для сценариев состава; возвращает его идентификатор.
    fn seeded_server(store: &SqliteStore, creator: &str) -> String {
        let id = random_id();
        store
            .create_server(
                &StoredServer {
                    id: id.clone(),
                    name: "Ремонт".to_string(),
                    key: [7; 32],
                    rooms: vec![StoredRoom {
                        id: DEFAULT_ROOM_ID.to_string(),
                        name: DEFAULT_ROOM_NAME.to_string(),
                    }],
                },
                creator,
                now_unix(),
            )
            .unwrap();
        id
    }

    #[test]
    fn create_server_reports_the_new_server() {
        let (app, store, root) = test_service();
        let code = run_with_router(
            &[
                "create-server",
                "--url",
                "http://unused",
                "--login",
                root,
                "--admin-password",
                PASSWORD,
                "--name",
                "Ремонт",
            ],
            &app,
        );
        assert_eq!(code, 0);
        let server = store.my_servers(ADMIN_ID).unwrap().into_iter().next();
        assert_eq!(server.map(|created| created.name), Some("Ремонт".to_string()));
    }

    #[test]
    fn add_and_remove_member_round_trip() {
        let (app, store, root) = test_service();
        let server_id = seeded_server(&store, ADMIN_ID);
        store
            .create_account(&account(MEMBER_ID, "boris", false), now_unix())
            .unwrap();
        let common = [
            "http://unused",
            "--login",
            root,
            "--admin-password",
            PASSWORD,
            "--server",
            server_id.as_str(),
        ];
        let added = run_with_router(
            &[
                "add-member",
                "--url",
                common[0],
                common[1],
                common[2],
                common[3],
                common[4],
                common[5],
                common[6],
                "--username",
                "boris",
            ],
            &app,
        );
        assert_eq!(added, 0);
        assert!(store.is_member(&server_id, MEMBER_ID).unwrap());

        let removed = run_with_router(
            &[
                "remove-member",
                "--url",
                common[0],
                common[1],
                common[2],
                common[3],
                common[4],
                common[5],
                common[6],
                "--username",
                "boris",
            ],
            &app,
        );
        assert_eq!(removed, 0);
        assert!(!store.is_member(&server_id, MEMBER_ID).unwrap());
    }

    #[test]
    fn adding_the_same_member_twice_exits_with_one() {
        let (app, store, root) = test_service();
        let server_id = seeded_server(&store, ADMIN_ID);
        store
            .create_account(&account(MEMBER_ID, "boris", false), now_unix())
            .unwrap();
        let arguments = [
            "add-member",
            "--url",
            "http://unused",
            "--login",
            root,
            "--admin-password",
            PASSWORD,
            "--server",
            server_id.as_str(),
            "--username",
            "boris",
        ];
        let first = run_with_router(&arguments, &app);
        assert_eq!(first, 0);
        let second = run_with_router(&arguments, &app);
        assert_eq!(second, 1);
    }

    #[test]
    fn removing_absent_membership_exits_with_one() {
        let (app, store, root) = test_service();
        let server_id = seeded_server(&store, ADMIN_ID);
        store
            .create_account(&account(MEMBER_ID, "boris", false), now_unix())
            .unwrap();
        let code = run_with_router(
            &[
                "remove-member",
                "--url",
                "http://unused",
                "--login",
                root,
                "--admin-password",
                PASSWORD,
                "--server",
                server_id.as_str(),
                "--username",
                "boris",
            ],
            &app,
        );
        assert_eq!(code, 1);
    }

    /// Прогон команды CLI с возвратом напечатанного: списки проверяются по тексту.
    fn run_with_router_text(args: &[&str], app: &axum::Router) -> Option<String> {
        let owned = std::iter::once("kiotalk-admin".to_string()).chain(args.iter().copied().map(String::from));
        let cli = Cli::try_parse_from(owned).unwrap();
        let remote = |_: &str| Box::new(RouterTransport::new(app.clone())) as Box<dyn Transport>;
        super::dispatch(&cli, &remote).unwrap()
    }

    #[test]
    fn list_accounts_prints_every_account_in_order() {
        let (app, store, root) = test_service();
        store
            .create_account(&account(MEMBER_ID, "boris", false), now_unix())
            .unwrap();
        // Отдельный идентификатор: ADMIN_ID занят учёткой root.
        let anna_id = "019543c0-0000-7000-8000-000000000003";
        store
            .create_account(&account(anna_id, "anna", true), now_unix())
            .unwrap();
        let text = run_with_router_text(
            &[
                "list-accounts",
                "--url",
                "http://unused",
                "--login",
                root,
                "--admin-password",
                PASSWORD,
            ],
            &app,
        )
        .unwrap();
        // Логины по порядку (ORDER BY username): anna, boris, root.
        let positions: Vec<usize> = ["anna", "boris", "root"]
            .iter()
            .map(|login| text.find(login).unwrap())
            .collect();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        // Администратор помечен.
        assert!(text.contains("anna — Админ (администратор)"));

        let json_text = run_with_router_text(
            &[
                "list-accounts",
                "--url",
                "http://unused",
                "--login",
                root,
                "--admin-password",
                PASSWORD,
                "--json",
            ],
            &app,
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&json_text).unwrap();
        assert_eq!(value["accounts"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn list_servers_prints_every_server() {
        let (app, store, root) = test_service();
        let first = seeded_server(&store, ADMIN_ID);
        let second = seeded_server(&store, ADMIN_ID);
        let text = run_with_router_text(
            &[
                "list-servers",
                "--url",
                "http://unused",
                "--login",
                root,
                "--admin-password",
                PASSWORD,
            ],
            &app,
        )
        .unwrap();
        // Каждая запись — «идентификатор — имя».
        assert!(text.contains(&format!("{first} — Ремонт")));
        assert!(text.contains(&format!("{second} — Ремонт")));

        let json_text = run_with_router_text(
            &[
                "list-servers",
                "--url",
                "http://unused",
                "--login",
                root,
                "--admin-password",
                PASSWORD,
                "--json",
            ],
            &app,
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&json_text).unwrap();
        assert_eq!(value["servers"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn list_members_prints_the_roster() {
        let (app, store, root) = test_service();
        let server_id = seeded_server(&store, ADMIN_ID);
        store
            .create_account(&account(MEMBER_ID, "boris", false), now_unix())
            .unwrap();
        // Пустой состав (создателя убрали) — «Пусто».
        assert!(store.remove_member(&server_id, ADMIN_ID).unwrap());
        let empty = run_with_router_text(
            &[
                "list-members",
                "--url",
                "http://unused",
                "--login",
                root,
                "--admin-password",
                PASSWORD,
                "--server",
                server_id.as_str(),
            ],
            &app,
        )
        .unwrap();
        assert_eq!(empty, "Пусто");

        // После добавления состав виден.
        store.add_member(&server_id, MEMBER_ID, now_unix()).unwrap();
        let roster = run_with_router_text(
            &[
                "list-members",
                "--url",
                "http://unused",
                "--login",
                root,
                "--admin-password",
                PASSWORD,
                "--server",
                server_id.as_str(),
            ],
            &app,
        )
        .unwrap();
        assert!(roster.contains("boris — Анна"));

        let json_text = run_with_router_text(
            &[
                "list-members",
                "--url",
                "http://unused",
                "--login",
                root,
                "--admin-password",
                PASSWORD,
                "--server",
                server_id.as_str(),
                "--json",
            ],
            &app,
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&json_text).unwrap();
        assert_eq!(value["members"].as_array().unwrap().len(), 1);
    }
}
