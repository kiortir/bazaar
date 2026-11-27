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
            self.clear();
            target.set(None);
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

    /// Рисует кадр по пиксельной сетке и возвращает его прямоугольник в поинтах —
    /// по нему ложится курсор отдельным слоем. `None` — текстуры нет.
    pub(crate) fn show(&self, ui: &egui::Ui, area: egui::Rect, target: &ScreenTarget) -> Option<egui::Rect> {
        let Some(texture) = &self.texture else {
            return None;
        };
        let source = self.source?;
        let (rect, target_size) = screen_rect(area, (source.0 as u32, source.1 as u32), ui.ctx().pixels_per_point());
        target.set(Some(target_size));
        let size = texture.size_vec2();
        egui::Image::from_texture(egui::load::SizedTexture::new(texture, size)).paint_at(ui, rect);
        Some(rect)
    }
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

pub(crate) fn paint_cursor(ui: &egui::Ui, tip: egui::Pos2, pixels_per_point: f32) {
    let points = ARROW_OUTLINE
        .iter()
        .map(|(dx, dy)| tip + egui::vec2(dx * pixels_per_point, dy * pixels_per_point))
        .collect();
    // В epaint 0.37 конструктора `PathShape::new` нет: та же структура задаётся литералом
    // (замкнутый заполненный контур; веер триангуляции растёт из кончика — первой точки).
    ui.painter().add(egui::Shape::Path(egui::epaint::PathShape {
        points,
        closed: true,
        fill: egui::Color32::WHITE,
        stroke: egui::Stroke::new(1.0, egui::Color32::BLACK).into(),
    }));
}
