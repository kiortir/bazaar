//! Тесты «Что показать»: машина `SourcePicker` и рисование диалога.
use crate::share::capture::{CaptureKind, CaptureTarget};

use super::*;

fn monitor() -> CaptureTarget {
    CaptureTarget {
        kind: CaptureKind::Screen,
        id: 1,
        label: "Монитор 1".to_string(),
    }
}

fn window() -> CaptureTarget {
    CaptureTarget {
        kind: CaptureKind::Window,
        id: 7,
        label: "Документ — Word".to_string(),
    }
}

#[test]
fn picker_opens_lists_and_confirms_the_choice() {
    let mut picker = SourcePicker::default();
    assert!(picker.is_closed());
    // Закрытому диалогу поздний список ничего не открывает.
    picker.listed(Ok(vec![monitor()]));
    assert!(picker.is_closed());
    picker.open();
    assert_eq!(picker.state, Picker::Loading);
    picker.listed(Ok(vec![window(), monitor()]));
    // Мониторы идут первыми, независимо от порядка захватчика.
    let Picker::Listed {
        sources, chosen, error, ..
    } = &picker.state
    else {
        panic!("список показан")
    };
    assert_eq!(sources.as_slice(), &[monitor(), window()], "мониторы первыми");
    assert!(chosen.is_none() && error.is_none(), "ничего не выбрано, причины нет");
    assert_eq!(picker.confirm(), None, "ничего не выбрано — показ не начинается");
    picker.choose(&monitor());
    assert_eq!(
        picker.confirm(),
        Some(monitor()),
        "«Показывать» отдаёт источник и закрывает диалог"
    );
    assert!(picker.is_closed());
}

#[test]
fn failed_start_reopens_the_picker_with_the_reason() {
    let mut picker = SourcePicker::default();
    picker.open();
    picker.listed(Ok(vec![monitor()]));
    picker.choose(&monitor());
    assert_eq!(picker.confirm(), Some(monitor()));
    picker.failed("захватчик не смог начать захват".to_string());
    assert_eq!(
        picker.state,
        Picker::Listed {
            sources: vec![monitor()],
            chosen: Some(monitor()),
            error: Some("захватчик не смог начать захват".to_string()),
        }
    );
    // «Отмена» закрывает диалог и снимает причину.
    picker.close();
    assert!(picker.is_closed());
    // Неудача без прошлого показа (диалог не открывали) ничего не открывает.
    let mut fresh = SourcePicker::default();
    fresh.failed("тик".to_string());
    assert!(fresh.is_closed());
}

#[test]
fn picker_reports_what_cannot_be_shown() {
    let mut picker = SourcePicker::default();
    picker.open();
    picker.listed(Err("захват экрана недоступен на этой системе".to_string()));
    assert_eq!(
        picker.state,
        Picker::Failed("захват экрана недоступен на этой системе".to_string())
    );
    let mut picker = SourcePicker::default();
    picker.open();
    picker.listed(Ok(Vec::new()));
    assert!(matches!(&picker.state, Picker::Listed { sources, .. } if sources.is_empty()));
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

fn key(key: egui::Key) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::default(),
    }
}

/// «Нажимает» на текст `label` в открытом «Что показать»; возвращает результат кадра с отпусканием.
fn click(ctx: &egui::Context, picker: &mut SourcePicker, label: &str) -> Option<CaptureTarget> {
    let drawn = texts_of(ctx, |ui| {
        let _ = show_what_to_show(ui.ctx(), picker);
    });
    let target = drawn
        .iter()
        .find(|d| d.text == label)
        .map_or_else(|| panic!("«{label}» не нарисован"), |d| d.rect.center());
    let _ = draw_frame(ctx, vec![press(target, true)], |ui| show_what_to_show(ui.ctx(), picker)).0;
    draw_frame(ctx, vec![press(target, false)], |ui| {
        show_what_to_show(ui.ctx(), picker)
    })
    .0
}

fn listed(picker: &mut SourcePicker, sources: Vec<CaptureTarget>) {
    picker.open();
    picker.listed(Ok(sources));
}

#[test]
fn what_to_show_lists_monitors_then_windows() {
    let ctx = egui::Context::default();
    let mut picker = SourcePicker::default();
    listed(&mut picker, vec![window(), monitor()]);
    let drawn = texts_of(&ctx, |ui| {
        let _ = show_what_to_show(ui.ctx(), &mut picker);
    });
    assert!(top(&drawn, "Мониторы") < top(&drawn, "Монитор 1"), "сначала мониторы");
    assert!(
        top(&drawn, "Монитор 1") < top(&drawn, "Окна") && top(&drawn, "Окна") < top(&drawn, "Документ — Word"),
        "потом окна"
    );
    assert!(text(&drawn, "Что показать"));
    assert!(text(&drawn, "Участники увидят только выбранный экран или окно"));
    assert!(text(&drawn, "Отмена") && text(&drawn, "Показывать"));
}

#[test]
fn what_to_show_names_why_nothing_can_be_shown() {
    let ctx = egui::Context::default();
    let mut picker = SourcePicker::default();
    picker.open();
    picker.listed(Err("захват экрана недоступен на этой системе".to_string()));
    let drawn = texts_of(&ctx, |ui| {
        let _ = show_what_to_show(ui.ctx(), &mut picker);
    });
    assert!(text(
        &drawn,
        "Захват экрана недоступен: захват экрана недоступен на этой системе"
    ));
    assert!(text(&drawn, "Отмена"));

    let mut picker = SourcePicker::default();
    listed(&mut picker, Vec::new());
    let drawn = texts_of(&ctx, |ui| {
        let _ = show_what_to_show(ui.ctx(), &mut picker);
    });
    assert!(text(&drawn, "Не найдено ни одного монитора или окна"));

    // Показ не начался: диалог снова открыт с причиной и прежним списком.
    let mut picker = SourcePicker::default();
    listed(&mut picker, vec![monitor()]);
    picker.choose(&monitor());
    assert_eq!(picker.confirm(), Some(monitor()));
    picker.failed("захватчик не смог начать захват".to_string());
    let drawn = texts_of(&ctx, |ui| {
        let _ = show_what_to_show(ui.ctx(), &mut picker);
    });
    assert!(
        text(
            &drawn,
            "Не удалось начать показ экрана: захватчик не смог начать захват"
        ),
        "причина — в диалоге"
    );
    assert!(
        text(&drawn, "Монитор 1"),
        "список на месте: есть из чего выбрать другой источник"
    );
}

#[test]
fn share_starts_only_by_show_button_or_enter() {
    let ctx = egui::Context::default();
    // Клик по источнику выбирает его — показ не начинается.
    let mut picker = SourcePicker::default();
    listed(&mut picker, vec![monitor()]);
    assert_eq!(
        click(&ctx, &mut picker, "Монитор 1"),
        None,
        "выбор источника сам по себе показ не начинает"
    );
    assert!(matches!(&picker.state, Picker::Listed { chosen: Some(_), .. }));
    // «Показывать» с выбранным источником начинает показ и закрывает диалог.
    assert_eq!(click(&ctx, &mut picker, "Показывать"), Some(monitor()));
    assert!(picker.is_closed());
    // Без выбора «Показывать» недоступна.
    let mut picker = SourcePicker::default();
    listed(&mut picker, vec![monitor()]);
    assert_eq!(click(&ctx, &mut picker, "Показывать"), None);
    assert!(!picker.is_closed());
    // «Отмена» закрывает без показа.
    assert_eq!(click(&ctx, &mut picker, "Отмена"), None);
    assert!(picker.is_closed());
}

#[test]
fn enter_after_a_choice_starts_the_share_and_escape_closes() {
    let ctx = egui::Context::default();
    let mut picker = SourcePicker::default();
    listed(&mut picker, vec![monitor()]);
    picker.choose(&monitor());
    let _ = texts_of(&ctx, |ui| {
        let _ = show_what_to_show(ui.ctx(), &mut picker);
    });
    let (started, _, _) = draw_frame(&ctx, vec![key(egui::Key::Enter)], |ui| {
        show_what_to_show(ui.ctx(), &mut picker)
    });
    assert_eq!(started, Some(monitor()));
    assert!(picker.is_closed());

    let mut picker = SourcePicker::default();
    listed(&mut picker, vec![monitor()]);
    picker.choose(&monitor());
    let _ = texts_of(&ctx, |ui| {
        let _ = show_what_to_show(ui.ctx(), &mut picker);
    });
    let (started, _, _) = draw_frame(&ctx, vec![key(egui::Key::Escape)], |ui| {
        show_what_to_show(ui.ctx(), &mut picker)
    });
    assert_eq!(started, None);
    assert!(picker.is_closed(), "Esc закрывает диалог без показа");
}

// ---- миниатюры (OW-7) ----

fn thumb(width: u32, height: u32) -> egui::ColorImage {
    egui::ColorImage::filled(
        [width as usize, height as usize],
        egui::Color32::from_rgb(0x5B, 0xAA, 0xF2),
    )
}

#[test]
fn thumbnail_applies_to_its_source_and_stale_is_dropped() {
    let mut picker = SourcePicker::default();
    listed(&mut picker, vec![monitor(), window()]);
    // Источника нет в списке — миниатюра устарела, отбрасывается.
    picker.thumbnail(CaptureKind::Screen, 99, thumb(4, 4));
    picker.thumbnail(CaptureKind::Screen, 1, thumb(4, 4));
    assert_eq!(picker.thumbs.len(), 1, "чужая миниатюра отброшена, своя добавлена");
    // Повторная для того же источника заменяется, не дублируется.
    picker.thumbnail(CaptureKind::Screen, 1, thumb(8, 8));
    assert_eq!(picker.thumbs.len(), 1);
    assert_eq!(picker.thumbs[0].2.size, [8, 8]);
    // Закрытый диалог миниатюр не принимает.
    picker.close();
    picker.thumbnail(CaptureKind::Window, 7, thumb(4, 4));
    assert!(picker.is_closed());
    // Новое открытие — новая генерация: миниатюры не переносятся.
    picker.open();
    picker.listed(Ok(vec![monitor()]));
    assert!(picker.thumbs.is_empty(), "переоткрытие сбрасывает миниатюры");
}

#[test]
fn thumbnail_survives_a_failed_share_reopen() {
    // Показ не начался: диалог открывается снова с тем же списком — миниатюры остаются.
    let mut picker = SourcePicker::default();
    listed(&mut picker, vec![monitor()]);
    picker.thumbnail(CaptureKind::Screen, 1, thumb(4, 4));
    picker.choose(&monitor());
    assert_eq!(picker.confirm(), Some(monitor()));
    picker.failed("захватчик не смог начать захват".to_string());
    assert_eq!(picker.thumbs.len(), 1, "миниатюры пережили переоткрытие после отказа");
}

/// Прямоугольник с текстурой среди фигур кадра.
fn image_rect(shapes: &[egui::epaint::ClippedShape]) -> Option<egui::Rect> {
    shapes.iter().find_map(|clipped| match &clipped.shape {
        egui::Shape::Rect(rect) if rect.fill_texture_id() != egui::TextureId::default() => Some(rect.rect),
        _ => None,
    })
}

#[test]
fn thumbnail_draws_a_picture_tile_and_a_click_selects_it() {
    let ctx = egui::Context::default();
    let mut picker = SourcePicker::default();
    listed(&mut picker, vec![monitor()]);
    picker.thumbnail(CaptureKind::Screen, 1, thumb(20, 12));
    let mut drawn_last = Vec::new();
    let mut shapes_last = Vec::new();
    for _ in 0..3 {
        let ((), drawn, shapes) = draw_frame(&ctx, Vec::new(), |ui| {
            let _ = show_what_to_show(ui.ctx(), &mut picker);
        });
        drawn_last = drawn;
        shapes_last = shapes;
    }
    assert!(text(&drawn_last, "Монитор 1"), "имя источника — подпись плитки");
    let image = image_rect(&shapes_last).expect("миниатюра нарисована картинкой");
    assert_eq!(
        (image.width(), image.height()),
        (20.0, 12.0),
        "картинка — в размере готовой миниатюры"
    );
    // Клик по подписи плитки выбирает источник, показ не начинается.
    assert_eq!(click(&ctx, &mut picker, "Монитор 1"), None);
    assert!(matches!(&picker.state, Picker::Listed { chosen: Some(_), .. }));
}

#[test]
fn source_without_a_thumbnail_draws_the_placeholder() {
    // Диалог не ждёт картинок: источник без миниатюры — подложка с именем.
    let ctx = egui::Context::default();
    let mut picker = SourcePicker::default();
    listed(&mut picker, vec![window()]);
    let mut drawn_last = Vec::new();
    let mut shapes_last = Vec::new();
    for _ in 0..3 {
        let ((), drawn, shapes) = draw_frame(&ctx, Vec::new(), |ui| {
            let _ = show_what_to_show(ui.ctx(), &mut picker);
        });
        drawn_last = drawn;
        shapes_last = shapes;
    }
    assert!(text(&drawn_last, "Документ — Word"), "имя на подложке");
    assert!(image_rect(&shapes_last).is_none(), "картинок нет — плитка-подложка");
}
