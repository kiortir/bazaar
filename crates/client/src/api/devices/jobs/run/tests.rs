use super::*;

#[test]
fn pause_heartbeats_cannot_renew_beyond_one_minute() {
    let mut pause = Pause::default();
    let start = Instant::now();
    let mut last = start;
    for secs in [0, 15, 30, 45] {
        let now = start + Duration::from_secs(secs);
        let (stage, until) = pause.tick(now, last, Stage::Recognizing, true).unwrap().unwrap();
        assert_eq!(stage, Stage::Paused);
        assert_eq!(until, (now + SAFE_LIMIT).min(start + PAUSE_LIMIT));
        last = now;
    }
    for paused in [true, false] {
        assert!(matches!(
            pause.tick(start + PAUSE_LIMIT, last, Stage::Recognizing, paused),
            Err(Error::Canceled)
        ));
    }
}

#[test]
fn resume_is_immediate_and_a_lost_lease_never_resumes() {
    let mut pause = Pause::default();
    let t = Instant::now();
    assert!(pause.tick(t, t, Stage::Recognizing, false).unwrap().is_none());
    pause.tick(t, t, Stage::Recognizing, true).unwrap();
    assert_eq!(
        pause.tick(t, t, Stage::Recognizing, false).unwrap(),
        Some((Stage::Recognizing, t + SAFE_LIMIT))
    );
    assert!(matches!(
        pause.tick(t + SAFE_LIMIT, t, Stage::Recognizing, false),
        Err(Error::Conflict)
    ));
    let control = super::super::Control::default();
    control.pause(true);
    assert!(control.stop_flag().load(Ordering::Acquire));
    control.pause(false);
    control.checkpoint().unwrap();
    assert!(!control.stop_flag().load(Ordering::Acquire));
    control.cancel();
    assert_eq!(control.checkpoint(), Err(Code::Cancelled));
}
