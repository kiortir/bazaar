use super::sync::{Failure, Source, reconcile};
use super::*;

#[test]
fn throttling_and_timeout_are_not_permission_revocations() {
    let decode_status = |status| {
        let response = ureq::Response::new(status, "status", "").unwrap();
        decode::<()>(Err(ureq::Error::Status(status, response)))
    };
    for status in [408, 429, 503] {
        assert_eq!(decode_status(status), Err(Error::Api(ApiError::Unavailable)));
    }
    assert_eq!(decode_status(403), Err(Error::Api(ApiError::Rejected)));
}

#[test]
fn interrupted_catch_up_retains_the_completed_revocation_and_its_cursor() {
    struct Offline;
    impl Source for Offline {
        fn page(&self, _: Option<String>) -> Result<Page, Failure> {
            panic!("full sync was not requested")
        }
        fn changes(&self, cursor: String) -> Result<Changes, Failure> {
            if cursor == "more" {
                return Err(Failure::Other(Error::Api(ApiError::Unavailable)));
            }
            Gap.changes(cursor)
        }
    }
    let mut data = sample();
    data.cursor = "start".into();
    assert_eq!(
        reconcile(&Offline, &mut data, false),
        Err(Error::Api(ApiError::Unavailable))
    );
    assert!(data.rows.is_empty());
    assert!(data.text("meeting-1").is_none());
    assert_eq!(data.cursor, "more");
    reconcile(&Gap, &mut data, false).unwrap();
    assert_eq!(data.cursor, "end");
    assert!(data.rows.is_empty());
}
use kiotalk_publication::history::{Change, Changes, Page, Person, Version};

fn item() -> Meeting {
    Meeting {
        restore_recording_id: None,
        failed_fence: None,
        meeting_id: "meeting-1".into(),
        server_id: "team-a".into(),
        server: "Команда".into(),
        room: "Комната".into(),
        started_at_ms: 100,
        duration_ms: Some(10000),
        state: "ready".into(),
        participants: Vec::new(),
        author: Person {
            account_id: "person-a".into(),
            name: "Анна".into(),
        },
        performer: None,
        version: Some(Version {
            revision: 1,
            digest: "a".repeat(64),
            published_at_ms: 200,
            has_key: true,
        }),
    }
}

fn sample() -> Snapshot {
    let mut data = Snapshot {
        cursor: "outdated".into(),
        ..Snapshot::default()
    };
    let m = item();
    let text: Transcript = serde_json::from_slice(include_bytes!(
        "../../../../../../core/tests/fixtures/transcription/examples/transcript.json"
    ))
    .unwrap();
    data.texts.insert(
        m.meeting_id.clone(),
        Cached {
            search: Arc::default(),
            digest: "a".repeat(64),
            text: Arc::new(text),
            opened: 10,
        },
    );
    data.rows.insert(m.meeting_id.clone(), m);
    data
}

struct Gap;
impl Source for Gap {
    fn page(&self, cursor: Option<String>) -> Result<Page, Failure> {
        let (items, next_cursor) = if cursor.is_none() {
            (vec![item()], Some("page2".into()))
        } else {
            assert_eq!(cursor.as_deref(), Some("page2"));
            let other = Meeting {
                meeting_id: "other".into(),
                started_at_ms: 90,
                ..item()
            };
            (vec![other], None)
        };
        Ok(Page {
            items,
            next_cursor,
            changes_cursor: "start".into(),
        })
    }
    fn changes(&self, cursor: String) -> Result<Changes, Failure> {
        match cursor.as_str() {
            "outdated" => Err(Failure::Expired),
            "start" => Ok(Changes {
                items: vec![Change {
                    sequence: 33,
                    meeting_id: "meeting-1".into(),
                    version: 0,
                    item: None,
                }],
                next_cursor: "more".into(),
                more: true,
            }),
            "more" | "end" => Ok(Changes {
                items: vec![],
                next_cursor: "end".into(),
                more: false,
            }),
            _ => panic!("unexpected cursor"),
        }
    }
}

#[test]
fn expired_cursor_rescans_and_applies_revocation_during_paging() {
    let mut data = sample();
    assert!(data.contains("meeting-1", "начинаем"));
    assert_eq!(data.notices(false), ["meeting-1"]);
    reconcile(&Gap, &mut data, false).unwrap();
    assert_eq!(data.cursor, "end");
    assert_eq!(data.rows.len(), 1);
    assert!(data.text("meeting-1").is_none());
    assert!(!data.contains("meeting-1", "начинаем"));
    assert_eq!(data.notices(false), ["other"]);
    reconcile(&Gap, &mut data, true).unwrap();
    assert_eq!(data.notices(false).len(), 0);
}

#[test]
fn losing_a_key_or_replacing_the_digest_removes_searchable_text() {
    for key in [true, false] {
        let mut data = sample();
        let v = data.rows.get_mut("meeting-1").unwrap().version.as_mut().unwrap();
        if key {
            v.has_key = false;
        } else {
            v.digest = "b".repeat(64);
        }
        data.prune();
        assert!(data.text("meeting-1").is_none());
    }
}

#[test]
fn profile_change_cancels_even_a_fully_prepared_response() {
    let dir = tempfile::tempdir().unwrap();
    let history = History::new(dir.path(), "https://one", "a", "pc");
    let mut data = sample();
    history.store(&mut data).unwrap();
    history.close();
    data.cursor = "late".into();
    assert_eq!(history.store(&mut data), Err(Error::Canceled));
    assert_eq!(history.denied(), Err(Error::Canceled));
    let old: Snapshot = history.cache.load().unwrap();
    assert_eq!(old.cursor, "outdated");
    assert!(old.text("meeting-1").is_some());
    history.forget();
    assert!(history.cache.load::<Snapshot>().is_err());
}
