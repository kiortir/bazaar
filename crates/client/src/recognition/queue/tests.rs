use super::*;
use crate::api::devices::jobs::Step;
use kiotalk_publication::job::Status;

fn item(n: u8) -> Item {
    Item {
        job_id: n.to_string(),
        server_id: "a".into(),
        recording_id: String::new(),
        meeting_id: String::new(),
        bytes: 10,
        revision: 1,
        input_hash: "a".repeat(64),
        fence: 0,
        details: None,
    }
}

#[test]
fn five_frozen_jobs_skip_two_and_ignore_later_arrivals() {
    let mut items: Vec<_> = (1..=5).map(item).collect();
    let mut plan = Batch::snapshot(&items, None);
    items.push(item(6));
    assert_eq!(plan.bytes(), 50);
    let done = Outcome::Finished(Step::Done);
    plan.finish("3", done);
    assert_eq!(plan.next(None).unwrap().job_id, "1");
    plan.finish("1", done);
    plan.paused = true;
    assert!(plan.next(None).is_none());
    plan.paused = false;
    assert_eq!(plan.next(None).unwrap().job_id, "2");
    plan.finish("2", Outcome::Skipped(Status::Busy));
    plan.finish("3", Outcome::Skipped(Status::WaitingSource));
    plan.stopped = true;
    plan.finish("4", done);
    assert!(plan.next(None).is_none());
    plan.stopped = false;
    assert_eq!(plan.next(None).unwrap().job_id, "5");
    plan.finish("5", done);
    assert!(plan.next(None).is_none());
    assert_eq!(plan.history.len(), 5);
    assert_eq!(plan.history.iter().filter(|(_, s)| *s == done).count(), 3);
    assert_eq!(plan.history[1].1, Outcome::Skipped(Status::Busy));
    assert_eq!(plan.history[2].1, Outcome::Skipped(Status::WaitingSource));
    let selected = HashSet::from(["3".to_owned(), "6".to_owned()]);
    items.push(item(6));
    let b = Batch::snapshot(&items, Some(&selected));
    assert_eq!(b.bytes(), 20);
    assert_eq!(b.next(None).unwrap().job_id, "3");
}

#[test]
fn manual_pause_wins_and_all_automatic_limits_are_independent() {
    let mut p = QueueSettings {
        idle_only: true,
        schedule: Some([1320, 420]),
        ..Default::default()
    };
    let mut c = Conditions {
        call: true,
        minute: 420,
        high: true,
        idle: false,
    };
    assert_eq!(c.hold(&p, true), Some(Hold::Manual));
    assert_eq!(c.hold(&p, false), Some(Hold::Call));
    p.pause_calls = false;
    assert_eq!(c.hold(&p, false), Some(Hold::Schedule));
    c.minute = 0;
    assert_eq!(c.hold(&p, false), Some(Hold::Load));
    p.pause_load = false;
    assert_eq!(c.hold(&p, false), Some(Hold::Activity));
    c.idle = true;
    assert!(c.hold(&p, false).is_none());
}
