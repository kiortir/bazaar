//! Модальные окна расшифровок и управление доступом без настоящего профиля.
use super::{DrawScene, Scene, Settle};
use chrono::{Local, TimeZone};
use kiotalk_client::{
    api::{ServerBrief, devices::jobs::history::Snapshot},
    ui::screens::meetings::preview::Screen,
};
use serde_json::{Value, json};

#[expect(clippy::unwrap_used, reason = "дата и JSON заданы в тесте")]
fn draw(screen: Screen) -> DrawScene {
    let start = Local
        .with_ymd_and_hms(2026, 12, 14, 12, 30, 0)
        .single()
        .unwrap()
        .timestamp_millis();
    let teams = vec![
        ServerBrief {
            id: "alpha".into(),
            name: "Проектная команда".into(),
        },
        ServerBrief {
            id: "beta".into(),
            name: "Техническая поддержка".into(),
        },
    ];
    let mut data = json!({"rows":{},"cursor":"local","texts":{},"seen":{},"synced_ms":start,"checked_ms":start});
    for (index, team) in teams.iter().enumerate() {
        if index > 0 && !matches!(screen, Screen::List | Screen::Agent) {
            break;
        }
        let id = format!("meeting-{index}");
        let anna = json!({"name":"Анна Васильева","account_id":"anna"});
        let boris = json!({"name":"Борис Смирнов","account_id":"boris"});
        let mut m = json!({"meeting_id":id,"server_id":team.id,"server":team.name,"room":"Обсуждение сроков",
            "started_at_ms":start,"duration_ms":134_000,"state":"queued",
            "participants":[anna,boris],"author":anna,"performer":null,"version":null});
        match screen {
            Screen::Retry => {
                m["state"] = json!("failed");
                m["failed_fence"] = json!(4);
            }
            Screen::Restore => {
                m["state"] = json!("incomplete");
                m["duration_ms"] = Value::Null;
                m["restore_recording_id"] = json!("rec");
            }
            _ => (),
        }
        data["rows"][&id] = m;
    }
    let data: Snapshot = serde_json::from_value(data).unwrap();
    Box::new(move |ui| screen.draw(ui, &data, &teams))
}

pub(super) fn inventory() -> Vec<Scene> {
    let scene = |name, ui| Scene {
        name,
        ui,
        settle: Settle::Run,
        allowed_overlaps: &[],
    };
    vec![
        scene("transcription_two_servers", || draw(Screen::List)),
        scene("transcription_agent", || draw(Screen::Agent)),
        scene("transcription_available", || draw(Screen::Available)),
        scene("transcription_mine", || draw(Screen::Mine)),
        scene("transcription_options", || draw(Screen::Options)),
        scene("transcription_no_module", || draw(Screen::NoModule)),
        scene("transcription_legacy", || draw(Screen::Legacy)),
        scene("transcription_retry", || draw(Screen::Retry)),
        scene("transcription_restore", || draw(Screen::Restore)),
        scene("transcription_original", || draw(Screen::Original)),
    ]
}

#[test]
fn visual_transcription_agent_offers_all_permissions_without_scrolling_on_desktop() {
    let mut harness = egui_kittest::Harness::builder()
        .with_size(egui::vec2(1280.0, 800.0))
        .with_context_setup(kiotalk_client::ui::theme::install)
        .build_ui(draw(Screen::Agent));
    harness.run();
    let labels = crate::accept::text_boxes(&harness.output().shapes);
    for label in [
        "Список встреч и участников",
        "Чтение расшифровок",
        "Поиск с фрагментами",
        "Экспорт текста",
        "Разрешить выбранные действия",
    ] {
        assert!(
            labels
                .iter()
                .any(|item| item.text.starts_with(label) && item.clip.contains_rect(item.rect)),
            "{label}"
        );
    }
}

#[test]
fn visual_transcription_at_150_percent() {
    for scene in inventory() {
        let size = egui::vec2(800.0, 600.0) / 1.5;
        let mut harness = egui_kittest::Harness::builder()
            .with_size(size)
            .with_pixels_per_point(1.5)
            .with_context_setup(kiotalk_client::ui::theme::install)
            .build_ui((scene.ui)());
        harness.run();
        let labels = crate::accept::text_boxes(&harness.output().shapes);
        assert!(!labels.is_empty(), "{}", scene.name);
        let mut can_leave = false;
        for label in &labels {
            assert!(
                label.rect.left() >= -1.0 && label.rect.right() <= size.x + 1.0,
                "{} / {} / {:?}",
                scene.name,
                label.text,
                label.rect
            );
            if (label.text == "Закрыть" || label.text.starts_with("Назад") || label.text == "Готово")
                && label.clip.contains_rect(label.rect)
                && egui::Rect::from_min_size(egui::Pos2::ZERO, size).contains_rect(label.rect)
            {
                can_leave = true;
            }
        }
        assert!(
            can_leave,
            "{} / {:?}",
            scene.name,
            labels.iter().map(|t| &t.text).collect::<Vec<_>>()
        );
    }
}
