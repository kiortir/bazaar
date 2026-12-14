//! Только синтетические данные. Местное время сцены одинаково во всех часовых поясах.
use super::{DrawScene, Scene, Settle};
use chrono::{Local, TimeZone};
use kiotalk_client::{
    api::devices::jobs::history::Snapshot,
    ui::screens::meetings::{Browser, View},
};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Empty,
    Waiting,
    Denied,
    Pending,
    Silent,
    Ready,
    Long,
}

#[expect(
    clippy::unwrap_used,
    reason = "невалидная эталонная дата или демонстрационная стенограмма останавливает сцену"
)]
fn draw(mode: Mode) -> DrawScene {
    let start = Local
        .with_ymd_and_hms(2026, 12, 14, 12, 30, 0)
        .single()
        .unwrap()
        .timestamp_millis();
    let mut data = json!({
        "rows":{},"cursor":"local","texts":{},"seen":{},"synced_ms":start+60000,"checked_ms":start
    });
    let id = "meeting-1";
    let mut panel = Browser::default();
    let anna = json!({"name":"Анна","account_id":"person-a"});
    let boris = json!({"name":"Борис","account_id":"person-b"});
    if mode != Mode::Empty && mode != Mode::Denied {
        let long = "Александра Александрова ".repeat(5);
        data["rows"][id] = json!({
            "meeting_id":id,"server_id":"team-a","server":"Проектная команда",
            "room":if mode==Mode::Long{long.as_str()}else{"Планирование"},
            "started_at_ms":start,"duration_ms":10000,"state":"ready",
            "participants":[anna,boris],"author":anna,"performer":boris,
            "version":{"revision":1,"digest":"a".repeat(64),"published_at_ms":start+60000,"has_key":mode!=Mode::Pending}
        });
        if mode == Mode::Long {
            data["rows"][id]["author"]["name"] = json!(long);
        } else {
            panel.open(Some(id.into()));
        }
        if mode == Mode::Waiting {
            let row = &mut data["rows"][id];
            row["performer"] = Value::Null;
            row["version"] = Value::Null;
            row["state"] = json!("waiting_source");
        }
    }
    if matches!(mode, Mode::Ready | Mode::Silent) {
        let mut text: Value = serde_json::from_slice(include_bytes!(
            "../../../../core/tests/fixtures/transcription/examples/transcript.json"
        ))
        .unwrap();
        if mode == Mode::Silent {
            text["segments"] = json!([]);
            text["status"] = json!("no_speech");
        }
        data["texts"][id] = json!({"digest":"a".repeat(64),"opened":start,"text":text});
    }
    if mode == Mode::Denied {
        data["synced_ms"] = json!(0);
    }
    let snapshot: Snapshot = serde_json::from_value(data).unwrap();
    Box::new(move |ui| {
        panel.show(
            ui,
            &View {
                snapshot: &snapshot,
                offline: mode == Mode::Long,
                busy: false,
                error: (mode == Mode::Denied)
                    .then_some("Нет доступа к истории. Проверьте подтверждение этого компьютера в профиле."),
            },
        );
    })
}

pub(super) fn inventory() -> Vec<Scene> {
    let scene = |name, ui| Scene {
        name,
        ui,
        settle: Settle::Run,
        allowed_overlaps: &[],
    };
    vec![
        scene("meetings_empty", || draw(Mode::Empty)),
        scene("meetings_waiting", || draw(Mode::Waiting)),
        scene("meetings_denied", || draw(Mode::Denied)),
        scene("meetings_missing_key", || draw(Mode::Pending)),
        scene("meetings_silence", || draw(Mode::Silent)),
        scene("meetings_ready", || draw(Mode::Ready)),
        scene("meetings_long_names", || draw(Mode::Long)),
    ]
}

#[test]
fn visual_meetings_at_150_percent() {
    for scene in inventory() {
        let size = egui::vec2(800.0, 600.0) / 1.5;
        let mut harness = egui_kittest::Harness::builder()
            .with_size(size)
            .with_pixels_per_point(1.5)
            .with_context_setup(kiotalk_client::ui::theme::install)
            .build_ui((scene.ui)());
        harness.run();
        let texts = crate::accept::text_boxes(&harness.output().shapes);
        for label in ["Мои встречи", "Закрыть", "Обновить"] {
            assert!(
                texts.iter().any(|t| t.text == label
                    && t.clip.contains_rect(t.rect)
                    && egui::Rect::from_min_size(egui::Pos2::ZERO, size).contains_rect(t.rect)),
                "{} / {label}",
                scene.name
            );
        }
        for t in texts {
            assert!(
                t.rect.left() >= -1.0 && t.rect.right() <= size.x + 1.0,
                "{} / {} / {:?}",
                scene.name,
                t.text,
                t.rect
            );
        }
    }
}
