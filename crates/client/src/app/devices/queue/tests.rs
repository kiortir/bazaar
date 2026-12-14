use super::*;
use crate::recognition::queue::Hold;

#[test]
fn no_work_until_opt_in_and_withdraw_only_the_changed_server() {
    let mut prefs = QueueSettings::default();
    let mut pump = Pump::default();
    let start = Instant::now();
    let servers = ["a", "b"].map(|id| ServerBrief {
        id: id.into(),
        name: id.into(),
    });
    assert!(!pump.active(&prefs));
    assert!(pump.next(&prefs, &servers, Access::Team, start).is_none());
    prefs.teams.entry("a".into()).or_default().helper = true;
    prefs.teams.entry("b".into()).or_default().own = true;
    let a = pump.next(&prefs, &servers, Access::Team, start).unwrap();
    assert!(matches!(&a,Request::Automatic(id,s) if id=="a" && s.helper && !s.own));
    assert!(!a.allowed(&prefs, &servers, Access::Local));
    let b = pump.next(&prefs, &servers, Access::Team, start).unwrap();
    assert!(matches!(&b,Request::Automatic(id,s) if id=="b" && !s.helper && s.own));
    assert!(pump.next(&prefs, &servers, Access::Team, start).is_none());
    prefs.teams.remove("a");
    assert!(!a.allowed(&prefs, &servers, Access::Team));
    assert!(b.allowed(&prefs, &servers, Access::Team));
    assert!(matches!(pump.next(&prefs,&servers, Access::Team,start),Some(Request::Withdraw(id)) if id=="a"));
    let later = start + Duration::from_secs(15);
    assert!(matches!(pump.next(&prefs,&servers, Access::Team,later),Some(Request::Automatic(id,_)) if id=="b"));
    pump.panel.hold = Some(Hold::Schedule);
    assert!(matches!(pump.next(&prefs,&servers, Access::Team,later),Some(Request::Withdraw(id)) if id=="b"));
    assert!(pump.next(&prefs, &servers, Access::Team, later).is_none());
}

#[test]
fn editing_one_role_keeps_a_running_job_with_another_role() {
    use kiotalk_publication::job::{Details, Item, Role};
    let mut prefs = QueueSettings::default();
    prefs.teams.entry("a".into()).or_default().participant = true;
    let servers = [ServerBrief {
        id: "a".into(),
        name: "a".into(),
    }];
    let request = Request::Automatic("a".into(), scope(&prefs, "a", Access::Team).unwrap());
    let item = Item {
        job_id: "1".into(),
        server_id: "a".into(),
        recording_id: String::new(),
        meeting_id: String::new(),
        bytes: 1,
        revision: 1,
        input_hash: "a".repeat(64),
        fence: 0,
        details: Some(Details {
            role: Role::Participant,
            started_at_ms: 1,
            duration_ms: 10,
            room: None,
            author: None,
        }),
    };
    prefs.teams.get_mut("a").unwrap().helper = true;
    assert!(request.still_allowed(&prefs, &servers, Access::Team, Some(&item)));
    assert!(!request.still_allowed(&prefs, &[], Access::Team, Some(&item)));
    prefs.teams.get_mut("a").unwrap().participant = false;
    assert!(!request.still_allowed(&prefs, &servers, Access::Team, Some(&item)));
}

#[test]
fn disabling_team_help_keeps_participant_and_author_requests() {
    let mut prefs = QueueSettings::default();
    let options = prefs.teams.entry("a".into()).or_default();
    options.helper = true;
    assert!(scope(&prefs, "a", Access::Participants).is_none());
    let options = prefs.teams.get_mut("a").unwrap();
    options.own = true;
    options.participant = true;
    let peer = scope(&prefs, "a", Access::Participants).unwrap();
    assert!(peer.participant && peer.own && !peer.helper);
    let local = scope(&prefs, "a", Access::Local).unwrap();
    assert!(!local.participant && local.own && !local.helper);
    assert!(scope(&prefs, "a", Access::Team).unwrap().helper);
}
