//! Отдельная приёмка встроенной консоли на временном стенде с браузером.
//! Запускается явно и не добавляет `Node.js` в зависимости обычного `cargo test`.

#[cfg(windows)]
#[expect(
    clippy::expect_used,
    reason = "отказ звена или зависимость вне стенда прерывает приёмку"
)]
fn main() {
    use kiotalk_client::api::devices::update_in;
    use kiotalk_e2e::stack::{ADMIN_LOGIN, Stack, TEST_PASSWORD};
    use kiotalk_link_service::{config::Rollout, sqlite::SqliteStore, store::Store};
    use kiotalk_publication::{
        registration,
        worker::{Consent, Decision, Status},
    };
    use std::{path::Path, process::Command};

    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let mut stack = rt.block_on(Stack::with_events()).expect("локальный стенд");
    let root = tempfile::tempdir().expect("каталог профиля");
    let store = SqliteStore::open(stack.db_path()).expect("стенд");
    let owner = store.account_by_username("anna").expect("учётки").expect("участник").id;
    let token = stack.login("anna").session_token;
    let base = stack.base.clone();
    let sync = |command| {
        update_in(
            &root.path().join("meeting-keys"),
            &base,
            &token,
            &owner,
            command,
            &false.into(),
        )
        .expect("обмен с координатором")
        .expect("включена история")
    };
    let device = sync(None).local.device_id();
    let team = stack.server_name.clone();
    let browser = |step: &str| {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/admin/console.cjs");
        let status = Command::new("node")
            .arg(script)
            .args([base.as_str(), step, &team, &device])
            .env("TEST_LOGIN", ADMIN_LOGIN)
            .env("TEST_PASSWORD", TEST_PASSWORD)
            .status()
            .expect("Node.js с Playwright");
        assert!(status.success(), "веб-консоль, этап {step}");
    };
    browser("assign");
    let offered = sync(None);
    assert_eq!(offered.offers.len(), 1);
    let offer = &offered.offers[0];
    assert_eq!(offer.status, Status::Pending);
    let consent = Consent {
        server_id: offer.server_id.clone(),
        device_id: device.clone(),
        generation: offer.generation,
        revision: offer.revision,
        decision: Decision::Accept,
    };
    let active = sync(Some(registration::Command::Consent(consent)));
    assert_eq!(active.offers[0].status, Status::Active);
    browser("revoke");
    assert!(sync(None).offers.iter().all(|o| o.status == Status::Unassigned));
    let path = stack.db_path().to_owned();
    let mode = Rollout {
        history: true,
        registration: true,
        claims: true,
        direct: true,
        ..Rollout::default()
    };
    rt.block_on(stack.restart(&path, Some(mode)))
        .expect("служба без помощи команды");
    browser("disabled");
}

#[cfg(not(windows))]
fn main() {}
