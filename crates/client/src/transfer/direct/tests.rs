use super::*;
use kiotalk_publication::transfer::{Binding, Party, TTL_MS};
use std::time::Instant;

fn pair() -> (Keys, Keys, Binding) {
    let a = Keys::generate();
    let b = Keys::generate();
    let binding = Binding {
        purpose: kiotalk_publication::transfer::Purpose::Processing,
        service: "https://service".into(),
        server_id: "team".into(),
        meeting_id: "m".into(),
        transfer_id: "x".into(),
        challenge: "0".repeat(64),
        job_id: "job".into(),
        fence: 1,
        revision: 1,
        input_hash: "c".repeat(64),
        recording_id: "r".into(),
        duration_ms: 1000,
        bytes: 512,
        tracks: 1,
        source: Party {
            account_id: "a".into(),
            keys: a.public(),
        },
        target: Party {
            account_id: "b".into(),
            keys: b.public(),
        },
    };
    (a, b, binding)
}

#[test]
fn expired_or_reassigned_permissions_cannot_reopen() {
    let (_, _, binding) = pair();
    let now = Instant::now();
    assert!(
        Permission::new(
            binding.clone(),
            now.checked_sub(Duration::from_secs(61)).unwrap(),
            TTL_MS
        )
        .is_err()
    );
    assert!(Permission::new(binding.clone(), now, TTL_MS + 1).is_err());
    let permission = Permission::new(binding.clone(), now, TTL_MS).unwrap();
    let mut changed = binding.clone();
    changed.fence += 1;
    assert_eq!(permission.renew(&changed, now, TTL_MS), Err(Failure::Denied));
    assert_eq!(permission.renew(&binding, now, TTL_MS), Err(Failure::Denied));
    assert_eq!(permission.send(b"synthetic"), Err(Failure::Denied));
}

#[tokio::test]
#[ignore = "Два локальных узла libwebrtc без STUN, LiveKit и звуковых устройств"]
async fn two_signed_peers_exchange_only_after_verification() {
    let (a, b, binding) = pair();
    let first = Permission::new(binding.clone(), Instant::now(), TTL_MS).unwrap();
    let second = Permission::new(binding, Instant::now(), TTL_MS).unwrap();
    let factory = PeerConnectionFactory::default();
    let (send, offer) = Pending::start(&factory, None, first.clone(), &a, None).await.unwrap();
    let mut fake = offer.clone();
    fake.signature.clear();
    assert!(matches!(
        Pending::start(&factory, None, second.clone(), &b, Some(&fake)).await,
        Err(Failure::Denied)
    ));
    let (read, answer) = Pending::start(&factory, None, second, &b, Some(&offer)).await.unwrap();
    let (mut tx, mut rx) = tokio::try_join!(send.finish(Some(&answer)), read.finish(None)).unwrap();
    let bytes = vec![17; FRAME];
    assert_eq!(tx.send(&vec![0; FRAME + 1]).await, Err(Failure::Invalid));
    tx.send(&bytes).await.unwrap();
    assert_eq!(rx.receive().await.unwrap(), bytes);
    first.revoke();
    assert_eq!(tx.send(b"denied").await, Err(Failure::Denied));
}
