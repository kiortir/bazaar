//! Диалог «Что показать» (6.2): машина состояния `SourcePicker` и его рисование.
//! Список источников и последний выбор переживают закрытие: после неудачного запуска
//! диалог открывается снова с ними же (раздел 8).

use crate::share::capture::{CaptureKind, CaptureTarget, THUMB_HEIGHT, THUMB_MAX_WIDTH};
use crate::ui::theme;
use crate::ui::widgets::{self, primary_button_on};

use super::dialogs::{CANCEL, section};

const LOADING: &str = "Собираем список мониторов и окон…";
const SHOW: &str = "Показывать";
/// Резерв высоты под список и кнопки, пока список собирается: диалог не «прыгает»
/// размером, когда список приходит. Максимум списка — 320 (прокрутка), под ним
/// отступ и ряд кнопок.
const PICKER_RESERVED: f32 = 360.0;

#[cfg(test)]
mod tests;

/// Диалог «Что показать» (6.2). Список источников и последний выбор переживают закрытие:
/// после неудачного запуска диалог открывается снова с ними же (раздел 8).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SourcePicker {
    pub state: Picker,
    remembered: Option<(Vec<CaptureTarget>, CaptureTarget)>,
    /// Готовые миниатюры источников (OW-7): приходят фоном после списка. Живут на
    /// пикере, а не в `Listed`, чтобы пережить закрытие диалога и переоткрытие после
    /// неудачного показа — список тот же. Источник без миниатюры остаётся плиткой-
    /// подложкой с именем — диалог не ждёт картинок.
    thumbs: Vec<(CaptureKind, u64, egui::ColorImage)>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub enum Picker {
    #[default]
    Closed,
    /// Список мониторов и окон ещё собирается.
    Loading,
    Listed {
        sources: Vec<CaptureTarget>,
        chosen: Option<CaptureTarget>,
        /// Почему не начался прошлый показ с одним из этих источников.
        error: Option<String>,
    },
    /// Захват недоступен; в значении — причина.
    Failed(String),
}

impl SourcePicker {
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.state == Picker::Closed
    }

    /// «Показать экран»: диалог открывается и ждёт список. Миниатюры сбрасываются —
    /// каждое открытие генерирует их заново.
    pub fn open(&mut self) {
        self.state = Picker::Loading;
        self.thumbs.clear();
    }

    /// Миниатюра источника доехала. Применяется, если источник в текущем списке:
    /// устаревшая (список сменился, диалог закрыт) молча отбрасывается — содержимое
    /// миниатюры того же источника между открытиями различается несущественно,
    /// отдельного поколения, как у кадров показа, не заводим.
    pub fn thumbnail(&mut self, kind: CaptureKind, id: u64, image: egui::ColorImage) {
        let Picker::Listed { sources, .. } = &self.state else {
            return;
        };
        if !sources.iter().any(|source| source.kind == kind && source.id == id) {
            return;
        }
        if let Some(slot) = self
            .thumbs
            .iter_mut()
            .find(|(thumb_kind, thumb_id, _)| *thumb_kind == kind && *thumb_id == id)
        {
            slot.2 = image;
        } else {
            self.thumbs.push((kind, id, image));
        }
    }

    /// Список мониторов и окон пришёл. Его ждёт только открытый диалог: после «Отмена»
    /// поздний список окно не открывает. Мониторы идут первыми.
    pub fn listed(&mut self, result: Result<Vec<CaptureTarget>, String>) {
        if self.state != Picker::Loading {
            return;
        }
        self.state = match result {
            Ok(mut sources) => {
                sources.sort_by_key(|source| matches!(source.kind, CaptureKind::Window));
                Picker::Listed {
                    sources,
                    chosen: None,
                    error: None,
                }
            }
            Err(error) => Picker::Failed(error),
        };
    }

    /// Клик по источнику в списке. Интерфейс для тестов «Что показать»: в проде
    /// выбор делает `show_what_to_show` напрямую.
    pub fn choose(&mut self, target: &CaptureTarget) {
        if let Picker::Listed { chosen, .. } = &mut self.state {
            *chosen = Some(target.clone());
        }
    }

    /// «Показывать» или Enter после выбора: отдаёт источник и закрывает диалог.
    pub fn confirm(&mut self) -> Option<CaptureTarget> {
        let Picker::Listed {
            sources,
            chosen: Some(chosen),
            ..
        } = &self.state
        else {
            return None;
        };
        let confirmed = chosen.clone();
        self.remembered = Some((sources.clone(), confirmed.clone()));
        self.state = Picker::Closed;
        Some(confirmed)
    }

    /// «Отмена», фон или Esc.
    pub fn close(&mut self) {
        self.state = Picker::Closed;
    }

    /// Показ не начался: диалог открывается снова с причиной, прежним списком и прежним
    /// выбором — предложить выбрать другой источник (раздел 8). Миниатюры сохраняются
    /// сами: они живут на пикере, а список тот же.
    pub fn failed(&mut self, reason: String) {
        let Some((sources, chosen)) = self.remembered.clone() else {
            return;
        };
        self.state = Picker::Listed {
            sources,
            chosen: Some(chosen),
            error: Some(reason),
        };
    }
}

/// Рисует диалог «Что показать», пока он открыт. Возвращает источник, когда показ начинается
/// («Показывать» или Enter после выбора); клик по фону, «Отмена» и Esc закрывают диалог без показа.
pub fn show_what_to_show(ctx: &egui::Context, picker: &mut SourcePicker) -> Option<CaptureTarget> {
    if picker.is_closed() {
        return None;
    }
    let mut started = None;
    let mut cancelled = false;
    let response = egui::Modal::new(egui::Id::unique("room-what-to-show")).show(ctx, |ui| {
        // «Узкий» диалог: 460 px, как «Создать сервер».
        ui.set_min_width(460.0);
        ui.label(egui::RichText::new("Что показать").font(egui::FontId::new(18.0, theme::heavy_family())));
        ui.label(
            egui::RichText::new("Участники увидят только выбранный экран или окно")
                .size(15.0)
                .color(theme::TEXT_SECONDARY),
        );
        ui.add_space(6.0);
        match &mut picker.state {
            Picker::Closed => {}
            Picker::Loading => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(14.0));
                    ui.label(egui::RichText::new(LOADING).small().color(theme::TEXT_TERTIARY));
                });
                // Диалог сразу размером «со списком»: появление списка не растягивает его.
                ui.set_min_height(PICKER_RESERVED);
            }
            Picker::Failed(error) => {
                ui.label(
                    egui::RichText::new(format!("Захват экрана недоступен: {error}"))
                        .small()
                        .color(theme::RED),
                );
            }
            Picker::Listed { sources, chosen, error } => {
                if sources.is_empty() {
                    ui.label(
                        egui::RichText::new("Не найдено ни одного монитора или окна")
                            .small()
                            .color(theme::TEXT_SECONDARY),
                    );
                } else {
                    // Миниатюры — отдельное поле пикера: заиммированы с `state` одновременно
                    // только по полям, без пересечения.
                    let thumbs = &picker.thumbs;
                    egui::ScrollArea::vertical()
                        .max_height(320.0)
                        .id_salt("what-to-show-list")
                        .show(ui, |ui| draw_source_list(ui, sources, chosen, thumbs));
                }
                // Показ с одного из этих источников не начался: причина остаётся в диалоге.
                if let Some(error) = error {
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(format!("Не удалось начать показ экрана: {error}"))
                            .small()
                            .color(theme::RED),
                    );
                }
            }
        }
        if picker.state != Picker::Loading {
            ui.add_space(14.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let ready = matches!(&picker.state, Picker::Listed { chosen: Some(_), .. });
                if primary_button_on(ui, SHOW, ready).clicked() && ready {
                    started = picker.confirm();
                }
                if widgets::button(ui, CANCEL).clicked() {
                    cancelled = true;
                }
            });
        }
    });
    if picker.is_closed() {
        return started;
    }
    // Enter после выбора источника начинает показ; фон и Esc закрывают без показа.
    let enter = matches!(picker.state, Picker::Listed { chosen: Some(_), .. })
        && ctx.input(|i| i.key_pressed(egui::Key::Enter));
    if enter && started.is_none() {
        started = picker.confirm();
    } else if cancelled || response.should_close() {
        picker.close();
    }
    started
}

fn kind_heading(kind: CaptureKind) -> &'static str {
    match kind {
        CaptureKind::Screen => "Мониторы",
        CaptureKind::Window => "Окна",
    }
}

/// Список источников: разделы по виду, внутри — плитки по две в ряд (прототип
/// `#room,meShare,picker`).
fn draw_source_list(
    ui: &mut egui::Ui,
    sources: &[CaptureTarget],
    chosen: &mut Option<CaptureTarget>,
    thumbs: &[(CaptureKind, u64, egui::ColorImage)],
) {
    let mut groups: Vec<(CaptureKind, Vec<&CaptureTarget>)> = Vec::new();
    for source in sources {
        match groups.last_mut() {
            Some((kind, group)) if *kind == source.kind => group.push(source),
            _ => groups.push((source.kind, vec![source])),
        }
    }
    for (kind, group) in &groups {
        section(ui, kind_heading(*kind));
        for pair in group.chunks(2) {
            ui.horizontal(|ui| {
                for source in pair {
                    let thumb = thumbs
                        .iter()
                        .find(|(thumb_kind, thumb_id, _)| *thumb_kind == source.kind && *thumb_id == source.id)
                        .map(|(.., image)| image);
                    let chosen_here = chosen.as_ref() == Some(*source);
                    if tile(ui, source, thumb, chosen_here) {
                        *chosen = Some((*source).clone());
                    }
                }
            });
        }
    }
}

/// Плитка источника (OW-7): картинка высотой 117 px (пока миниатюра не доехала —
/// подложка), подпись 13 px под ней; выбранная — синяя рамка. Подпись — доступное
/// имя плитки: сценарии приёмки выбирают источник по имени. `true` — плитка кликнута.
fn tile(ui: &mut egui::Ui, source: &CaptureTarget, thumb: Option<&egui::ColorImage>, chosen: bool) -> bool {
    // «почему»: модульная математика плитки — размеры кадров и области в диапазоне
    // макета, переводы размеров картинки в f32 намеренны.
    #![expect(
        clippy::cast_precision_loss,
        reason = "стороны миниатюры в f32: значения крошечные, точность не теряется"
    )]
    let (image_w, image_h) = match thumb {
        Some(image) => (image.width() as f32, image.height() as f32),
        None => (THUMB_MAX_WIDTH as f32, THUMB_HEIGHT as f32),
    };
    let tile_h = image_h + 4.0 + 16.0;
    let (rect, hover) = ui.allocate_exact_size(egui::vec2(image_w, tile_h), egui::Sense::hover());
    if hover.hovered() {
        ui.painter()
            .rect_filled(rect, 10.0, egui::Color32::from_white_alpha(0x0F));
    }
    let image_area = egui::Rect::from_min_size(rect.left_top(), egui::vec2(image_w, image_h));
    match thumb {
        Some(image) => {
            // Кэш egui: картинка грузится один раз и обновляется только при смене;
            // вне открытого диалога кэш выгружается сам. Картинка — текстурированный
            // прямоугольник, как у показа экрана (`ScreenTexture::show`).
            let texture = ui.ctx().load_texture_cached(
                "picker-thumb",
                egui::Id::unique(("picker-thumb", source.kind as usize, source.id)),
                image.clone(),
                egui::TextureOptions::LINEAR,
            );
            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            ui.painter().add(
                egui::epaint::RectShape::filled(image_area, egui::CornerRadius::ZERO, egui::Color32::WHITE)
                    .with_texture(texture.id(), uv),
            );
        }
        None => {
            ui.painter().rect_filled(image_area, 10.0, theme::SURFACE);
        }
    }
    ui.painter().text(
        egui::pos2(rect.center().x, image_area.bottom() + 4.0),
        egui::Align2::CENTER_TOP,
        &source.label,
        egui::FontId::proportional(13.0),
        if chosen { theme::TEXT } else { theme::TEXT_SECONDARY },
    );
    if chosen {
        // Синяя рамка выбранной плитки (прототип).
        ui.painter().rect_stroke(
            rect,
            10.0,
            egui::Stroke::new(2.0, theme::BLUE),
            egui::StrokeKind::Inside,
        );
    }
    // Плитка регистрируется последней: хит-тест egui отдаёт клик нарисованному позже,
    // и клик по любому месту плитки, включая подпись, доходит до неё (как в `item`).
    let response = ui.interact(
        rect,
        egui::Id::unique(("source", source.kind as usize, source.id)),
        egui::Sense::click(),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &source.label));
    response.clicked()
}
