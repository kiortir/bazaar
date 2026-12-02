//! Показ экрана: ограничения кадра и вписывание кадра в область окна в целых пикселях
//! устройства.

/// Потолок длинной стороны кадра, который уходит в показ. Нативное разрешение до потолка
/// идёт в показ как есть — без ресемплинга: текст у зрителя остаётся попиксельно резким.
pub const MAX_EDGE: u32 = 2560;
/// Сколько кадров в секунду уходит в показ в покое: темп попыток захвата и повтор
/// статичного кадра.
pub const FRAMES_PER_SEC: u32 = 10;
/// Сколько кадров в секунду уходит в показ при движении (спека V5): пока содержимое
/// меняется подряд, темп цикла захвата поднимается; в покое возвращается к
/// `FRAMES_PER_SEC`. Потолок публикации держится на этом значении — кодировщик
/// кодирует то, что приходит.
pub const MOTION_FRAMES_PER_SEC: u32 = 15;
/// Потолок скорости потока показа, бит в секунду. Статичный текст кодеку хватает с
/// избытком; потолок работает при движении (скролл, видео) на 1440p.
pub const MAX_BITRATE: u64 = 10_000_000;

/// Прямоугольник в пикселях устройства, относительно области показа.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FitRect {
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
}

/// Область из поинтов в пиксели устройства: начало округляется до целого пикселя, размер —
/// вниз: рисование по дробному хвосту пикселя всё равно не целочисленно.
#[must_use]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "геометрия вписывания: дробные величины округляются до целого пикселя по замыслу \
              (начало — к ближайшему, размер — вниз), отрицательных размеров нет — они \
              обрезаны max(0.0) перед приведением"
)]
pub fn area_in_pixels(origin: (f32, f32), size: (f32, f32), pixels_per_point: f32) -> ((i32, i32), (u32, u32)) {
    (
        (
            (origin.0 * pixels_per_point).round() as i32,
            (origin.1 * pixels_per_point).round() as i32,
        ),
        (
            (size.0 * pixels_per_point).max(0.0) as u32,
            (size.1 * pixels_per_point).max(0.0) as u32,
        ),
    )
}

/// Размер кадра, в который масштабируется кадр `width`×`height`: длинная сторона не больше
/// `MAX_EDGE`, обе стороны чётные и не меньше двух — кодировщику нужны положительные чётные
/// размеры. Кадр меньше потолка не увеличивается.
#[must_use]
#[expect(
    clippy::cast_possible_truncation,
    reason = "геометрия вписывания: обе стороны после вычислений не превосходят исходных \
              `u32` и `MAX_EDGE`, поэтому усечение `u64` → `u32` недостижимо"
)]
pub fn frame_size(width: u32, height: u32) -> (u32, u32) {
    let (width, height) = (u64::from(width.max(2)), u64::from(height.max(2)));
    let long = width.max(height);
    // Считается в 64 битах: произведение стороны на потолок не помещается в 32.
    let scaled = |side: u64| (side * u64::from(MAX_EDGE) / long) as u32;
    let (width, height) = if long > u64::from(MAX_EDGE) {
        (scaled(width), scaled(height))
    } else {
        (width as u32, height as u32)
    };
    // Сторона не меньше двух, нечётная уменьшается на пиксель: у очень вытянутого кадра меньшая
    // сторона после масштабирования округлилась бы до нуля.
    (width.max(2) & !1, height.max(2) & !1)
}

/// Прямоугольник кадра `frame`, вписанный в область `area` и выровненный по её центру; обе
/// величины и результат — в целых пикселях устройства, прямоугольник — относительно области.
/// Помещающийся кадр рисуется в натуральном размере: один тексель в один пиксель, без
/// растягивания. Не помещающийся — уменьшается пропорционально до более тесной стороны,
/// стороны округляются вниз до чётных и не бывают меньше двух — как у `frame_size`, этой
/// чётности ждёт масштабировщик зрителя. Область без размера даёт пустой прямоугольник в её
/// середине.
#[must_use]
#[expect(
    clippy::cast_possible_truncation,
    reason = "геометрия вписывания: все величины происходят из `u32`-входов и в 64-битной \
              арифметике не увеличиваются, поэтому усечение `u64` → `u32` недостижимо"
)]
pub fn fitted(frame: (u32, u32), area: (u32, u32)) -> FitRect {
    let (area_width, area_height) = (u64::from(area.0), u64::from(area.1));
    if area_width == 0 || area_height == 0 {
        return FitRect {
            left: (area_width / 2) as u32,
            top: (area_height / 2) as u32,
            width: 0,
            height: 0,
        };
    }
    let (frame_width, frame_height) = (u64::from(frame.0.max(1)), u64::from(frame.1.max(1)));
    // Помещающийся кадр — в натуральном размере; пропорция — в 64 битах: произведение
    // сторон не помещается в 32.
    let (width, height) = if frame_width <= area_width && frame_height <= area_height {
        (frame_width, frame_height)
    } else if frame_width * area_height >= frame_height * area_width {
        // Тесна ширина.
        (area_width, frame_height * area_width / frame_width)
    } else {
        // Тесна высота.
        (frame_width * area_height / frame_height, area_height)
    };
    // Сторона не меньше двух, нечётная уменьшается на пиксель; отступы — деление нацело.
    let (width, height) = ((width.max(2) & !1) as u32, (height.max(2) & !1) as u32);
    FitRect {
        left: (area_width.saturating_sub(u64::from(width)) / 2) as u32,
        top: (area_height.saturating_sub(u64::from(height)) / 2) as u32,
        width,
        height,
    }
}

/// Размер изображения показа у зрителя: кадр, помещающийся в цель, идёт как есть, больший —
/// уменьшается до цели; цели нет — как есть. Увеличение запрещено: цель — это уже
/// прямоугольник показа, посчитанный от исходного размера кадра.
#[must_use]
pub fn scaled_size(source: (u32, u32), target: Option<(u32, u32)>) -> (u32, u32) {
    match target {
        Some(target) if source.0 > target.0 || source.1 > target.1 => target,
        _ => source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_side_is_capped_at_2560() {
        assert_eq!(frame_size(3840, 2160), (2560, 1440), "4K сжимается до 1440p");
        assert_eq!(frame_size(4096, 2160), (2560, 1350));
        assert_eq!(frame_size(2160, 3840), (1440, 2560), "портретный монитор");
    }

    #[test]
    fn small_frames_keep_their_size() {
        assert_eq!(
            frame_size(2560, 1440),
            (2560, 1440),
            "натив 1440p уходит без ресемплинга"
        );
        assert_eq!(frame_size(2560, 1600), (2560, 1600));
        assert_eq!(frame_size(1920, 1080), (1920, 1080));
        assert_eq!(frame_size(1036, 818), (1036, 818));
        assert_eq!(frame_size(800, 600), (800, 600));
    }

    #[test]
    fn sides_are_always_even() {
        assert_eq!(frame_size(1037, 819), (1036, 818));
        assert_eq!(frame_size(3440, 1440), (2560, 1070), "3440: 1440 × 2560 / 3440 = 1071");
        assert_eq!(frame_size(1921, 1081), (1920, 1080));
        assert_eq!(frame_size(1, 1), (2, 2));
        assert_eq!(frame_size(0, 0), (2, 2));
    }

    #[test]
    fn thin_frames_keep_at_least_two_pixels() {
        // Нулевая сторона кадра роняет процесс внутри кодировщика.
        assert_eq!(frame_size(3001, 2), (2560, 2));
        assert_eq!(frame_size(2, 3001), (2, 2560));
        assert_eq!(frame_size(4000, 1), (2560, 2));
        // Произведение стороны на потолок не помещается в 32 бита.
        assert_eq!(frame_size(u32::MAX, 1), (2560, 2));
        assert_eq!(frame_size(u32::MAX, u32::MAX / 2 + 1), (2560, 1280));
    }

    #[test]
    fn fitting_frame_is_shown_at_natural_size_centred() {
        assert_eq!(
            fitted((100, 50), (400, 200)),
            FitRect {
                left: 150,
                top: 75,
                width: 100,
                height: 50
            }
        );
        assert_eq!(
            fitted((400, 200), (800, 800)),
            FitRect {
                left: 200,
                top: 300,
                width: 400,
                height: 200
            },
            "помещающийся кадр не растягивается"
        );
    }

    #[test]
    fn wide_frame_shrinks_to_the_tighter_width() {
        assert_eq!(
            fitted((1920, 1080), (800, 800)),
            FitRect {
                left: 0,
                top: 175,
                width: 800,
                height: 450
            }
        );
    }

    #[test]
    fn tall_frame_shrinks_to_the_tighter_height_and_floors_to_even() {
        // 1080 × 400 / 1920 = 225 → 224 вниз до чётного; отступ — деление нацело.
        assert_eq!(
            fitted((1080, 1920), (800, 400)),
            FitRect {
                left: 288,
                top: 0,
                width: 224,
                height: 400
            }
        );
    }

    #[test]
    fn fractional_scaled_side_floors_to_even() {
        // 1080 × 1000 / 1920 = 562,5 → 562.
        assert_eq!(
            fitted((1920, 1080), (1000, 700)),
            FitRect {
                left: 0,
                top: 69,
                width: 1000,
                height: 562
            }
        );
    }

    #[test]
    fn thin_frame_sides_stay_at_least_two() {
        // Вытянутый кадр: сторона после пропорции 0 и не может стать меньше двух.
        assert_eq!(
            fitted((1920, 2), (800, 800)),
            FitRect {
                left: 0,
                top: 399,
                width: 800,
                height: 2
            }
        );
    }

    #[test]
    fn area_without_size_gives_an_empty_rect() {
        assert_eq!(
            fitted((1920, 1080), (0, 600)),
            FitRect {
                left: 0,
                top: 300,
                width: 0,
                height: 0
            }
        );
        assert_eq!(
            fitted((1920, 1080), (800, 0)),
            FitRect {
                left: 400,
                top: 0,
                width: 0,
                height: 0
            }
        );
    }

    #[test]
    fn points_map_to_device_pixels() {
        assert_eq!(
            area_in_pixels((100.0, 50.0), (800.0, 600.0), 1.5),
            ((150, 75), (1200, 900))
        );
        assert_eq!(
            area_in_pixels((100.33, 50.2), (800.0, 600.0), 1.5),
            ((150, 75), (1200, 900)),
            "дробное начало округляется к тому же пикселю"
        );
    }

    #[test]
    fn scaled_size_only_shrinks_to_the_target() {
        assert_eq!(
            scaled_size((2560, 1440), Some((1000, 562))),
            (1000, 562),
            "больше цели — цель"
        );
        assert_eq!(
            scaled_size((1000, 562), Some((1000, 562))),
            (1000, 562),
            "равен цели — как есть"
        );
        assert_eq!(
            scaled_size((800, 450), Some((1000, 562))),
            (800, 450),
            "меньше цели — как есть"
        );
        assert_eq!(scaled_size((2560, 1440), None), (2560, 1440), "цели нет — как есть");
        assert_eq!(
            scaled_size((2000, 100), Some((1000, 562))),
            (1000, 562),
            "вытянутый кадр — цель"
        );
    }
}
