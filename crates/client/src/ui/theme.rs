//! Тема приложения: палитра 7.1, гарнитура Golos Text, «уменьшить движение».

use egui::epaint::text::VariationCoords;
use egui::{Color32, FontData, FontDefinitions, FontFamily, FontId, FontTweak, TextStyle, Visuals};

/// Вариативный Golos Text (OFL): начертания задаются осью `wght`.
const GOLOS_TEXT: &[u8] = include_bytes!("../../assets/fonts/GolosText[wght].ttf");

pub const WINDOW: Color32 = Color32::from_rgb(0x11, 0x12, 0x14);
pub const SIDEBAR: Color32 = Color32::from_rgb(0x17, 0x18, 0x1B);
/// Основная область
pub const MAIN: Color32 = Color32::from_rgba_premultiplied(0x1B, 0x1D, 0x21, 0xFF);
pub const SURFACE: Color32 = Color32::from_rgb(0x24, 0x26, 0x2B);
pub const RAISED: Color32 = Color32::from_rgb(0x2B, 0x2E, 0x34);
/// Фон полей ввода — «темнее» из 7.1.
pub const FIELD: Color32 = Color32::from_rgb(0x0F, 0x10, 0x12);
/// Линии: белый с прозрачностью 7 % и 13 % (7.1) — рамки и разделители.
/// `from_white_alpha` в ecolor 0.37 не const — премультипликованный белый равен ему байт в байт.
pub const LINE: Color32 = Color32::from_rgba_premultiplied(0x13, 0x13, 0x13, 0x13);
pub const LINE_STRONG: Color32 = Color32::from_rgba_premultiplied(0x21, 0x21, 0x21, 0x21);
pub const TEXT: Color32 = Color32::from_rgb(0xF2, 0xF0, 0xEB);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(0xAF, 0xB3, 0xB9);
/// Третий уровень поднят с `#868A92` прототипа: на Поверхности тот давал 4,37:1 —
/// ниже 4,5:1 WCAG (контраст по токенам, приёмка v2 2026-11-28).
pub const TEXT_TERTIARY: Color32 = Color32::from_rgb(0x8B, 0x8F, 0x97);
pub const TEXT_TERTIARY_RAISED: Color32 = Color32::from_rgb(0xA0, 0xA4, 0xAC);
/// Слоновая кость: основные кнопки и рамка фокуса; текст на ней — тёмный.
pub const IVORY: Color32 = Color32::from_rgb(0xF2, 0xF0, 0xEB);
pub const IVORY_TEXT: Color32 = Color32::from_rgb(0x15, 0x16, 0x1A);
pub const GREEN: Color32 = Color32::from_rgb(0x3D, 0xD6, 0x8C);
pub const BLUE: Color32 = Color32::from_rgb(0x5B, 0xAA, 0xF2);
pub const RED: Color32 = Color32::from_rgb(0xFF, 0x5D, 0x57);

/// Текст на синей подложке и на синей кнопке — из прототипа (`#A5D0FA`, `#0B1A2A`).
pub const BLUE_TEXT: Color32 = Color32::from_rgb(0xA5, 0xD0, 0xFA);
pub const INK_ON_BLUE: Color32 = Color32::from_rgb(0x0B, 0x1A, 0x2A);
/// Текст на красной подложке — из прототипа (`#FF9A96`).
pub const RED_TEXT: Color32 = Color32::from_rgb(0xFF, 0x9A, 0x96);

/// Подложка показа: синий с прозрачностью 16 % (прототип, `--live-t`).
#[must_use]
pub fn blue_tint() -> Color32 {
    BLUE.gamma_multiply(0.16)
}

/// Подложка записи и выключенного микрофона: красный с прозрачностью 15 % (прототип, `--rec-t`).
#[must_use]
pub fn red_tint() -> Color32 {
    RED.gamma_multiply(0.15)
}

/// Пастельные диски аватаров: цвет выбирается по identity участника (7.1).
pub const AVATAR_COLORS: [Color32; 8] = [
    Color32::from_rgb(0xD9, 0xA5, 0xA0),
    Color32::from_rgb(0xD8, 0xC0, 0x8A),
    Color32::from_rgb(0x9F, 0xC9, 0xB4),
    Color32::from_rgb(0xA7, 0xBF, 0xE0),
    Color32::from_rgb(0xB9, 0xA6, 0xD6),
    Color32::from_rgb(0xC9, 0xA3, 0x9B),
    Color32::from_rgb(0xA9, 0xC9, 0xD2),
    Color32::from_rgb(0xB9, 0xBF, 0xC7),
];

/// Семейство с начертанием 600: заголовки экранов и диалогов, имена, сервер в шапке (7.2).
/// `RichText::strong()` в egui 0.37 меняет только цвет, поэтому вес — отдельным семейством.
#[must_use]
pub fn heavy_family() -> FontFamily {
    FontFamily::Name("golos-heavy".into())
}

/// Грузит Golos Text и настраивает цвета и типографику 7.2.
pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(font_definitions());
    // Палитра только тёмная: закрепляем тёмную тему, иначе egui 0.37 следует за системой.
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        // Заголовок экрана 30–32 px 600; основной текст и кнопки 14 px; мелкие 13 px.
        style.text_styles = [
            (TextStyle::Heading, FontId::new(30.0, heavy_family())),
            (TextStyle::Body, FontId::new(14.0, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(14.0, FontFamily::Proportional)),
            (TextStyle::Small, FontId::new(13.0, FontFamily::Proportional)),
            (TextStyle::Monospace, FontId::new(14.0, FontFamily::Monospace)),
        ]
        .into();
        apply_palette(&mut style.visuals);
        // Сетка 4 px: радиусы 6 у полей, 10 у кнопок (7.3).
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.visuals.window_corner_radius = (14.0).into();
        style.visuals.menu_corner_radius = (14.0).into();
        // Метки без выделения текста: с egui-дефолтом `selectable_labels = true` каждая
        // метка чувствует клики и, будучи нарисованной поверх строки-кнопки после неё,
        // перехватывает клик по своему тексту — «клик по имени строки не работает».
        // Выделение текста из меток в интерфейсе не предусмотрено.
        style.interaction.selectable_labels = false;
    });
}

fn font_definitions() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    for (name, weight) in [("golos-400", 400.0), ("golos-500", 500.0), ("golos-600", 600.0)] {
        let data = FontData::from_static(GOLOS_TEXT).tweak(FontTweak {
            coords: VariationCoords::new([(b"wght", weight)]),
            ..Default::default()
        });
        fonts.font_data.insert(name.to_string(), data.into());
    }
    // Основной — 400, системные — запасные (Segoe UI добавляет eframe).
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "golos-500".into());
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "golos-400".into());
    fonts
        .families
        .entry(heavy_family())
        .or_default()
        .extend(["golos-600".to_string(), "golos-400".to_string()]);
    fonts
}

fn apply_palette(visuals: &mut Visuals) {
    visuals.dark_mode = true;
    visuals.panel_fill = WINDOW;
    visuals.window_fill = RAISED;
    visuals.extreme_bg_color = FIELD;
    visuals.faint_bg_color = SURFACE;
    visuals.selection.bg_fill = BLUE.gamma_multiply(0.35);
    visuals.window_stroke = egui::Stroke::new(1.0, LINE_STRONG);
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, LINE);
    visuals.widgets.inactive.bg_fill = SURFACE;
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, LINE);
    visuals.widgets.hovered.bg_fill = RAISED;
    visuals.widgets.active.bg_fill = RAISED;
    visuals.override_text_color = Some(TEXT);
    visuals.warn_fg_color = RED;
    // Рамка фокуса — 2 px слоновой кости (7.6).
    visuals.selection.stroke = egui::Stroke::new(2.0, IVORY);
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, LINE_STRONG);
}

/// Системная настройка «уменьшить движение»: TRUE, когда анимации окон отключены.
/// Параметра в egui нет — читается напрямую (зонтик, «Что сверено»).
#[must_use]
pub fn reduced_motion() -> bool {
    #[cfg(windows)]
    {
        let mut animation: windows_sys::core::BOOL = 0;
        // SAFETY: при `SPI_GETCLIENTAREAANIMATION` функция пишет `BOOL` по переданному
        // указателю; передаём валидный адрес локальной переменной и нулевой размер.
        let ok = unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(
                windows_sys::Win32::UI::WindowsAndMessaging::SPI_GETCLIENTAREAANIMATION,
                0,
                (&raw mut animation).cast::<core::ffi::c_void>(),
                0,
            )
        };
        ok != 0 && animation == 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_tokens_match_the_specification() {
        assert_eq!(WINDOW, Color32::from_rgb(0x11, 0x12, 0x14));
        assert_eq!(SIDEBAR, Color32::from_rgb(0x17, 0x18, 0x1B));
        assert_eq!(MAIN, Color32::from_rgba_premultiplied(0x1B, 0x1D, 0x21, 0xFF));
        assert_eq!(SURFACE, Color32::from_rgb(0x24, 0x26, 0x2B));
        assert_eq!(RAISED, Color32::from_rgb(0x2B, 0x2E, 0x34));
        assert_eq!(IVORY, Color32::from_rgb(0xF2, 0xF0, 0xEB));
        assert_eq!(IVORY_TEXT, Color32::from_rgb(0x15, 0x16, 0x1A));
        assert_eq!(GREEN, Color32::from_rgb(0x3D, 0xD6, 0x8C));
        assert_eq!(BLUE, Color32::from_rgb(0x5B, 0xAA, 0xF2));
        assert_eq!(RED, Color32::from_rgb(0xFF, 0x5D, 0x57));
        assert_eq!(BLUE_TEXT, Color32::from_rgb(0xA5, 0xD0, 0xFA));
        assert_eq!(INK_ON_BLUE, Color32::from_rgb(0x0B, 0x1A, 0x2A));
        assert_eq!(RED_TEXT, Color32::from_rgb(0xFF, 0x9A, 0x96));
        assert_eq!(AVATAR_COLORS.len(), 8);
    }

    // ---- контраст по токенам (приёмка v2, спека 2026-11-28) ----

    /// Относительная яркость по WCAG 2.1: линейализация каналов и сумма с весами.
    fn relative_luminance(color: Color32) -> f64 {
        // Гамма-пространство sRGB: канал к [0;1], линейализация по формуле WCAG.
        let channel = |value: u8| {
            let c = f64::from(value) / 255.0;
            if c <= 0.039_28 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.212_6 * channel(color.r()) + 0.715_2 * channel(color.g()) + 0.072_2 * channel(color.b())
    }

    /// Отношение контраста WCAG: от 1:1 (неразличимо) до 21:1 (чёрный на белом).
    fn contrast_ratio(a: Color32, b: Color32) -> f64 {
        let (light, dark) = {
            let (la, lb) = (relative_luminance(a), relative_luminance(b));
            if la >= lb { (la, lb) } else { (lb, la) }
        };
        (light + 0.05) / (dark + 0.05)
    }

    /// Накладывает полупрозрачный слой на подложку в гамма-пространстве — так egui
    /// смешивает цвета на экране (подложки-tint рисуются поверх панелей).
    fn tint_over(tint: Color32, bg: Color32) -> Color32 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "округлённая альфа-смесь неотрицательна и не выше 255 — приведение к u8 без потерь"
        )]
        let mix = |fg: u8, bg: u8| {
            let alpha = f32::from(tint.a()) / 255.0;
            (f32::from(fg) * alpha + f32::from(bg) * (1.0 - alpha)).round() as u8
        };
        Color32::from_rgb(mix(tint.r(), bg.r()), mix(tint.g(), bg.g()), mix(tint.b(), bg.b()))
    }

    /// Канонические пары «текст на подложке», которые рисует интерфейс: тёмные панели,
    /// кнопки, слоновая кость, синяя кнопка, пилюля записи на красной подложке и
    /// инициалы на дисках аватаров.
    fn contrast_pairs() -> Vec<(String, Color32, Color32)> {
        let mut pairs: Vec<(String, Color32, Color32)> = Vec::new();
        let mut push = |name: String, text: Color32, bg: Color32| pairs.push((name, text, bg));
        for bg in [WINDOW, SIDEBAR, MAIN, SURFACE, RAISED, FIELD] {
            push(format!("TEXT на {bg:?}"), TEXT, bg);
            push(format!("TEXT_SECONDARY на {bg:?}"), TEXT_SECONDARY, bg);
        }
        for bg in [WINDOW, SIDEBAR, MAIN, SURFACE, FIELD] {
            push(format!("TEXT_TERTIARY на {bg:?}"), TEXT_TERTIARY, bg);
        }
        push("TEXT_TERTIARY_RAISED на RAISED".into(), TEXT_TERTIARY_RAISED, RAISED);
        push("IVORY_TEXT на IVORY".into(), IVORY_TEXT, IVORY);
        push("INK_ON_BLUE на BLUE".into(), INK_ON_BLUE, BLUE);
        for bg in [WINDOW, SIDEBAR, MAIN, SURFACE, RAISED] {
            push(format!("BLUE_TEXT на {bg:?}"), BLUE_TEXT, bg);
        }
        push("RED_TEXT на MAIN".into(), RED_TEXT, MAIN);
        // Пилюля «Запись ведёт …»: красная подложка 15 % поверх основной области.
        push(
            "RED_TEXT на красной подложке".into(),
            RED_TEXT,
            tint_over(red_tint(), MAIN),
        );
        for (index, avatar) in AVATAR_COLORS.iter().enumerate() {
            // Инициал имени на диске аватара — тот же тёмный, что на слоновой кости.
            push(format!("Инициал на аватаре {index}"), IVORY_TEXT, *avatar);
        }
        pairs
    }

    #[test]
    fn palette_contrast_passes_wcag() {
        for (name, text, bg) in contrast_pairs() {
            let ratio = contrast_ratio(text, bg);
            assert!(ratio >= 4.5, "{name}: {ratio:.2}:1 — ниже 4,5:1 WCAG");
        }
    }

    #[test]
    fn every_text_token_is_covered_by_a_contrast_pair() {
        let covered: Vec<Color32> = contrast_pairs().into_iter().map(|(_, text, _)| text).collect();
        for (name, token) in [
            ("TEXT", TEXT),
            ("TEXT_SECONDARY", TEXT_SECONDARY),
            ("TEXT_TERTIARY", TEXT_TERTIARY),
            ("TEXT_TERTIARY_RAISED", TEXT_TERTIARY_RAISED),
            ("IVORY_TEXT", IVORY_TEXT),
            ("INK_ON_BLUE", INK_ON_BLUE),
            ("BLUE_TEXT", BLUE_TEXT),
            ("RED_TEXT", RED_TEXT),
        ] {
            assert!(covered.contains(&token), "токен {name} не закрыт парой контраста");
        }
    }

    #[test]
    fn tints_are_their_colours_faded() {
        assert_eq!(blue_tint(), BLUE.gamma_multiply(0.16));
        assert_eq!(red_tint(), RED.gamma_multiply(0.15));
    }

    #[test]
    fn golos_text_is_embedded_with_three_weights() {
        let fonts = font_definitions();
        for name in ["golos-400", "golos-500", "golos-600"] {
            assert!(fonts.font_data.contains_key(name), "{name} не загружен");
        }
        let proportional = &fonts.families[&FontFamily::Proportional];
        assert_eq!(
            proportional.first().map(String::as_str),
            Some("golos-400"),
            "основной — 400"
        );
        let heavy = &fonts.families[&heavy_family()];
        assert_eq!(
            heavy.first().map(String::as_str),
            Some("golos-600"),
            "тяжёлое семейство — 600"
        );
    }

    #[test]
    #[expect(clippy::float_cmp, reason = "проверяем заданные размеры шрифтов")]
    fn install_sets_the_specified_type_scale() {
        let ctx = egui::Context::default();
        install(&ctx);
        let style = ctx.style_of(egui::Theme::Dark);
        let heading = &style.text_styles[&TextStyle::Heading];
        assert_eq!((heading.size, &heading.family), (30.0, &heavy_family()));
        assert_eq!(style.text_styles[&TextStyle::Body].size, 14.0);
        assert_eq!(style.text_styles[&TextStyle::Small].size, 13.0);
    }

    #[test]
    fn reduced_motion_is_a_bool_on_every_platform() {
        // Значение зависит от машины: проверяем только, что вызов завершается.
        let _ = reduced_motion();
    }
}
