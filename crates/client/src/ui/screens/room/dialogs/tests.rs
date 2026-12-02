//! Тесты диалогов комнаты: поповер устройств и вопрос о выходе.
use crate::session::Device;

use super::*;

#[test]
fn exit_questions_share_the_ask_and_name_their_confirming_button() {
    // Текст вопроса — один на все случаи (решение 21).
    assert_eq!(ExitQuestion::ask(), "Остановить запись и выйти из комнаты?");
    assert_eq!(ExitQuestion::LeaveRoom.confirm(), "Выйти");
    assert_eq!(ExitQuestion::ToServers.confirm(), "Выйти");
    assert_eq!(ExitQuestion::LeaveServer.confirm(), "Выйти");
    assert_eq!(ExitQuestion::SignOut.confirm(), "Выйти");
    assert_eq!(ExitQuestion::CloseWindow.confirm(), "Остановить запись и выйти");
}

#[test]
fn level_caption_names_the_microphone_state() {
    assert_eq!(level_caption(true), "Уровень сигнала");
    assert_eq!(level_caption(false), "Микрофон выключен");
}
/// Нарисованный текст кадра: текст и прямоугольник.
#[derive(Clone)]
struct Drawn {
    text: String,
    rect: egui::Rect,
}

/// Один кадр окна 1280×800 с событиями: результат рисования, тексты и фигуры.
fn draw_frame<R>(
    ctx: &egui::Context,
    events: Vec<egui::Event>,
    mut draw: impl FnMut(&mut egui::Ui) -> R,
) -> (R, Vec<Drawn>, Vec<egui::epaint::ClippedShape>) {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))),
        events,
        ..Default::default()
    };
    let mut result = None;
    let mut output = ctx.run_ui(input, |ui| result = Some(draw(ui)));
    let shapes = std::mem::take(&mut output.shapes);
    output.drop_without_applying_deltas();
    let drawn = shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) => Some(Drawn {
                text: text.galley.text().to_string(),
                rect: egui::Rect::from_min_size(text.pos, text.galley.size()),
            }),
            _ => None,
        })
        .collect();
    (result.expect("рисование вернуло результат"), drawn, shapes)
}

/// Рисует трижды — у модала и поповера первый кадр — sizing-pass — и возвращает тексты последнего кадра.
fn texts_of<R>(ctx: &egui::Context, mut draw: impl FnMut(&mut egui::Ui) -> R) -> Vec<Drawn> {
    let mut last = Vec::new();
    for _ in 0..3 {
        last = draw_frame(ctx, Vec::new(), |ui| draw(ui)).1;
    }
    last
}

fn text(drawn: &[Drawn], s: &str) -> bool {
    drawn.iter().any(|d| d.text == s)
}

/// Положение текста по верхнему краю; нет текста — паника с именем.
fn top(drawn: &[Drawn], s: &str) -> f32 {
    drawn
        .iter()
        .find(|d| d.text == s)
        .map_or_else(|| panic!("«{s}» не нарисован"), |d| d.rect.top())
}

fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::default(),
    }
}

#[test]
fn exit_question_is_drawn_with_its_buttons() {
    let ctx = egui::Context::default();
    for (question, confirm) in [
        (ExitQuestion::LeaveRoom, "Выйти"),
        (ExitQuestion::ToServers, "Выйти"),
        (ExitQuestion::LeaveServer, "Выйти"),
        (ExitQuestion::SignOut, "Выйти"),
        (ExitQuestion::CloseWindow, "Остановить запись и выйти"),
    ] {
        let drawn = texts_of(&ctx, |ui| {
            let _ = show_exit_question(ui.ctx(), question);
        });
        assert!(
            text(&drawn, "Остановить запись и выйти из комнаты?"),
            "{question:?}: текст вопроса"
        );
        assert!(text(&drawn, confirm) && text(&drawn, "Отмена"), "{question:?}: кнопки");
    }
    // Без клика решения нет.
    let (answer, _, _) = draw_frame(&ctx, Vec::new(), |ui| {
        show_exit_question(ui.ctx(), ExitQuestion::LeaveRoom)
    });
    assert_eq!(answer, None);
}

/// Клик по кнопке вопроса о выходе: sizing-pass модала, затем нажатие и
/// отпускание в центре текста кнопки — вердикт последнего кадра.
fn click_exit(ctx: &egui::Context, question: ExitQuestion, label: &str) -> Option<bool> {
    for _ in 0..2 {
        let _ = draw_frame(ctx, Vec::new(), |ui| {
            let _ = show_exit_question(ui.ctx(), question);
        });
    }
    let ((), drawn, _) = draw_frame(ctx, Vec::new(), |ui| {
        let _ = show_exit_question(ui.ctx(), question);
    });
    let target = drawn
        .iter()
        .find(|d| d.text == label)
        .map_or_else(|| panic!("«{label}» не нарисован"), |d| d.rect.center());
    let _ = draw_frame(ctx, vec![press(target, true)], |ui| {
        show_exit_question(ui.ctx(), question)
    });
    let (answer, _, _) = draw_frame(ctx, vec![press(target, false)], |ui| {
        show_exit_question(ui.ctx(), question)
    });
    answer
}

#[test]
fn exit_question_confirm_answers_true() {
    let ctx = egui::Context::default();
    assert_eq!(
        click_exit(&ctx, ExitQuestion::LeaveRoom, "Выйти"),
        Some(true),
        "«Выйти» подтверждает выход"
    );
}

#[test]
fn exit_question_cancel_answers_false() {
    let ctx = egui::Context::default();
    assert_eq!(
        click_exit(&ctx, ExitQuestion::LeaveRoom, "Отмена"),
        Some(false),
        "«Отмена» возвращает в комнату без выхода"
    );
}

fn microphones() -> Vec<Device> {
    vec![Device {
        id: "m1".to_string(),
        name: "Микрофон (Logitech USB)".to_string(),
    }]
}

fn outputs() -> Vec<Device> {
    vec![Device {
        id: "s1".to_string(),
        name: "Динамики (Realtek)".to_string(),
    }]
}

fn devices<'a>(microphone_on: bool, microphones: &'a [Device], outputs: &'a [Device]) -> Devices<'a> {
    Devices {
        microphones,
        outputs,
        microphone: Some("m1"),
        output: None,
        enhanced: true,
        level: 0.4,
        microphone_on,
    }
}

/// Один кадр: «▾» внизу окна, поповер — над ним. Возвращает действия и тексты.
fn draw_devices(
    ctx: &egui::Context,
    state: Devices<'_>,
    events: Vec<egui::Event>,
    open: &mut bool,
) -> (Vec<DialogAction>, Vec<Drawn>) {
    let (actions, drawn, _) = draw_frame(ctx, events, |ui| {
        let mut actions = Vec::new();
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
            // «▾» — по центру внизу; поповер открывается над ним.
            let (_, anchor) = ui.allocate_exact_size(egui::vec2(26.0, 40.0), egui::Sense::click());
            actions = show_devices(&anchor, open, state);
        });
        actions
    });
    (actions, drawn)
}

fn devices_texts(ctx: &egui::Context, state: Devices<'_>) -> (Vec<DialogAction>, Vec<Drawn>) {
    let mut open = true;
    for _ in 0..2 {
        let _ = draw_devices(ctx, state, Vec::new(), &mut open);
    }
    draw_devices(ctx, state, Vec::new(), &mut open)
}

fn click_devices(ctx: &egui::Context, state: Devices<'_>, label: &str) -> Vec<DialogAction> {
    let mut open = true;
    let (_, drawn) = devices_texts(ctx, state);
    let target = drawn
        .iter()
        .find(|d| d.text == label)
        .map_or_else(|| panic!("«{label}» не нарисован"), |d| d.rect.center());
    let _ = draw_devices(ctx, state, vec![press(target, true)], &mut open);
    draw_devices(ctx, state, vec![press(target, false)], &mut open).0
}

#[test]
fn devices_popover_lists_devices_and_one_checkbox() {
    let ctx = egui::Context::default();
    let microphones = microphones();
    let outputs = outputs();
    let state = devices(true, &microphones, &outputs);
    let (_, drawn) = devices_texts(&ctx, state);
    assert!(
        top(&drawn, "Микрофон") < top(&drawn, "Микрофон (Logitech USB)"),
        "список под своим заголовком"
    );
    assert!(
        top(&drawn, "Микрофон (Logitech USB)") < top(&drawn, "Уровень сигнала"),
        "уровень между списками"
    );
    assert!(
        top(&drawn, "Уровень сигнала") < top(&drawn, "Выход")
            && top(&drawn, "Выход") < top(&drawn, "Динамики (Realtek)")
    );
    assert!(
        top(&drawn, "Динамики (Realtek)") < top(&drawn, "Улучшенное шумоподавление"),
        "галочка — в конце"
    );
    // Одна галочка (решение 20): отдельной «Шумоподавление» и запасных строк нет.
    assert!(!text(&drawn, "Шумоподавление"), "отдельной галочки RNNoise нет");
    assert!(
        !drawn.iter().any(|d| d.text.contains("встроенное")),
        "запасной строки нет"
    );
}

#[test]
fn off_microphone_disables_the_checkbox_and_names_itself() {
    let ctx = egui::Context::default();
    let microphones = microphones();
    let outputs = outputs();
    let off = devices(false, &microphones, &outputs);
    let (_, drawn) = devices_texts(&ctx, off);
    assert!(text(&drawn, "Микрофон выключен"), "вместо «Уровень сигнала»");
    assert!(!text(&drawn, "Уровень сигнала"));
    // Клик по неактивной галочке ничего не переключает; у включённого микрофона — переключает.
    assert_eq!(
        click_devices(&ctx, off, "Улучшенное шумоподавление"),
        Vec::<DialogAction>::new()
    );
    let on = devices(true, &microphones, &outputs);
    assert_eq!(
        click_devices(&ctx, on, "Улучшенное шумоподавление"),
        vec![DialogAction::ToggleEnhanced]
    );
    // Пункт списка выбирает устройство.
    assert_eq!(
        click_devices(&ctx, on, "Динамики (Realtek)"),
        vec![DialogAction::SelectOutput("s1".to_string())]
    );
}
