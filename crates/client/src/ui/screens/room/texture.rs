//! Текстуры показа экрана: кадр в текстуре окна (`ScreenTexture`), прямоугольник
//! показа на пиксельной сетке устройства и курсор отдельным слоем.

#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    reason = "пиксельная математика показа: размеры кадров и области устройства в диапазоне макета, переводы usize↔u32↔i32↔f32 намеренны"
)]

use kiotalk_core::screen;

use crate::share::view::{LatestFrame, ScreenTarget};

use super::Room;

impl Room {
    /// Загружает новейшие кадры — чужого экрана и своего превью — в текстуры окна.
    pub fn refresh_textures(&mut self, ctx: &egui::Context) {
        self.screen.refresh(ctx, &self.media.frames, &self.media.screen);
        // Кадр пришёл — отказ приёма больше неактуален.
        if self.screen.size().is_some() {
            self.screen_error = None;
        }
        if self.shows_preview() {
            self.preview
                .refresh(ctx, &self.media.preview, &self.media.preview_target);
        } else {
            // Превью не показывается: текстура не нужна, и поток захвата не переводит кадры зря.
            self.preview.clear();
            self.media.preview_target.set(None);
        }
    }
}

/// Кадр показываемого экрана в текстуре окна.
pub struct ScreenTexture {
    /// Имя текстуры: у чужого экрана и своего превью оно своё.
    name: &'static str,
    texture: Option<egui::TextureHandle>,
    /// Номер кадра, который загружен.
    loaded: Option<u64>,
    /// Исходный размер кадра, пикселей: изображение в текстуре может быть уменьшенной
    /// копией, подпись и прямоугольник показа считаются по исходному. `None` — кадра ещё нет.
    source: Option<(usize, usize)>,
}

impl Default for ScreenTexture {
    fn default() -> Self {
        Self::new("screen")
    }
}

impl ScreenTexture {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            texture: None,
            loaded: None,
            source: None,
        }
    }

    /// Загружает новейший кадр, если он ещё не загружен.
    pub fn refresh(&mut self, ctx: &egui::Context, frames: &LatestFrame, target: &ScreenTarget) {
        // Очередь пуста — показанного экрана в окне быть не должно: прежний кадр не остаётся
        // в текстуре, пока выбор не вернулся.
        if frames.is_empty() {
            // Пока ждём первый кадр своего показа, сохраняем заданный окном размер.
            if self.texture.is_some() {
                self.clear();
                target.set(None);
            }
            return;
        }
        let Some(frame) = frames.newer(self.loaded) else {
            return;
        };
        // Увеличение почти всегда нецелочисленное, и Nearest даёт ступенчатые контуры на буквах — сглаживает; при уменьшении сглаживание скрывает мерцание.
        let options = egui::TextureOptions {
            magnification: egui::TextureFilter::Linear,
            minification: egui::TextureFilter::Linear,
            ..Default::default()
        };
        match &mut self.texture {
            Some(texture) => texture.set(frame.image, options),
            None => self.texture = Some(ctx.load_texture(self.name, frame.image, options)),
        }
        self.source = Some((frame.source.0 as usize, frame.source.1 as usize));
        self.loaded = Some(frame.serial);
    }

    /// Исходный размер кадра, пикселей; `None` — кадра ещё нет.
    pub fn size(&self) -> Option<(usize, usize)> {
        self.source
    }

    /// Показанного экрана в окне больше нет.
    pub fn clear(&mut self) {
        self.texture = None;
        self.loaded = None;
        self.source = None;
    }

    /// Рисует кадр в выбранном режиме и возвращает его прямоугольник в поинтах —
    /// по нему ложится курсор отдельным слоем. `None` — текстуры нет.
    pub(crate) fn show(
        &self,
        ui: &egui::Ui,
        area: egui::Rect,
        target: &ScreenTarget,
        view: ScreenView<'_>,
    ) -> Option<egui::Rect> {
        let Some(texture) = &self.texture else {
            return None;
        };
        let source = self.source?;
        let pixels_per_point = ui.ctx().pixels_per_point();
        let (rect, clip) = match view {
            ScreenView::Fitted => {
                let (rect, target_size) = screen_rect(area, (source.0 as u32, source.1 as u32), pixels_per_point);
                target.set(Some(target_size));
                (rect, area)
            }
            // Режим 100 %: цель уменьшения снимается — кадр приходит целиком, без
            // пересэмплирования (спека V4); рисуется в клипе области.
            ScreenView::Actual(offset) => {
                target.set(None);
                let rect = actual_rect(area, source, pixels_per_point, *offset);
                (rect, area)
            }
        };
        // Кадр в клипе области: во «Вписать» он и так внутри, в 100 % — срезается краем.
        let painter = ui.painter().clone().with_clip_rect(clip);
        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        painter.add(
            egui::epaint::RectShape::filled(rect, egui::CornerRadius::ZERO, egui::Color32::WHITE)
                .with_texture(texture.id(), uv),
        );
        Some(rect)
    }
}

/// Как рисовать кадр: «Вписать» или «100 %» со смещением прокрутки (режим — `super::Zoom`).
pub(crate) enum ScreenView<'a> {
    Fitted,
    Actual(&'a mut egui::Vec2),
}

/// Прямоугольник показа в поинтах и цель уменьшения в пикселях устройства: область
/// переводится в целые пиксели, `fitted` считает прямоугольник кадра `source` относительно
/// неё, результат переводится в поинты от округлённого начала — начало области встаёт на
/// пиксельную сетку. Цель — размер прямоугольника: он же ждёт кадр от задачи приёма, тогда
/// текстура встанет в прямоугольник без пересэмплирования.
pub(crate) fn screen_rect(area: egui::Rect, source: (u32, u32), pixels_per_point: f32) -> (egui::Rect, (u32, u32)) {
    let ((origin_x, origin_y), (area_width, area_height)) = screen::area_in_pixels(
        (area.left(), area.top()),
        (area.width(), area.height()),
        pixels_per_point,
    );
    let fit = screen::fitted(source, (area_width, area_height));
    let rect = egui::Rect::from_min_size(
        egui::pos2(
            (origin_x + fit.left as i32) as f32 / pixels_per_point,
            (origin_y + fit.top as i32) as f32 / pixels_per_point,
        ),
        egui::vec2(
            fit.width as f32 / pixels_per_point,
            fit.height as f32 / pixels_per_point,
        ),
    );
    (rect, (fit.width, fit.height))
}

/// Прямоугольник кадра в режиме 100 %: натуральный размер кадра (один тексель — один
/// пиксель устройства), начало — угол области плюс смещение прокрутки (V4).
pub(crate) fn actual_rect(
    area: egui::Rect,
    source: (usize, usize),
    pixels_per_point: f32,
    offset: egui::Vec2,
) -> egui::Rect {
    egui::Rect::from_min_size(area.left_top() + offset, frame_points(source, pixels_per_point))
}

/// Стороны кадра в поинтах: натуральный размер, один тексель — один пиксель устройства.
fn frame_points(source: (usize, usize), pixels_per_point: f32) -> egui::Vec2 {
    egui::vec2(source.0 as f32 / pixels_per_point, source.1 as f32 / pixels_per_point)
}

/// Пережимает смещение прокрутки (V4): кадр меньше области встаёт по центру и не
/// двигается, больший не отрывается от краёв — смещение между краем области и краем кадра.
pub(crate) fn clamp_offset(offset: &mut egui::Vec2, area: egui::Rect, frame: egui::Vec2) {
    offset.x = if frame.x <= area.width() {
        (area.width() - frame.x) * 0.5
    } else {
        offset.x.clamp(area.width() - frame.x, 0.0)
    };
    offset.y = if frame.y <= area.height() {
        (area.height() - frame.y) * 0.5
    } else {
        offset.y.clamp(area.height() - frame.y, 0.0)
    };
}

/// Классический указатель: белый с чёрной обводкой, кончик — точка курсора.
/// Координаты контура — в физических пикселях устройства, как у системного курсора.
/// Порядок точек — по часовой на экране (ось y вниз): тесселлятор epaint требует
/// «preferred winding order is clockwise», иначе реверсирует путь, и веер заливки
/// растёт уже не из кончика — заливка лезет за контур по вогнутой выемке.
pub(crate) const ARROW_OUTLINE: &[(f32, f32)] = &[
    (0.0, 0.0),
    (10.0, 11.5),
    (5.5, 11.5),
    (8.0, 17.0),
    (6.0, 18.0),
    (3.5, 12.5),
    (0.0, 16.0),
];

pub(crate) fn paint_cursor(painter: &egui::Painter, tip: egui::Pos2, pixels_per_point: f32) {
    let points = ARROW_OUTLINE
        .iter()
        .map(|(dx, dy)| tip + egui::vec2(dx * pixels_per_point, dy * pixels_per_point))
        .collect();
    // В epaint 0.37 конструктора `PathShape::new` нет: та же структура задаётся литералом
    // (замкнутый заполненный контур; веер триангуляции растёт из кончика — первой точки).
    painter.add(egui::Shape::Path(egui::epaint::PathShape {
        points,
        closed: true,
        fill: egui::Color32::WHITE,
        stroke: egui::Stroke::new(1.0, egui::Color32::BLACK).into(),
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actual_rect_offsets_the_frame_from_the_area_corner() {
        let area = egui::Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(800.0, 600.0));
        let rect = actual_rect(area, (1920, 1080), 1.0, egui::vec2(-560.0, -240.0));
        assert_eq!(rect.min, egui::pos2(-460.0, -190.0), "угол области плюс прокрутка");
        assert_eq!(rect.size(), egui::vec2(1920.0, 1080.0), "натуральный размер кадра");
    }

    #[test]
    fn actual_rect_scales_natural_size_by_pixels_per_point() {
        // 100 % — один тексель на пиксель устройства: кадр 1500×900 px при масштабе
        // 1,5 занимает 1000×600 поинтов.
        let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
        let rect = actual_rect(area, (1500, 900), 1.5, egui::vec2(0.0, 0.0));
        assert_eq!(rect.size(), egui::vec2(1000.0, 600.0));
    }

    #[test]
    fn clamp_offset_centers_a_frame_smaller_than_the_area() {
        let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
        let mut offset = egui::vec2(-30.0, 10.0);
        clamp_offset(&mut offset, area, egui::vec2(400.0, 500.0));
        assert_eq!(offset, egui::vec2(200.0, 50.0), "меньший кадр по центру, прокрутки нет");
    }

    #[test]
    fn clamp_offset_keeps_a_bigger_frame_over_the_area() {
        let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
        let mut offset = egui::vec2(40.0, -900.0);
        clamp_offset(&mut offset, area, egui::vec2(1200.0, 1000.0));
        assert_eq!(
            offset,
            egui::vec2(0.0, -400.0),
            "правый край кадра у правого края области, нижний — у нижнего"
        );
    }
}
