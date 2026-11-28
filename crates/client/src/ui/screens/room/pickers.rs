//! Диалог «Что показать» (6.2): машина состояния `SourcePicker` и его рисование.
//! Список источников и последний выбор переживают закрытие: после неудачного запуска
//! диалог открывается снова с ними же (раздел 8).

use crate::share::capture::{CaptureKind, CaptureTarget};
use crate::ui::theme;
use crate::ui::widgets::{self, primary_button_on};

use super::dialogs::{CANCEL, item, section};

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
    pub fn is_closed(&self) -> bool {
        self.state == Picker::Closed
    }

    /// «Показать экран»: диалог открывается и ждёт список.
    pub fn open(&mut self) {
        self.state = Picker::Loading;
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

    /// Клик по источнику в списке.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "интерфейс для тестов «Что показать»: в проде выбор делает show_what_to_show напрямую"
        )
    )]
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
    /// выбором — предложить выбрать другой источник (раздел 8).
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
                    egui::ScrollArea::vertical()
                        .max_height(320.0)
                        .id_salt("what-to-show-list")
                        .show(ui, |ui| {
                            let mut kind = None;
                            for source in &*sources {
                                if kind != Some(source.kind) {
                                    kind = Some(source.kind);
                                    section(ui, kind_heading(source.kind));
                                }
                                let chosen_here = chosen.as_ref() == Some(source);
                                if item(
                                    ui,
                                    egui::Id::unique(("source", source.kind as usize, source.id)),
                                    &source.label,
                                    chosen_here,
                                ) {
                                    *chosen = Some(source.clone());
                                }
                            }
                        });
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
