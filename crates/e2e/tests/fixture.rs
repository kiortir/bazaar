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
