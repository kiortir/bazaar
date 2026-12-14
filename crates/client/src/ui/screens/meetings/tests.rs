//! Фильтры списка пересекаются. Имя сервера не заменяет его идентификатор.
use super::*;
use kiotalk_publication::history::Person;

#[test]
fn title_status_server_and_local_day_are_combined() {
    let m = Meeting {
        restore_recording_id: None,
        failed_fence: None,
        meeting_id: "one".into(),
        server_id: "team".into(),
        room: "Планирование".into(),
        server: "Штаб".into(),
        started_at_ms: 1_720_000_000_000,
        duration_ms: None,
        state: "waiting_source".into(),
        participants: Vec::new(),
        author: Person {
            account_id: "anna".into(),
            name: "Анна".into(),
        },
        performer: None,
        version: None,
    };
    let data = Snapshot::default();
    let mut filters = Filters {
        server: "team".into(),
        state: status(&m).into(),
        day: date(m.started_at_ms)[..10].into(),
        ..Filters::default()
    };
    assert!(filters.matches(&m, &data, "план"));
    assert!(filters.matches(&m, &data, "штаб"));
    assert!(!filters.matches(&m, &data, "текст"));
    filters.server = "different".into();
    assert!(!filters.matches(&m, &data, "штаб"));
    filters.server.clear();
    filters.day = "01.01.2020".into();
    assert!(!filters.matches(&m, &data, "план"));
    filters.day.clear();
    filters.state = "Готово".into();
    assert!(!filters.matches(&m, &data, "план"));
}
