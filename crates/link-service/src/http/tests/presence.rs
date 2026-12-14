//! События проходят полную проверку подписи через HTTP.

use super::*;
use crate::presence::{Attendance, Event, Kind, Participant, PresenceStore, Reason, Room, Snapshot};
use livekit_api::access_token::AccessToken;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const SID: &str = "RM_01";
const NAME: &str = "team-with-hyphen-main-room";

fn seed() -> (Router, Arc<FakeGate>, Arc<SqliteStore>, Room) {
    let (app, gate, store, _) = test_app();
    for id in ["anna", "boris", "vera", "admin", "late", "before", "after"] {
        store
            .create_account(
                &StoredAccount {
                    id: id.into(),
                    ..account(id, "")
                },
                0,
            )
            .unwrap();
    }
    let room = Room {
        server: "team-with-hyphen".into(),
        room: "main-room".into(),
        sid: SID.into(),
    };
    store
        .create_server(
            &StoredServer {
                id: room.server.clone(),
                name: "Штаб".into(),
                key: [0; 32],
                rooms: vec![StoredRoom {
                    id: room.room.clone(),
                    name: "Главная".into(),
                }],
            },
            "admin",
            0,
        )
        .unwrap();
    for id in ["anna", "boris", "vera", "late", "before", "after"] {
        store.add_member(&room.server, id, 0).unwrap();
    }
    (app, gate, store, room)
}

fn participant(id: &str) -> Participant {
    Participant {
        connection: format!("PA_{id}"),
        account: id.into(),
    }
}

fn event(id: &str, at_ms: i64, enter: bool) -> Event {
    Event {
        id: format!("{id}-{enter}"),
        name: NAME.into(),
        sid: SID.into(),
        at_ms,
        seconds: false,
        kind: if enter {
            Kind::Joined(participant(id))
        } else {
            Kind::Left(participant(id))
        },
    }
}

fn signed(body: &str) -> String {
    let hash = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(body));
    AccessToken::with_api_key("key", "secret")
        .with_sha256(&hash)
        .to_jwt()
        .unwrap()
}

#[tokio::test]
async fn signature_covers_raw_body_and_same_id_cannot_change_identity() {
    let (app, _, store, room) = seed();
    let data = json!({"event":"participant_joined","room":{"sid":SID,"name":NAME},
        "participant":{"sid":"PA_anna","identity":"anna","joinedAtMs":"10145"},"createdAt":"10","id":"EV_1"})
    .to_string();
    let uri = "/api/v1/events/livekit";
    let jwt = signed(&data);
    assert_eq!(
        call_raw(&app, "POST", uri, &data, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call_raw(&app, "POST", uri, &format!("{data} "), Some(&jwt)).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        store.attendance(&room, 10000, 11000, &[]).unwrap(),
        Attendance::Verifying(Reason::NoEvidence)
    );
    for _ in 0..2 {
        assert_eq!(
            call_raw(&app, "POST", uri, &data, Some(&jwt)).await.0,
            StatusCode::NO_CONTENT
        );
    }
    let changed = data.replace("anna", "vera");
    assert_eq!(
        call_raw(&app, "POST", uri, &changed, Some(&signed(&changed))).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        store.attendance(&room, 10000, 11000, &[]).unwrap(),
        Attendance::Confirmed(BTreeSet::from(["anna".into()]))
    );
}

#[test]
fn late_events_rebuild_intervals_without_rights_for_lobby_or_other_room_instances() {
    let (_, _, store, room) = seed();
    let check = || store.attendance(&room, 1000, 2000, &["anna".into()]).unwrap();
    for (id, enter, exit) in [
        ("anna", 100, 2300),
        ("before", 120, 1000),
        ("after", 2000, 2100),
        ("late", 1999, 2900),
    ] {
        store.record_event(&event(id, exit, false)).unwrap();
        store.record_event(&event(id, enter, true)).unwrap();
    }
    let mut other = event("vera", 1300, true);
    other.sid = "RM_previous".into();
    store.record_event(&other).unwrap();
    store.record_event(&event("boris", 1001, false)).unwrap();
    assert_eq!(check(), Attendance::Verifying(Reason::UncertainTime));
    store
        .record_event(&Event {
            kind: Kind::Finished,
            id: "end".into(),
            ..event("anna", 3000, false)
        })
        .unwrap();
    let joined = event("boris", 10, true);
    store.record_event(&joined).unwrap();
    store.record_event(&joined).unwrap();
    assert_eq!(
        check(),
        Attendance::Confirmed(BTreeSet::from(["anna".into(), "boris".into(), "late".into()]))
    );
    assert_eq!(
        store.attendance(&room, 1000, 2000, &["vera".into()]).unwrap(),
        Attendance::Verifying(Reason::MissingParticipant)
    );
}

#[test]
fn unknown_departure_needs_a_snapshot_strictly_inside_the_window() {
    let (_, _, store, room) = seed();
    let check = || store.attendance(&room, 1000, 2000, &[]).unwrap();
    store.record_event(&event("boris", 10, true)).unwrap();
    assert_eq!(check(), Attendance::Verifying(Reason::UncertainTime));
    let mut snapshot = Snapshot {
        name: NAME.into(),
        sid: SID.into(),
        requested_ms: 1500,
        received_ms: 2000,
        present: vec![participant("boris")],
    };
    store.record_snapshot(&snapshot).unwrap();
    assert_eq!(check(), Attendance::Verifying(Reason::UncertainTime));
    snapshot.received_ms = 1900;
    store.record_snapshot(&snapshot).unwrap();
    assert_eq!(check(), Attendance::Confirmed(BTreeSet::from(["boris".into()])));
}

#[tokio::test]
async fn snapshot_rejects_reopened_room_and_ignores_incomplete_connections() {
    let (_, gate, _, _) = seed();
    let room = gate::Instance {
        name: NAME.into(),
        sid: SID.into(),
    };
    *gate.participants.lock().unwrap() = [("anna", 2), ("boris", 1), ("vera", 0), ("admin", 3)]
        .into_iter()
        .map(|(id, state)| proto::ParticipantInfo {
            identity: id.into(),
            sid: format!("PA_{id}"),
            state,
            ..Default::default()
        })
        .collect();
    gate.instances.lock().unwrap().push(gate::Instance {
        name: NAME.into(),
        sid: "new".into(),
    });
    assert!(observe::sample(gate.as_ref(), room.clone()).await.is_none());
    *gate.instances.lock().unwrap() = vec![room.clone()];
    let sample = observe::sample(gate.as_ref(), room).await.unwrap();
    assert_eq!(sample.present, vec![participant("anna")]);
}
