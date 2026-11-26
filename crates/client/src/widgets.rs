//! Виджеты входа и лобби: кнопки, поля, аватары, значки и индикатор уровня.
//!
//! Все виджеты рисуются поверх палитры 7.1 (`theme::*`); экраны задач 7–9
//! собирают из них формы и шапки.

use crate::theme;
use egui::{Color32, FontId, RichText, Sense, Stroke, StrokeKind, WidgetText};

/// Кнопка-действие («Войти», «Создать»): слоновая кость, тёмный текст, радиус 10.
pub fn primary_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(WidgetText::from(text).color(theme::IVORY_TEXT))
            .fill(theme::IVORY)
            .corner_radius(10.0),
    )
}

/// Обычная кнопка: фон поверхности, радиус 10.
pub fn button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(egui::Button::new(WidgetText::from(text)).fill(theme::SURFACE).corner_radius(10.0))
}

/// Компактная кнопка с мелким текстом 12 px.
pub fn small_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(WidgetText::from(text).size(12.0))
            .fill(theme::SURFACE)
            .corner_radius(10.0),
    )
}

/// Кнопка-ссылка («Назад», «Повторить»): приглушённый текст, вид — как `ui.link`.
pub fn link_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.link(WidgetText::from(text).color(theme::TEXT_SECONDARY))
}

/// Поле ввода с подписью 13 px над ним; фон поля — `FIELD`, радиус 6.
pub fn field(
    ui: &mut egui::Ui,
    label: &str,
    hint: Option<&str>,
    id_salt: &str,
    value: &mut String,
) -> egui::Response {
    ui.label(RichText::new(label).small().color(theme::TEXT_TERTIARY));
    let response = ui.add(
        egui::TextEdit::singleline(value)
            .hint_text(hint.unwrap_or_default().to_owned())
            .id_salt(id_salt)
            .text_color(theme::TEXT)
            // Своя рамка вместо стандартной: фон `FIELD` и радиус 6 по сетке 7.3.
            .frame(
                egui::Frame::new()
                    .fill(theme::FIELD)
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::symmetric(8, 6)),
            )
            // Поле на всю ширину: из доступного вычитаются внутренние поля рамки (8 + 8),
            // иначе внешняя рамка вылезает за отведённое место.
            .desired_width(ui.available_width() - 16.0),
    );
    // Своя рамка поля перекрывает штатное кольцо фокуса, поэтому рисуем его сами:
    // 2 px слоновой кости по 7.6, вровень с радиусом поля.
    if response.has_focus() {
        ui.painter()
            .rect_stroke(response.rect, 6.0, Stroke::new(2.0, theme::IVORY), StrokeKind::Inside);
    }
    response
}

/// Строка состояния 13 px; спиннер — когда ожидание ещё крутится.
/// Кнопку «Повторить» рядом дорисовывает сам экран через `link_button`.
pub fn status_row(ui: &mut egui::Ui, spinner: bool, text: &str) {
    ui.horizontal(|ui| {
        if spinner {
            ui.add(egui::Spinner::new().size(14.0));
        }
        ui.label(RichText::new(text).small().color(theme::TEXT_TERTIARY));
    });
}

/// Аватар участника: инициал на пастельном диске цвета по identity.
pub fn avatar(ui: &mut egui::Ui, name: &str, identity: &str, size: f32) -> egui::Response {
    disk(ui, name, size, avatar_color(identity), theme::IVORY_TEXT)
}

/// Знак сервера: инициал на диске `RAISED`.
pub fn server_badge(ui: &mut egui::Ui, name: &str, size: f32) -> egui::Response {
    disk(ui, name, size, theme::RAISED, theme::TEXT_TERTIARY_RAISED)
}

/// Диск с инициалом: общий расклад аватара и знака сервера.
fn disk(
    ui: &mut egui::Ui,
    name: &str,
    size: f32,
    disk_color: Color32,
    text_color: Color32,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), Sense::hover());
    let painter = ui.painter();
    painter.circle_filled(rect.center(), size * 0.5, disk_color);
    // Первая буква имени, заглавная; пустое имя — знак вопроса.
    let initial = name
        .chars()
        .next()
        .map_or_else(|| "?".to_owned(), |c| c.to_uppercase().to_string());
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        initial,
        FontId::proportional(size * 0.42),
        text_color,
    );
    response
}

/// Перечёркнутый микрофон фигурами: капсула, дуга-держатель, ножка,
/// диагональная черта. Линии одной толщины — 2 логических px.
pub fn mic_off_icon(painter: &egui::Painter, center: egui::Pos2, size: f32, color: Color32) {
    let stroke = Stroke::new(2.0, color);
    // Капсула: узкий скруглённый прямоугольник над центром, радиус — половина ширины.
    let half_width = size * 0.18;
    let capsule_center = egui::pos2(center.x, center.y - size * 0.17);
    painter.add(egui::Shape::rect_filled(
        egui::Rect::from_center_size(capsule_center, egui::vec2(half_width * 2.0, size * 0.5)),
        half_width,
        color,
    ));
    // Дуга-держатель: полукруг вокруг низа капсулы, от правого края к левому.
    let holder_center = egui::pos2(capsule_center.x, capsule_center.y + size * 0.25);
    let holder_radius = half_width + size * 0.07;
    let arc: Vec<egui::Pos2> = (0..=12)
        .map(|i| {
            let angle = core::f32::consts::PI * i as f32 / 12.0;
            egui::pos2(
                holder_center.x + holder_radius * angle.cos(),
                holder_center.y + holder_radius * angle.sin(),
            )
        })
        .collect();
    painter.line(arc, stroke);
    // Ножка: от низа дуги вниз.
    painter.line_segment(
        [egui::pos2(center.x, holder_center.y + holder_radius), egui::pos2(center.x, center.y + size * 0.4)],
        stroke,
    );
    // Диагональная черта «выключено»: из левого верхнего угла в правый нижний.
    let offset = egui::vec2(size * 0.42, size * 0.42);
    painter.line_segment([center - offset, center + offset], stroke);
}

/// Индикатор уровня микрофона: рамка `LINE`, заливка `GREEN` на `level` ширины.
/// `enabled == false` — рамка остаётся пустой.
pub fn level_bar(ui: &mut egui::Ui, level: f32, enabled: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 6.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_stroke(rect, 3.0, Stroke::new(1.0, theme::LINE), StrokeKind::Inside);
    if enabled {
        let inner = rect.shrink(2.0);
        let width = inner.width() * level.clamp(0.0, 1.0);
        if width > 0.0 {
            painter.rect_filled(
                egui::Rect::from_min_size(inner.left_top(), egui::vec2(width, inner.height())),
                2.0,
                theme::GREEN,
            );
        }
    }
}

/// Русские склонения: 1 → one, 2–4 → few, 5–20 → many (11–14 тоже many) и т. д.
pub fn plural<'a>(n: usize, one: &'a str, few: &'a str, many: &'a str) -> &'a str {
    let rem10 = n % 10;
    let rem100 = n % 100;
    if rem10 == 1 && rem100 != 11 {
        one
    } else if (2..=4).contains(&rem10) && !(12..=14).contains(&rem100) {
        few
    } else {
        many
    }
}

/// Цвет аватара по identity: сумма байтов, остаток от 8; пустой identity — первый цвет.
pub fn avatar_color(identity: &str) -> Color32 {
    let index =
        if identity.is_empty() { 0 } else { identity.bytes().map(usize::from).sum::<usize>() % theme::AVATAR_COLORS.len() };
    theme::AVATAR_COLORS[index]
}

/// Уровень кадра: RMS в дБFS, −60…0 → 0…1, кламп сверху; тишина — ноль.
pub fn frame_level(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 =
        samples.iter().map(|s| { let v = f64::from(*s) / 32_768.0; v * v }).sum();
    let rms = (sum / samples.len() as f64).sqrt();
    if rms <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * rms.log10();
    ((db + 60.0) / 60.0).clamp(0.0, 1.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plural_picks_the_ru_form() {
        assert_eq!(plural(1, "человек", "человека", "человек"), "человек");
        assert_eq!(plural(2, "человек", "человека", "человек"), "человека");
        assert_eq!(plural(5, "человек", "человека", "человек"), "человек");
        assert_eq!(plural(11, "человек", "человека", "человек"), "человек");
        assert_eq!(plural(14, "человек", "человека", "человек"), "человек");
        assert_eq!(plural(22, "человек", "человека", "человек"), "человека");
    }

    #[test]
    fn avatar_color_is_stable_per_identity_and_within_the_palette() {
        let a = avatar_color("identity-a");
        assert_eq!(a, avatar_color("identity-a"));
        assert!(theme::AVATAR_COLORS.contains(&a), "{a:?} не из восьми пастельных");
        assert_eq!(avatar_color(""), theme::AVATAR_COLORS[0], "пустой identity — первый цвет");
    }

    #[test]
    fn level_is_zero_for_silence_and_full_for_loud_frames() {
        assert_eq!(frame_level(&[0i16; 480]), 0.0, "тишина — ноль");
        let loud: Vec<i16> = (0..480).map(|i| if i % 2 == 0 { 32_767 } else { -32_768 }).collect();
        assert!((frame_level(&loud) - 1.0).abs() < 0.01, "полный размах — единица");
        // −30 дБFS: примерно половина шкалы (−60…0 дБ).
        let amp = (10f32.powf(-30.0 / 20.0) * 32_768.0) as i16;
        let mid: Vec<i16> = std::iter::repeat_n(amp, 480).collect();
        let level = frame_level(&mid);
        assert!(level > 0.35 && level < 0.65, "−30 дБ → середина шкалы, а не {level}");
    }
}
