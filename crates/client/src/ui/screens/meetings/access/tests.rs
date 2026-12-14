use super::*;
use kiotalk_publication::history::Person;

fn permit() -> AudioPermit {
    AudioPermit {
        saved: false,
        source_permission: None,
        grant_id: "g".into(),
        meeting_id: "m".into(),
        account_id: "b".into(),
        source_device_id: "d".into(),
        original: kiotalk_publication::meeting::Original {
            recording_id: "r".into(),
            wav_sha256: "a".repeat(64),
            bytes: 1004,
        },
    }
}

fn labels(panel: &mut Panel, meeting: &Meeting) -> String {
    let ctx = egui::Context::default();
    let output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(480.0, 500.0))),
            ..Default::default()
        },
        |ui| {
            assert!(panel.show(ui, meeting).is_none());
        },
    );
    let labels = output
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some(t.galley.text()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ");
    output.drop_without_applying_deltas();
    labels
}

fn card() -> Meeting {
    let person = |id: &str| Person {
        account_id: id.into(),
        name: "Алексей".into(),
    };
    Meeting {
        restore_recording_id: None,
        failed_fence: None,
        meeting_id: "m".into(),
        server_id: "s".into(),
        server: "Штаб".into(),
        room: "Зал".into(),
        started_at_ms: 1,
        duration_ms: Some(1000),
        state: "ready".into(),
        author: person("a"),
        performer: None,
        version: None,
        participants: vec![person("a"), person("b"), person("c")],
    }
}

#[test]
fn only_original_device_offers_shared_recovery_and_never_grants_wav_before_sealing() {
    let mut meeting = card();
    meeting.state = "incomplete".into();
    let mut panel = Panel {
        revision_retry: true,
        ..Panel::default()
    };
    assert!(labels(&mut panel, &meeting).contains("где велась запись"));
    meeting.restore_recording_id = Some("r".into());
    let text = labels(&mut panel, &meeting);
    assert!(text.contains("восстановить для команды") && !text.contains("Доступ к оригиналу"));
    panel.recipient = Some("b".into());
    assert_eq!(labels(&mut panel, &meeting).len(), 0);
}

#[test]
fn recipient_confirmation_is_specific_and_disabled_sharing_still_allows_revoking() {
    let mut meeting = card();
    let mut panel = Panel {
        allowed: Some(HashMap::from([("b".into(), permit())])),
        direct: true,
        ..Panel::default()
    };
    let text = labels(&mut panel, &meeting);
    assert!(!text.contains("ID a"));
    for part in ["ID b", "ID c", "Отозвать доступ", "Разрешить скачивание"] {
        assert!(text.contains(part), "{text}");
    }
    panel.confirm = Some("c".into());
    let text = labels(&mut panel, &meeting);
    assert!(text.contains("ID c") && text.contains("Подтвердить выдачу"));
    meeting.participants.pop();
    assert!(!labels(&mut panel, &meeting).contains("Подтвердить выдачу"));
    assert!(panel.confirm.is_none());
    panel.direct = false;
    let text = labels(&mut panel, &meeting);
    assert!(text.contains("Отозвать доступ") && !text.contains("Разрешить скачивание"));
}

#[test]
fn receiving_wav_never_enables_sharing_without_separate_consent() {
    let mut meeting = card();
    meeting.state = "waiting_source".into();
    let mut panel = Panel {
        direct: true,
        recipient: Some("b".into()),
        allowed: Some(HashMap::new()),
        ..Panel::default()
    };
    let text = labels(&mut panel, &meeting);
    assert!(text.contains("попросите автора") && !text.contains("Скачать оригинал"));
    panel.allowed = Some(HashMap::from([("b".into(), permit())]));
    let text = labels(&mut panel, &meeting);
    assert!(text.contains("Скачать оригинал WAV") && text.contains("1004") && !text.contains("Стать источником"));
    panel.local = Some("test".into());
    let text = labels(&mut panel, &meeting);
    assert!(text.contains("Скопировать путь") && !text.contains("Стать источником"));
    let granted = AudioPermit {
        saved: true,
        source_permission: Some("p".into()),
        ..permit()
    };
    panel.allowed = Some(HashMap::from([("b".into(), granted)]));
    let text = labels(&mut panel, &meeting);
    assert!(text.contains("Стать источником") && !text.contains("Скачать оригинал"));
    panel.direct = false;
    assert!(!labels(&mut panel, &meeting).contains("Стать источником"));
    panel.local = None;
    assert!(labels(&mut panel, &meeting).contains("уже скачан"));
    panel.operation = Some(Operation::Access);
    panel.progress = Some(Step::Receiving {
        saved: 450,
        total: 1004,
    });
    let text = labels(&mut panel, &meeting);
    assert!(text.contains("450 из 1004") && text.contains("Отменить"));
}

#[test]
fn only_the_author_can_rerun_and_failure_offers_resume_instead_of_another_revision() {
    let mut meeting = card();
    meeting.version = Some(kiotalk_publication::history::Version {
        revision: 1,
        digest: "0".repeat(64),
        published_at_ms: 2,
        has_key: true,
    });
    let mut panel = Panel {
        revision_retry: true,
        ..Panel::default()
    };
    assert!(labels(&mut panel, &meeting).contains("Распознать повторно"));
    panel.rerun = Some(1);
    assert!(labels(&mut panel, &meeting).contains("Текст версии 1"));
    meeting.state = "queued".into();
    assert!(!labels(&mut panel, &meeting).contains("Подтвердить повторную"));
    meeting.state = "failed".into();
    meeting.failed_fence = Some(1);
    let text = labels(&mut panel, &meeting);
    assert!(text.contains("Возобновить обработку") && !text.contains("Распознать повторно"));
    panel.recipient = Some("b".into());
    assert!(!labels(&mut panel, &meeting).contains("Возобновить обработку"));
}
