//! Виджеты входа и лобби: кнопки, поля, аватары, значки и индикатор уровня.
//!
//! Все виджеты рисуются поверх палитры 7.1 (`theme::*`); экраны задач 7–9
//! собирают из них формы и шапки.

#![expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "координаты интерфейса: пересчёты px↔points, доли дуг значков и тестовые амплитуды намеренны, значения в диапазоне макета"
)]

use std::time::Duration;

use crate::ui::theme;
use egui::{Color32, FontId, RichText, Sense, Stroke, StrokeKind, WidgetText};

/// Единый горизонтальный отступ содержимого кастомных строк от их краёв (строка сервера,
/// шапка сервера, строка комнаты, строка пользователя, строка участника). Подсветка
/// наведения и активная подложка остаются на всю строку — содержимое не прилипает к краям.
pub(crate) const ROW_INSET: f32 = 12.0;

/// Кнопка-действие («Войти», «Создать»): слоновая кость, тёмный текст, радиус 10.
pub(crate) fn primary_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(WidgetText::from(text).color(theme::IVORY_TEXT))
            .fill(theme::IVORY)
            .corner_radius(10.0),
    )
}

/// Главная кнопка с доступностью («Присоединиться», «Создать», «Показывать»).
pub(crate) fn primary_button_on(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(WidgetText::from(text).color(theme::IVORY_TEXT))
            .fill(theme::IVORY)
            .corner_radius(10.0),
    )
}

/// Обычная кнопка: фон поверхности, радиус 10.
pub(crate) fn button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(WidgetText::from(text))
            .fill(theme::SURFACE)
            .corner_radius(10.0),
    )
}

/// Компактная кнопка с мелким текстом 12 px.
pub(crate) fn small_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(WidgetText::from(text).size(12.0))
            .fill(theme::SURFACE)
            .corner_radius(10.0),
    )
}

/// Кнопка-ссылка («Назад», «Повторить»): приглушённый текст, вид — как `ui.link`.
pub(crate) fn link_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.link(WidgetText::from(text).color(theme::TEXT_SECONDARY))
}

/// Поле ввода с подписью 13 px над ним; фон поля — `FIELD`, радиус 6.
pub(crate) fn field(
    ui: &mut egui::Ui,
    label: &str,
    hint: Option<&str>,
    id_salt: &str,
    value: &mut String,
) -> egui::Response {
    let label_response = ui.label(RichText::new(label).small().color(theme::TEXT_TERTIARY));
    let response = ui
        .add(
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
        )
        // Подпись над полем — его доступное имя: поля без подсказки («Ссылка на
        // сервер», секрет и адрес в диалоге 5.6) иначе недостижимы для экранного
        // диктора и не проходят проверку доступности приёмки.
        .labelled_by(label_response.id);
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
pub(crate) fn status_row(ui: &mut egui::Ui, spinner: bool, text: &str) {
    ui.horizontal(|ui| {
        if spinner {
            ui.add(egui::Spinner::new().size(14.0));
        }
        ui.label(RichText::new(text).small().color(theme::TEXT_TERTIARY));
    });
}

/// Аватар участника: инициал на пастельном диске цвета по identity.
pub(crate) fn avatar(ui: &mut egui::Ui, name: &str, identity: &str, size: f32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), Sense::hover());
    disk_at(ui.painter(), rect, name, avatar_color(identity), theme::IVORY_TEXT);
    response
}

/// Знак сервера: инициал на диске `RAISED`.
pub(crate) fn server_badge(ui: &mut egui::Ui, name: &str, size: f32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), Sense::hover());
    disk_at(ui.painter(), rect, name, theme::RAISED, theme::TEXT_TERTIARY_RAISED);
    response
}

/// Аватар с кольцом говорящего (6.1). `ring` — прозрачность кольца 0…1 (`speaking_ring`);
/// `background` — цвет поверхности вокруг: им рисуется отступ между диском и кольцом.
pub(crate) fn avatar_ring(
    ui: &mut egui::Ui,
    name: &str,
    identity: &str,
    size: f32,
    ring: f32,
    background: Color32,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), Sense::hover());
    if ring > 0.0 {
        let painter = ui.painter();
        painter.circle_stroke(
            rect.center(),
            size * 0.5 + 3.5,
            Stroke::new(3.0, theme::GREEN.gamma_multiply(ring)),
        );
        painter.circle_stroke(rect.center(), size * 0.5 + 1.0, Stroke::new(2.0, background));
    }
    disk_at(ui.painter(), rect, name, avatar_color(identity), theme::IVORY_TEXT);
    response
}

/// Прозрачность кольца говорящего: 180 мс на переход (7.5); при «уменьшить движение» — сразу 0 или 1.
pub(crate) fn speaking_ring(ctx: &egui::Context, scope: &'static str, identity: &str, speaking: bool) -> f32 {
    if theme::reduced_motion() {
        return if speaking { 1.0 } else { 0.0 };
    }
    ctx.animate_bool_with_time(egui::Id::unique((scope, identity)), speaking, 0.18)
}

/// Значок выключенного микрофона на аватаре строки участника: диск справа снизу (5.3).
pub(crate) fn mic_off_badge(painter: &egui::Painter, avatar: egui::Rect) {
    let center = egui::pos2(avatar.right() - 5.5, avatar.bottom() - 5.5);
    painter.circle_filled(center, 8.5, theme::SIDEBAR);
    mic_off_icon(painter, center, 11.0, theme::TEXT_SECONDARY);
}

/// Красная точка записи на аватаре строки участника: диск слева снизу (6.3).
pub(crate) fn record_badge(painter: &egui::Painter, avatar: egui::Rect) {
    let center = egui::pos2(avatar.left() + 5.5, avatar.bottom() - 5.5);
    painter.circle_filled(center, 8.5, theme::SIDEBAR);
    painter.circle_filled(center, 4.5, theme::RED);
}

/// Диск с инициалом в заданном прямоугольнике: общий расклад аватара и знака сервера.
fn disk_at(painter: &egui::Painter, rect: egui::Rect, name: &str, disk_color: Color32, text_color: Color32) {
    painter.circle_filled(rect.center(), rect.width() * 0.5, disk_color);
    // Первая буква имени, заглавная; пустое имя — знак вопроса.
    let initial = name
        .chars()
        .next()
        .map_or_else(|| "?".to_owned(), |c| c.to_uppercase().to_string());
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        initial,
        FontId::proportional(rect.width() * 0.42),
        text_color,
    );
}

/// Галочка: две линии «крылом». Цвет — цвет значка (у выбранного пункта — слоновая кость).
pub(crate) fn check_mark(painter: &egui::Painter, center: egui::Pos2, color: Color32) {
    painter.line(
        vec![
            egui::pos2(center.x - 4.0, center.y),
            egui::pos2(center.x - 1.0, center.y + 3.0),
            egui::pos2(center.x + 4.0, center.y - 3.0),
        ],
        Stroke::new(2.0, color),
    );
}

/// Таймер записи «мм:сс» от старта (6.3). Минуты не обнуляются на часе — как в прототипе.
pub(crate) fn clock(elapsed: Duration) -> String {
    format!("{:02}:{:02}", elapsed.as_secs() / 60, elapsed.as_secs() % 60)
}

/// Перечёркнутый микрофон фигурами: капсула, дуга-держатель, ножка,
/// диагональная черта. Линии одной толщины — 2 логических px.
pub(crate) fn mic_off_icon(painter: &egui::Painter, center: egui::Pos2, size: f32, color: Color32) {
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
        [
            egui::pos2(center.x, holder_center.y + holder_radius),
            egui::pos2(center.x, center.y + size * 0.4),
        ],
        stroke,
    );
    // Диагональная черта «выключено»: из левого верхнего угла в правый нижний.
    let offset = egui::vec2(size * 0.42, size * 0.42);
    painter.line_segment([center - offset, center + offset], stroke);
}

/// Индикатор уровня микрофона: фон `SURFACE`, рамка `LINE`, заливка `GREEN` на `level`
/// ширины. `enabled == false` — рамка остаётся пустой.
pub(crate) fn level_bar(ui: &mut egui::Ui, level: f32, enabled: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 6.0), Sense::hover());
    let painter = ui.painter();
    // Фон чуть светлее `MAIN`: шкала читается как шкала и на тишине, а не как пустая
    // полоска вёрстки рядом с селектами.
    painter.rect_filled(rect, 3.0, theme::SURFACE);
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
pub(crate) fn plural<'a>(n: usize, one: &'a str, few: &'a str, many: &'a str) -> &'a str {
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
pub(crate) fn avatar_color(identity: &str) -> Color32 {
    let index = if identity.is_empty() {
        0
    } else {
        identity.bytes().map(usize::from).sum::<usize>() % theme::AVATAR_COLORS.len()
    };
    theme::AVATAR_COLORS[index]
}

/// Уровень кадра: RMS в `дБFS`, −60…0 → 0…1, кламп сверху; тишина — ноль.
pub(crate) fn frame_level(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples
        .iter()
        .map(|s| {
            let v = f64::from(*s) / 32_768.0;
            v * v
        })
        .sum();
    let rms = (sum / samples.len() as f64).sqrt();
    if rms <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * rms.log10();
    ((db + 60.0) / 60.0).clamp(0.0, 1.0) as f32
}

/// Значки Lucide (лицензия ISC), одна толщина линии — 2 единицы поля 24×24.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Icon {
    Mic,
    MicOff,
    /// «Показать экран»: монитор со стрелкой вверх.
    MonitorUp,
    /// «Закончить показ»: монитор с крестом.
    MonitorX,
    /// «Смотреть»: монитор с треугольником воспроизведения.
    MonitorPlay,
    /// «Запись»: залитый круг.
    Record,
    /// «Остановить запись»: залитый квадрат.
    Stop,
    LogOut,
    Users,
    Volume,
    ChevronDown,
}

/// Сторона поля, в котором заданы контуры значков.
const ICON_BOX: f32 = 24.0;
const PI: f32 = core::f32::consts::PI;
const HALF_PI: f32 = core::f32::consts::FRAC_PI_2;

/// Часть контура значка в поле 24×24.
enum Part {
    /// Ломаная линия.
    Line(&'static [(f32, f32)]),
    /// Дуга окружности: углы в радианах от оси x, по часовой на экране (ось y вниз).
    Arc {
        center: (f32, f32),
        radius: f32,
        from: f32,
        to: f32,
    },
    /// Круг: контур или залитый.
    Circle {
        center: (f32, f32),
        radius: f32,
        filled: bool,
    },
    /// Скруглённый прямоугольник: контур или залитый.
    Rounded {
        left: f32,
        top: f32,
        width: f32,
        height: f32,
        corner: f32,
        filled: bool,
    },
}

/// Микрофон: капсула, дуга-держатель, ножка.
const MIC: &[Part] = &[
    Part::Rounded {
        left: 9.0,
        top: 2.0,
        width: 6.0,
        height: 12.0,
        corner: 3.0,
        filled: false,
    },
    Part::Arc {
        center: (12.0, 12.0),
        radius: 7.0,
        from: 0.0,
        to: PI,
    },
    Part::Line(&[(12.0, 19.0), (12.0, 22.0)]),
];

/// «Показать экран»: монитор со стрелкой вверх.
const MONITOR_UP: &[Part] = &[
    Part::Rounded {
        left: 2.0,
        top: 3.0,
        width: 20.0,
        height: 14.0,
        corner: 2.0,
        filled: false,
    },
    Part::Line(&[(9.0, 10.0), (12.0, 7.0), (15.0, 10.0)]),
    Part::Line(&[(12.0, 13.0), (12.0, 7.0)]),
    Part::Line(&[(12.0, 17.0), (12.0, 21.0)]),
    Part::Line(&[(8.0, 21.0), (16.0, 21.0)]),
];

/// «Закончить показ»: монитор с крестом.
const MONITOR_X: &[Part] = &[
    Part::Rounded {
        left: 2.0,
        top: 3.0,
        width: 20.0,
        height: 14.0,
        corner: 2.0,
        filled: false,
    },
    Part::Line(&[(14.5, 12.5), (9.5, 7.5)]),
    Part::Line(&[(9.5, 12.5), (14.5, 7.5)]),
    Part::Line(&[(12.0, 17.0), (12.0, 21.0)]),
    Part::Line(&[(8.0, 21.0), (16.0, 21.0)]),
];

/// «Смотреть»: монитор с треугольником воспроизведения.
const MONITOR_PLAY: &[Part] = &[
    Part::Rounded {
        left: 2.0,
        top: 3.0,
        width: 20.0,
        height: 14.0,
        corner: 2.0,
        filled: false,
    },
    Part::Line(&[(10.0, 7.75), (14.8, 10.75), (10.0, 13.75), (10.0, 7.75)]),
    Part::Line(&[(12.0, 17.0), (12.0, 21.0)]),
    Part::Line(&[(8.0, 21.0), (16.0, 21.0)]),
];

/// «Запись»: залитый круг.
const RECORD: &[Part] = &[Part::Circle {
    center: (12.0, 12.0),
    radius: 9.0,
    filled: true,
}];

/// «Остановить запись»: залитый квадрат.
const STOP: &[Part] = &[Part::Rounded {
    left: 4.0,
    top: 4.0,
    width: 16.0,
    height: 16.0,
    corner: 2.0,
    filled: true,
}];

/// «Выйти»: дверь и стрелка.
const LOG_OUT: &[Part] = &[
    Part::Line(&[
        (9.0, 21.0),
        (5.0, 21.0),
        (3.0, 19.0),
        (3.0, 5.0),
        (5.0, 3.0),
        (9.0, 3.0),
    ]),
    Part::Line(&[(16.0, 17.0), (21.0, 12.0), (16.0, 7.0)]),
    Part::Line(&[(21.0, 12.0), (9.0, 12.0)]),
];

/// «Участники»: два силуэта.
const USERS: &[Part] = &[
    Part::Line(&[(16.0, 21.0), (16.0, 19.0)]),
    Part::Arc {
        center: (12.0, 19.0),
        radius: 4.0,
        from: 0.0,
        to: -HALF_PI,
    },
    Part::Line(&[(12.0, 15.0), (6.0, 15.0)]),
    Part::Arc {
        center: (6.0, 19.0),
        radius: 4.0,
        from: -HALF_PI,
        to: -PI,
    },
    Part::Line(&[(2.0, 19.0), (2.0, 21.0)]),
    Part::Circle {
        center: (9.0, 7.0),
        radius: 4.0,
        filled: false,
    },
    Part::Line(&[(22.0, 21.0), (22.0, 19.0)]),
    Part::Arc {
        center: (18.0, 19.0),
        radius: 4.0,
        from: 0.0,
        to: -HALF_PI,
    },
    Part::Line(&[(18.0, 15.0), (17.0, 15.0)]),
    Part::Arc {
        center: (16.0, 7.0),
        radius: 4.0,
        from: -5.0 * PI / 12.0,
        to: 5.0 * PI / 12.0,
    },
];

/// Динамик строки комнаты.
const VOLUME: &[Part] = &[
    Part::Line(&[
        (11.0, 19.3),
        (7.4, 15.8),
        (5.4, 15.0),
        (3.0, 15.0),
        (3.0, 9.0),
        (5.4, 9.0),
        (7.4, 8.2),
        (11.0, 4.7),
        (11.0, 19.3),
    ]),
    Part::Arc {
        center: (16.0, 12.0),
        radius: 3.0,
        from: -HALF_PI,
        to: HALF_PI,
    },
    Part::Arc {
        center: (13.0, 12.0),
        radius: 9.0,
        from: -PI / 4.0,
        to: PI / 4.0,
    },
];

/// Шеврон «▾» у кнопки «Микрофон».
const CHEVRON_DOWN: &[Part] = &[Part::Line(&[(6.0, 9.0), (12.0, 15.0), (18.0, 9.0)])];

/// Геометрия значка в поле 24×24; `MicOff` рисует `mic_off_icon`, у него здесь пусто.
fn geometry(symbol: Icon) -> &'static [Part] {
    match symbol {
        Icon::Mic => MIC,
        Icon::MicOff => &[],
        Icon::MonitorUp => MONITOR_UP,
        Icon::MonitorX => MONITOR_X,
        Icon::MonitorPlay => MONITOR_PLAY,
        Icon::Record => RECORD,
        Icon::Stop => STOP,
        Icon::LogOut => LOG_OUT,
        Icon::Users => USERS,
        Icon::Volume => VOLUME,
        Icon::ChevronDown => CHEVRON_DOWN,
    }
}

/// Точки контура части: линии — как есть, дуги, круги и скругления — девять точек на четверть.
/// Нужна только `outline`, то есть только проверке значков в тестах.
#[cfg(test)]
fn part_points(part: &Part) -> Vec<(f32, f32)> {
    let arc = |center: (f32, f32), radius: f32, from: f32, to: f32| {
        (0..=9)
            .map(|step| {
                let angle = from + (to - from) * step as f32 / 9.0;
                (center.0 + radius * angle.cos(), center.1 + radius * angle.sin())
            })
            .collect::<Vec<_>>()
    };
    match part {
        Part::Line(points) => points.to_vec(),
        Part::Arc {
            center,
            radius,
            from,
            to,
        } => arc(*center, *radius, *from, *to),
        Part::Circle {
            center,
            radius,
            filled: _,
        } => arc(*center, *radius, 0.0, 2.0 * PI),
        Part::Rounded {
            left,
            top,
            width,
            height,
            corner,
            filled: _,
        } => {
            let (left, top, right, bottom, corner) = (*left, *top, *left + *width, *top + *height, *corner);
            let mut points = Vec::new();
            points.extend(arc((right - corner, top + corner), corner, -HALF_PI, 0.0));
            points.extend(arc((right - corner, bottom - corner), corner, 0.0, HALF_PI));
            points.extend(arc((left + corner, bottom - corner), corner, HALF_PI, PI));
            points.extend(arc((left + corner, top + corner), corner, PI, 3.0 * HALF_PI));
            points
        }
    }
}

/// Все точки контура значка — проверка того, что значок помещается в своё поле.
/// Только тесты: обычная сборка контур не собирает.
#[cfg(test)]
fn outline(symbol: Icon) -> Vec<(f32, f32)> {
    geometry(symbol).iter().flat_map(part_points).collect()
}

/// Рисует значок в квадрате `rect` цветом `color`.
pub(crate) fn icon(painter: &egui::Painter, symbol: Icon, rect: egui::Rect, color: Color32) {
    if symbol == Icon::MicOff {
        mic_off_icon(painter, rect.center(), rect.width(), color);
        return;
    }
    let scale = rect.width() / ICON_BOX;
    let at = |point: (f32, f32)| egui::pos2(rect.left() + point.0 * scale, rect.top() + point.1 * scale);
    let stroke = Stroke::new(2.0 * scale, color);
    for part in geometry(symbol) {
        match *part {
            Part::Line(points) => {
                painter.line(points.iter().map(|&point| at(point)).collect::<Vec<_>>(), stroke);
            }
            Part::Arc {
                center,
                radius,
                from,
                to,
            } => {
                // Четверть дуги — восемь отрезков: контур читается как гладкий.
                let steps = (((to - from).abs() / HALF_PI).ceil() as usize * 8).max(2);
                let points = (0..=steps)
                    .map(|step| {
                        let angle = from + (to - from) * step as f32 / steps as f32;
                        at((center.0 + radius * angle.cos(), center.1 + radius * angle.sin()))
                    })
                    .collect::<Vec<_>>();
                painter.line(points, stroke);
            }
            Part::Circle { center, radius, filled } => {
                if filled {
                    painter.circle_filled(at(center), radius * scale, color);
                } else {
                    painter.circle_stroke(at(center), radius * scale, stroke);
                }
            }
            Part::Rounded {
                left,
                top,
                width,
                height,
                corner,
                filled,
            } => {
                let frame = egui::Rect::from_min_size(at((left, top)), egui::vec2(width, height) * scale);
                if filled {
                    painter.rect_filled(frame, corner * scale, color);
                } else {
                    painter.rect_stroke(frame, corner * scale, stroke, StrokeKind::Inside);
                }
            }
        }
    }
}

/// Состояние кнопки панели управления: цвет обозначает состояние, а не украшает (7.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    /// Нейтральная: «Показать экран», «Запись».
    Plain,
    /// Идёт показ: «Закончить показ».
    Live,
    /// Идёт запись: «Остановить запись».
    Record,
    /// Выход из комнаты.
    Leave,
    /// Кнопка внутри группы (микрофон включён): подложку даёт группа.
    Ghost,
    /// Кнопка внутри группы при выключенном микрофоне.
    GhostOff,
    /// Микрофон «в процессе» (включён, приказ в работе): приглушённые цвета, без наведения.
    GhostPending,
    /// Микрофон «в процессе» при выключенном: приглушённые цвета, без наведения.
    GhostOffPending,
}

impl Tone {
    /// Заливка и цвет текста кнопки; `hovered` — курсор на кнопке.
    pub fn colors(self, hovered: bool) -> (Color32, Color32) {
        match (self, hovered) {
            // Совпадение палитры: покой «Plain» и «Ghost» в любом положении, как и
            // покой записи с наведённым выходом, дают один и тот же цвет.
            (Self::Plain, false) | (Self::Ghost, _) => (Color32::TRANSPARENT, theme::TEXT),
            (Self::Plain, true) => (theme::RAISED, theme::TEXT),
            (Self::Live, false) => (theme::blue_tint(), theme::BLUE_TEXT),
            (Self::Live, true) => (theme::BLUE.gamma_multiply(0.28), theme::BLUE_TEXT),
            (Self::Record, false) | (Self::Leave, true) => (theme::red_tint(), theme::RED_TEXT),
            (Self::Record, true) => (theme::RED.gamma_multiply(0.28), theme::RED_TEXT),
            (Self::Leave, false) => (Color32::TRANSPARENT, theme::TEXT_SECONDARY),
            (Self::GhostOff, _) => (Color32::TRANSPARENT, theme::RED_TEXT),
            // «В процессе» — половинная яркость в любом положении курсора: приглушение
            // детерминированно (без таймерных анимаций), кнопка клики принимает.
            (Self::GhostPending, _) => (Color32::TRANSPARENT, theme::TEXT.gamma_multiply(0.5)),
            (Self::GhostOffPending, _) => (Color32::TRANSPARENT, theme::RED_TEXT.gamma_multiply(0.5)),
        }
    }
}

/// Высота кнопки панели управления по прототипу.
pub(crate) const DOCK_BUTTON: f32 = 40.0;

/// Кнопка панели управления со значком: цвет — состояние `tone`; `detail` — подпись после
/// текста тем же цветом чуть прозрачнее (таймер записи).
pub(crate) fn status_button(
    ui: &mut egui::Ui,
    symbol: Icon,
    text: &str,
    detail: Option<&str>,
    tone: Tone,
) -> egui::Response {
    let font = FontId::proportional(14.0);
    let measure = |text: &str| ui.painter().layout_no_wrap(text.to_owned(), font.clone(), theme::TEXT);
    let text_width = measure(text).size().x;
    let detail_width = detail.map_or(0.0, |detail| 8.0 + measure(detail).size().x);
    // Поля 9 и зазор 6: панель управления сжималась под минимум окна 760
    // (узкий вьюпорт приёмки v2, 2026-11-28) — прежние 14/8 не влезали в центральную колонну.
    let width = 9.0 + 18.0 + 6.0 + text_width + detail_width + 9.0;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, DOCK_BUTTON), Sense::click());
    let (fill, color) = tone.colors(response.hovered());
    let painter = ui.painter();
    painter.rect_filled(rect, 10.0, fill);
    icon(
        painter,
        symbol,
        egui::Rect::from_min_size(rect.min + egui::vec2(9.0, 11.0), egui::vec2(18.0, 18.0)),
        color,
    );
    let left = rect.left() + 9.0 + 18.0 + 6.0;
    let galley = painter.layout_no_wrap(text.to_owned(), font.clone(), color);
    painter.galley(egui::pos2(left, rect.center().y - galley.size().y * 0.5), galley, color);
    if let Some(detail) = detail {
        let faded = color.gamma_multiply(0.9);
        let galley = painter.layout_no_wrap(detail.to_owned(), font, faded);
        painter.galley(
            egui::pos2(left + text_width + 8.0, rect.center().y - galley.size().y * 0.5),
            galley,
            faded,
        );
    }
    response
}

/// Круглая кнопка-значок 36 px (7.4): переключатель панели участников.
pub(crate) fn icon_button(ui: &mut egui::Ui, symbol: Icon, tooltip: &str, on: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(36.0, 36.0), Sense::click());
    let lit = on || response.hovered();
    if lit {
        ui.painter().rect_filled(rect, 18.0, Color32::from_white_alpha(0x17));
    }
    let color = if lit { theme::TEXT } else { theme::TEXT_SECONDARY };
    icon(
        ui.painter(),
        symbol,
        egui::Rect::from_center_size(rect.center(), egui::vec2(18.0, 18.0)),
        color,
    );
    response.on_hover_text(tooltip)
}

/// Кнопка «Смотреть» (6.2, 7.4): неактивная — синяя рамка, активная («Смотрю») — синяя заливка.
pub(crate) fn watch_button(ui: &mut egui::Ui, watching: bool) -> egui::Response {
    let text = if watching { "Смотрю" } else { "Смотреть" };
    let color = if watching { theme::INK_ON_BLUE } else { theme::BLUE_TEXT };
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), FontId::proportional(13.0), color);
    let width = 10.0 + 15.0 + 6.0 + galley.size().x + 10.0;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 28.0), Sense::click());
    let painter = ui.painter();
    if watching {
        painter.rect_filled(rect, 8.0, theme::BLUE);
    }
    painter.rect_stroke(
        rect,
        8.0,
        Stroke::new(1.0, theme::BLUE.gamma_multiply(0.5)),
        StrokeKind::Inside,
    );
    icon(
        painter,
        Icon::MonitorPlay,
        egui::Rect::from_min_size(rect.min + egui::vec2(10.0, 6.5), egui::vec2(15.0, 15.0)),
        color,
    );
    painter.galley(
        egui::pos2(rect.left() + 10.0 + 15.0 + 6.0, rect.center().y - galley.size().y * 0.5),
        galley,
        color,
    );
    response
}

/// Галочка поповера устройств: квадрат 18 px с рамкой, поставленная — слоновая кость с тёмной
/// галочкой; текст 13 px. Возвращает, нажата ли строка; неактивная нажатий не даёт.
pub(crate) fn checkbox(ui: &mut egui::Ui, checked: bool, text: &str, enabled: bool) -> bool {
    let mut clicked = false;
    ui.add_enabled_ui(enabled, |ui| {
        let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 34.0), Sense::click());
        let painter = ui.painter();
        if response.hovered() {
            painter.rect_filled(rect, 8.0, Color32::from_white_alpha(0x0F));
        }
        let box_rect = egui::Rect::from_min_size(rect.min + egui::vec2(10.0, 8.0), egui::vec2(18.0, 18.0));
        if checked {
            painter.rect_filled(box_rect, 5.0, theme::IVORY);
            check_mark(painter, box_rect.center(), theme::IVORY_TEXT);
        } else {
            painter.rect_stroke(box_rect, 5.0, Stroke::new(1.5, theme::LINE_STRONG), StrokeKind::Inside);
        }
        painter.text(
            egui::pos2(box_rect.right() + 10.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            text,
            FontId::proportional(13.0),
            theme::TEXT,
        );
        clicked = response.clicked();
    });
    clicked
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
        assert_eq!(
            avatar_color(""),
            theme::AVATAR_COLORS[0],
            "пустой identity — первый цвет"
        );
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

    #[test]
    fn clock_counts_minutes_without_wrapping_the_hour() {
        assert_eq!(clock(Duration::ZERO), "00:00");
        assert_eq!(clock(Duration::from_millis(1500)), "00:01");
        assert_eq!(clock(Duration::from_secs(65)), "01:05");
        assert_eq!(clock(Duration::from_secs(754)), "12:34");
        assert_eq!(clock(Duration::from_secs(3599)), "59:59");
        assert_eq!(
            clock(Duration::from_secs(4520)),
            "75:20",
            "минуты идут дальше часа, как в прототипе"
        );
    }

    #[test]
    fn tone_colors_name_their_state() {
        assert_eq!(Tone::Plain.colors(false), (Color32::TRANSPARENT, theme::TEXT));
        assert_eq!(Tone::Live.colors(false).1, theme::BLUE_TEXT, "показ — синий");
        assert_eq!(Tone::Record.colors(false).1, theme::RED_TEXT, "запись — красный");
        assert_eq!(
            Tone::Leave.colors(false).1,
            theme::TEXT_SECONDARY,
            "выход нейтрален, пока курсор не на нём"
        );
        assert_eq!(
            Tone::Leave.colors(true).1,
            theme::RED_TEXT,
            "выход краснеет при наведении"
        );
        assert_eq!(
            Tone::Ghost.colors(true),
            (Color32::TRANSPARENT, theme::TEXT),
            "внутри группы подложку даёт группа"
        );
        assert_eq!(Tone::GhostOff.colors(false).1, theme::RED_TEXT);
        assert_eq!(
            Tone::GhostPending.colors(false),
            (Color32::TRANSPARENT, theme::TEXT.gamma_multiply(0.5)),
            "«в процессе» — приглушённые цвета"
        );
        assert_eq!(
            Tone::GhostOffPending.colors(true).1,
            theme::RED_TEXT.gamma_multiply(0.5)
        );
    }

    #[test]
    fn icons_stay_inside_their_box() {
        let icons = [
            Icon::Mic,
            Icon::MonitorUp,
            Icon::MonitorX,
            Icon::MonitorPlay,
            Icon::Record,
            Icon::Stop,
            Icon::LogOut,
            Icon::Users,
            Icon::Volume,
            Icon::ChevronDown,
        ];
        for symbol in icons {
            let points = outline(symbol);
            assert!(!points.is_empty(), "{symbol:?}: контур пуст");
            assert!(
                points
                    .iter()
                    .all(|&(x, y)| (0.0..=ICON_BOX).contains(&x) && (0.0..=ICON_BOX).contains(&y)),
                "{symbol:?}: точки вне поля 24×24: {points:?}"
            );
        }
    }

    #[test]
    fn primary_button_is_silent_while_disabled() {
        let ctx = egui::Context::default();
        let press = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        for enabled in [true, false] {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 200.0))),
                ..Default::default()
            };
            // Прогревочный кадр: по нему узнаём, где кнопка.
            let mut target = egui::Pos2::ZERO;
            ctx.run_ui(input.clone(), |ui| {
                target = primary_button_on(ui, "Показывать", enabled).rect.center();
            })
            .drop_without_applying_deltas();
            let frame = |events| egui::RawInput {
                events,
                ..input.clone()
            };
            ctx.run_ui(frame(vec![press(target, true)]), |ui| {
                let _ = primary_button_on(ui, "Показывать", enabled);
            })
            .drop_without_applying_deltas();
            let mut clicked = false;
            let output = ctx.run_ui(frame(vec![press(target, false)]), |ui| {
                clicked = primary_button_on(ui, "Показывать", enabled).clicked();
            });
            output.drop_without_applying_deltas();
            assert_eq!(clicked, enabled, "enabled = {enabled}");
        }
    }
}
