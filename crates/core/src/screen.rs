//! Показ экрана: ограничения кадра и вписывание кадра в область окна.

/// Потолок длинной стороны кадра, который уходит в показ. Нативное разрешение до потолка
/// идёт в показ как есть — без ресемплинга: текст у зрителя остаётся попиксельно резким.
pub const MAX_EDGE: u32 = 2560;
/// Сколько кадров в секунду уходит в показ.
pub const FRAMES_PER_SEC: u32 = 10;
/// Потолок скорости потока показа, бит в секунду. Статичный текст кодеку хватает с
/// избытком; потолок работает при движении (скролл, видео) на 1440p.
pub const MAX_BITRATE: u64 = 10_000_000;

/// Прямоугольник в окне, в логических пикселях.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FitRect {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

/// Размер кадра, в который масштабируется кадр `width`×`height`: длинная сторона не больше
/// `MAX_EDGE`, обе стороны чётные и не меньше двух — кодировщику нужны положительные чётные
/// размеры. Кадр меньше потолка не увеличивается.
pub fn frame_size(width: u32, height: u32) -> (u32, u32) {
    let (width, height) = (u64::from(width.max(2)), u64::from(height.max(2)));
    let long = width.max(height);
    // Считается в 64 битах: произведение стороны на потолок не помещается в 32.
    let scaled = |side: u64| (side * u64::from(MAX_EDGE) / long) as u32;
    let (width, height) = if long > u64::from(MAX_EDGE) { (scaled(width), scaled(height)) } else { (width as u32, height as u32) };
    // Сторона не меньше двух, нечётная уменьшается на пиксель: у очень вытянутого кадра меньшая
    // сторона после масштабирования округлилась бы до нуля.
    (width.max(2) & !1, height.max(2) & !1)
}

/// Прямоугольник кадра `frame`, вписанный в область `area` и выровненный по её центру:
/// кадр виден целиком, пропорции сохранены. Область без размера даёт пустой прямоугольник
/// в её середине.
pub fn fitted(frame: (u32, u32), area: (f32, f32)) -> FitRect {
    let (frame_width, frame_height) = (frame.0.max(1) as f32, frame.1.max(1) as f32);
    let (area_width, area_height) = (area.0.max(0.0), area.1.max(0.0));
    let scale = (area_width / frame_width).min(area_height / frame_height);
    let width = frame_width * scale;
    let height = frame_height * scale;
    FitRect {
        left: (area_width - width) / 2.0,
        top: (area_height - height) / 2.0,
        width,
        height,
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
        assert_eq!(frame_size(2560, 1440), (2560, 1440), "натив 1440p уходит без ресемплинга");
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
    fn frame_fills_the_narrower_side_and_is_centred() {
        assert_eq!(
            fitted((1920, 1080), (800.0, 800.0)),
            FitRect { left: 0.0, top: 175.0, width: 800.0, height: 450.0 }
        );
        assert_eq!(
            fitted((1080, 1920), (800.0, 400.0)),
            FitRect { left: 287.5, top: 0.0, width: 225.0, height: 400.0 }
        );
    }

    #[test]
    fn small_frame_is_enlarged_to_the_area() {
        assert_eq!(
            fitted((100, 50), (400.0, 200.0)),
            FitRect { left: 0.0, top: 0.0, width: 400.0, height: 200.0 }
        );
    }

    #[test]
    fn area_without_size_gives_an_empty_rect() {
        assert_eq!(fitted((1920, 1080), (0.0, 600.0)), FitRect { left: 0.0, top: 300.0, width: 0.0, height: 0.0 });
        assert_eq!(fitted((1920, 1080), (800.0, -5.0)), FitRect { left: 400.0, top: 0.0, width: 0.0, height: 0.0 });
    }
}
