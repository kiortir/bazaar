//! Состояния настроек без обращения к диску, сети и реальным устройствам.
use super::*;
use crate::recognition::catalog::{Checkpoint, install::inventory::OptionInfo};

fn view() -> Inventory {
    let choices = [Backend::Cpu, Backend::Cuda, Backend::Vulkan]
        .into_iter()
        .map(|backend| OptionInfo {
            backend,
            model: Model::Base,
            bytes: 150_000_000,
            required: 166_000_000,
            installed: 160_000_000,
            version: "v1".into(),
            details: "MIT".into(),
        })
        .collect();
    Inventory {
        current: None,
        rollback: None,
        choices,
        latest: Some(Checkpoint {
            version: 2,
            sha256: "a".repeat(64),
        }),
        free: 200_000_000,
        adapters: vec!["NVIDIA Test".into(), "AMD Test".into()],
        expired: false,
        blocked: false,
        cached: false,
    }
}

fn labels(panel: &mut Panel, monitor: Option<&Monitor>) -> Vec<String> {
    let ctx = egui::Context::default();
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
    let mut labels = Vec::new();
    for _ in 0..4 {
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                assert!(panel.show(ui, monitor, false).is_none());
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
    labels
}

#[test]
fn choosing_a_gpu_shows_device_size_and_the_install_button_at_minimum_window_size() {
    let mut panel = Panel::default();
    panel.receive(Ok(view()));
    assert_eq!(panel.choice.backend, Backend::Cuda);
    let page = labels(&mut panel, None);
    for label in [TITLE, DEVICE, model_label(Model::Base), BACK, INSTALL] {
        assert!(page.iter().any(|text| text == label), "{label} {page:?}");
    }
    assert!(!page.iter().any(|label| label == model_label(Model::LargeV3Turbo)));
    assert!(
        page.iter()
            .any(|text| text.contains("150 МБ") && text.contains("166 МБ"))
    );
    assert!(page.iter().any(|text| text.contains("200 МБ")));
}

#[test]
fn all_three_quality_profiles_fit_and_turbo_shows_its_own_size() {
    let mut panel = Panel::default();
    let mut info = view();
    for model in [Model::Small, Model::LargeV3Turbo] {
        info.choices.push(OptionInfo {
            backend: Backend::Cuda,
            model,
            bytes: 1_624_555_275,
            required: 1_641_332_491,
            installed: 1_624_555_275,
            version: "v2".into(),
            details: "MIT".into(),
        });
    }
    info.free = 3_000_000_000;
    panel.receive(Ok(info));
    panel.choice.model = Model::LargeV3Turbo;
    let page = labels(&mut panel, None);
    for model in Model::ALL {
        assert!(page.iter().any(|label| label == model_label(model)), "{page:?}");
    }
    assert!(
        page.iter().any(|label| label.contains(&size(1_624_555_275))),
        "{page:?}"
    );
    assert!(page.iter().any(|label| label == INSTALL));
}

#[test]
fn no_silent_install_no_automatic_cleanup_and_cancel_stays_available() {
    let mut panel = Panel::default();
    let mut info = view();
    info.latest = None;
    info.choices.clear();
    panel.receive(Ok(info));
    let page = labels(&mut panel, None);
    assert!(page.iter().any(|s| s == FETCH));
    assert!(!page.iter().any(|s| s == INSTALL));
    let monitor = Monitor::default();
    assert!(labels(&mut panel, Some(&monitor)).iter().any(|s| s == CANCEL));
    panel.confirm = true;
    let remove = labels(&mut panel, None);
    assert!(remove.iter().any(|s| s == REMOVE_DATA));
    assert!(!panel.models);
    panel.receive(Err(Failure::Device));
    assert!(labels(&mut panel, None).iter().any(|s| s == reason(Failure::Device)));
}

#[test]
fn manual_processing_needs_an_active_installation_and_can_be_cancelled() {
    let mut panel = Panel::default();
    let mut info = view();
    info.current = Some((panel.choice, "CPU".into()));
    panel.receive(Ok(info));
    assert!(!labels(&mut panel, None).iter().any(|label| label == PROCESS));
    panel.enabled = true;
    assert!(labels(&mut panel, None).iter().any(|label| label == PROCESS));
    panel.work = Some(Step::Running(Progress::Track {
        completed: 1,
        total: 3,
        processed_ms: 1500,
    }));
    let running = labels(&mut panel, None);
    assert!(running.iter().any(|label| label.contains("2 из 3")));
    assert!(running.iter().any(|label| label == CANCEL));
    assert!(!running.iter().any(|label| label == REMOVE || label == PROCESS));
}

#[test]
fn sharing_is_explicit_scoped_to_one_server_and_works_without_installing_a_model() {
    let mut panel = Panel {
        enabled: true,
        ..Panel::default()
    };
    assert!(!labels(&mut panel, None).iter().any(|s| s == direct::TITLE));
    panel.servers.push(crate::api::ServerBrief {
        id: "s".into(),
        name: "Штаб".into(),
    });
    assert!(labels(&mut panel, None).iter().any(|s| s == direct::TITLE));
    panel.direct = Some(Direct {
        server: "s".into(),
        recording: "r".into(),
        failed: false,
        sources: Some(vec![
            Source {
                server: "s".into(),
                recording: "r".into(),
                label: "Первая запись".into(),
            },
            Source {
                server: "x".into(),
                recording: "z".into(),
                label: "Другая команда".into(),
            },
        ]),
    });
    let page = labels(&mut panel, None);
    assert!(page.iter().any(|s| s == "Первая запись"));
    assert!(page.iter().any(|s| s.contains("сохранить звук")));
    assert!(page.iter().any(|s| s.contains("Предложить выбранную запись")));
    assert!(
        !page
            .iter()
            .any(|s| s.contains("Другая команда") || s.contains("Взять одну запись"))
    );
    panel.work = Some(Step::Waiting);
    let running = labels(&mut panel, None);
    assert!(running.iter().any(|s| s == CANCEL));
    assert!(!running.iter().any(|s| s.contains("Предложить выбранную запись")));
}

#[test]
fn recent_text_is_readable_without_a_model_and_pending_keys_cannot_open_it() {
    let mut panel = Panel {
        history: History::Idle,
        ..Panel::default()
    };
    assert!(labels(&mut panel, None).iter().any(|s| s == history::TITLE));
    panel.history = History::List(vec![kiotalk_publication::Recent {
        meeting_id: "m".into(),
        server_id: "s".into(),
        server: "Штаб".into(),
        room: "Общая".into(),
        started_utc: "13.12.2026 13:30".into(),
        revision: 1,
        digest: "a".repeat(64),
        has_key: false,
    }]);
    let list = labels(&mut panel, None);
    assert!(list.iter().any(|s| s.contains("пока нет ключа")));
    assert!(!list.iter().any(|s| s == "Открыть"));
    let text = serde_json::from_slice(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../core/tests/fixtures/transcription/examples/transcript.json"
    )))
    .unwrap();
    panel.history = History::Text(Box::new(text));
    let page = labels(&mut panel, None);
    assert!(page.iter().any(|s| s.contains("Анна — Начинаем?")));
    assert!(page.iter().any(|s| s == "Копировать текст"));
}
