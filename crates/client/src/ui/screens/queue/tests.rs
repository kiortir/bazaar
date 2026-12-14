use super::*;
use kiotalk_publication::job::{Details, Role};

fn labels(panel: &mut Panel, scale: f32) -> String {
    let ctx = egui::Context::default();
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0) / scale);
    let mut labels = Vec::new();
    for _ in 0..4 {
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                assert!(panel.show(ui, &[], Access::Team).is_none());
            },
        );
        labels.clear();
        for shape in &output.shapes {
            if let egui::Shape::Text(text) = &shape.shape {
                let rect = egui::Rect::from_min_size(text.pos, text.galley.size());
                if screen.contains_rect(rect) && shape.clip_rect.contains_rect(rect) {
                    labels.push(text.galley.text().to_owned());
                }
            }
        }
        output.drop_without_applying_deltas();
    }
    labels.join(" ")
}

#[test]
fn review_displays_size_and_anonymous_title_before_any_assignment() {
    let item = Item {
        job_id: "abcd".into(),
        server_id: "a".into(),
        recording_id: String::new(),
        meeting_id: String::new(),
        bytes: 1_048_577,
        revision: 1,
        input_hash: "a".repeat(64),
        fence: 0,
        details: Some(Details {
            role: Role::Helper,
            started_at_ms: 100,
            duration_ms: 90_000,
            room: None,
            author: None,
        }),
    };
    let mut p = Panel {
        review: Some(Batch::snapshot(&[item], None)),
        ..Default::default()
    };
    for scale in [1.0, 1.5] {
        let text = labels(&mut p, scale);
        for part in ["2 МиБ", "№ abcd", "2 мин", "Начать обработку", "сетевой адрес"]
        {
            assert!(text.contains(part), "{part} — {text}");
        }
        assert!(p.batch.pending.is_empty());
    }
}

#[test]
fn empty_list_and_reasons_for_two_skips_remain_distinct() {
    let mut p = Panel::default();
    for scale in [1.0, 1.5] {
        p.tab = Tab::Available;
        assert!(labels(&mut p, scale).contains("Нет доступных записей"));
        p.tab = Tab::Mine;
        p.hold = Some(Hold::Schedule);
        p.batch.history = vec![
            ("one".into(), Outcome::Skipped(Status::Busy)),
            ("two".into(), Outcome::Skipped(Status::WaitingSource)),
        ];
        let text = labels(&mut p, scale);
        for part in ["Ждём разрешённого времени", "Уже обрабатывает", "с записью недоступен"]
        {
            assert!(text.contains(part), "{part} — {text}");
        }
    }
}
