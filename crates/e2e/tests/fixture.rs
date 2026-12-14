//! Фикстура приёмки без контейнера: заводка через настоящий CLI и вход по учётке.
//! Живёт в дефолтном прогоне `cargo nt`: Docker не нужен (спека У7, Р6).

// Сценарий приёмки: разворачивать ошибки — норма (conventions.md, раздел 11).
#![expect(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "сценарий приёмки разворачивает ошибки на ожидаемом ходе"
)]

use kiotalk_admin::api::AdminApi;
use kiotalk_admin::transport::UreqTransport;
use kiotalk_e2e::stack::{TEST_PASSWORD, create_admin, login_target, seed, temp_db};
use kiotalk_link_service::{sqlite::SqliteStore, store::Store};

#[test]
fn seeding_the_stack_through_the_cli() {
    let db = temp_db();
    create_admin(&db).expect("администратор у базы до старта сервиса");
    let (listener_port, livekit_port) = (free_port(), 0); // порт 0: токен связи не спрашивается
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let service = runtime
        .block_on(kiotalk_e2e::service::start(kiotalk_e2e::service::Parts {
            listen_port: listener_port,
            livekit_port,
            db: db.clone(),
        }))
        .expect("сервис поднялся");
    let base = format!("http://127.0.0.1:{}", service.addr.port());

    let seeded = seed(&base).expect("заводка через CLI: admin, учётки, сервер, состав");

    let store = SqliteStore::open(&db).expect("база открыта");
    assert!(store.account_by_username("root").unwrap().unwrap().is_admin);
    assert!(store.account_by_username("anna").unwrap().is_some());
    assert!(store.account_by_username("boris").unwrap().is_some());
    let roster = store.members_of(&seeded.server_id).unwrap();
    let logins: Vec<&str> = roster.iter().map(|m| m.username.as_str()).collect();
    assert!(
        logins.contains(&"anna") && logins.contains(&"boris"),
        "состав: {logins:?}"
    );

    // Вход участника настоящим логином: токен — сессия участника, не администратора.
    let target = login_target(&base, "anna", &seeded).expect("вход анны");
    assert_eq!(target.service_url, base, "цель — адрес сервиса");
    assert!(!target.session_token.is_empty(), "токен сессии получен");
    let mut probe = AdminApi::new(UreqTransport::new(&base));
    probe.login("anna", TEST_PASSWORD).unwrap();
    let me = probe.call("GET", "/api/me", None).unwrap();
    assert_eq!(me["username"].as_str(), Some("anna"), "вход именно под участником");
    assert_eq!(me["is_admin"].as_bool(), Some(false));
    #[cfg(windows)]
    check_device_approval(&base, &target.session_token, me["id"].as_str().unwrap(), &seeded);

    // Уборка: тест обязан удалить временную базу — переиспользованный pid
    // чужого остатка не должен ломать следующий прогон (OW-класс гонки 64616a2).
    // Сервис и писатель отпускают соединение не мгновенно — удаляем с повторами.
    drop(store);
    drop(service);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match std::fs::remove_file(&db) {
            Ok(()) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(error) => panic!("временная база не удалилась: {error}"),
        }
    }
    assert!(!db.exists(), "временная база убрана за собой");
}

/// Свободный порт без tokio: слушаем 0 и читаем назначение.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("свободный порт")
        .local_addr()
        .unwrap()
        .port()
}

/// Два отдельных хранилища DPAPI, настоящий клиент и HTTP, временная база службы.
#[cfg(windows)]
fn check_device_approval(base: &str, token: &str, account: &str, seeded: &kiotalk_e2e::stack::Seeded) {
    use kiotalk_client::api::devices::update_in;
    use kiotalk_publication::registration::{Command, Status};
    use std::sync::atomic::AtomicBool;
    let root = tempfile::tempdir().unwrap();
    let canceled = AtomicBool::new(false);
    let sync = |pc: &str, command| {
        update_in(&root.path().join(pc), base, token, account, command, &canceled)
            .unwrap()
            .unwrap()
    };
    let first = sync("a", None);
    assert_eq!(first.items[0].status, Status::Active);
    assert!(first.workers && first.offers.is_empty());
    check_worker(base, token, account, seeded, &root.path().join("a"));
    let second = sync("b", None);
    assert_ne!(first.local, second.local);
    let key = second.local.device_id();
    let pending = second.items.iter().find(|d| d.device_id == key).unwrap();
    assert_eq!(pending.status, Status::Pending);
    let response = sync(
        "a",
        Some(Command::Approve {
            target: key.clone(),
            fingerprint: second.local.fingerprint(),
            version: pending.version,
        }),
    );
    let active = response.items.iter().find(|d| d.device_id == key).unwrap();
    assert_eq!(active.status, Status::Active);
    sync(
        "a",
        Some(Command::Revoke {
            target: key,
            version: active.version,
        }),
    );
    let revoked = sync("b", None);
    assert_eq!(revoked.items.len(), 2);
    assert!(
        revoked
            .items
            .iter()
            .any(|d| d.keys == second.local && d.status == Status::Revoked)
    );
}

#[cfg(windows)]
fn check_worker(base: &str, token: &str, account: &str, seeded: &kiotalk_e2e::stack::Seeded, dir: &std::path::Path) {
    use clap::Parser;
    use kiotalk_admin::cli::{Cli, dispatch};
    use kiotalk_client::api::devices::{notice, update_in};
    use kiotalk_publication::{
        registration::Command,
        worker::{Consent, Decision, Status},
    };
    let cli = |command: &str, args: &[&str]| {
        let mut argv = vec![
            "kiotalk-admin",
            command,
            "--url",
            base,
            "--login",
            "root",
            "--admin-password",
            TEST_PASSWORD,
            "--server",
            &seeded.server_id,
            "--json",
        ];
        argv.extend_from_slice(args);
        let cmd = Cli::try_parse_from(argv).unwrap();
        let s = dispatch(&cmd, &|url| Box::new(UreqTransport::new(url)))
            .unwrap()
            .unwrap();
        serde_json::from_str::<serde_json::Value>(&s).unwrap()
    };
    let list = cli("list-workers", &[]);
    let device = list["items"][0]["device_id"].as_str().unwrap();
    let args = |version: &'static str| ["--account", account, "--device", device, "--generation", version];
    assert_eq!(cli("assign-worker", &args("0"))["status"], "pending");
    let sync = |cmd| {
        update_in(dir, base, token, account, cmd, &false.into())
            .unwrap()
            .unwrap()
    };
    let pending = sync(None);
    assert_eq!(pending.offers[0].status, Status::Pending);
    let room = || notice(base, token, &seeded.server_id, &seeded.room_id).unwrap();
    assert_eq!(room().items.len(), 0);
    let consent = Command::Consent(Consent {
        server_id: pending.offers[0].server_id.clone(),
        device_id: device.to_string(),
        generation: pending.offers[0].generation,
        revision: pending.offers[0].revision,
        decision: Decision::Accept,
    });
    assert_eq!(sync(Some(consent)).offers[0].status, Status::Active);
    assert_eq!(room().items[0].display_name, "Анна");
    assert_eq!(cli("revoke-worker", &args("1"))["status"], "unassigned");
    assert_eq!(sync(None).offers.len(), 0);
    assert_eq!(room().items.len(), 0);
}
