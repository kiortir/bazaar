//! Диалоги и поповеры комнаты (5.6, 6.2, 6.5): поповер устройств, модальный «Что показать»
//! и вопросы о выходе во время записи.
//!
//! Каждый диалог — чистая машина состояния плюс рисование: состояние хранит экран
//! (`room_screen::Room`), машину двигают события сессии и действия пользователя.

use crate::screen_capture::{CaptureKind, CaptureTarget};
use crate::session::Device;
use crate::theme;
use crate::widgets::{self, check_mark, checkbox, level_bar, primary_button_on};

const LOADING: &str = "Собираем список мониторов и окон…";
const CANCEL: &str = "Отмена";
const SHOW: &str = "Показывать";
const ENHANCED: &str = "Улучшенное шумоподавление";

/// Данные поповера устройств (5.6); `level` — f32, поэтому без `Eq`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Devices<'a> {
    pub microphones: &'a [Device],
    pub outputs: &'a [Device],
    /// Идентификаторы выбранных; `None` — системное устройство по умолчанию.
    pub microphone: Option<&'a str>,
    pub output: Option<&'a str>,
    /// Включено ли улучшенное шумоподавление (DeepFilterNet 3).
    pub enhanced: bool,
    /// Уровень сигнала своего микрофона 0…1.
    pub level: f32,
    /// Опубликован ли микрофон: без него галочка неактивна, индикатор пуст.
    pub microphone_on: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogAction {
    SelectMicrophone(String),
    SelectOutput(String),
    ToggleEnhanced,
}

/// Подпись индикатора уровня: что он показывает.
pub fn level_caption(microphone_on: bool) -> &'static str {
    if microphone_on { "Уровень сигнала" } else { "Микрофон выключен" }
}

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
    #[allow(dead_code)] // до задачи 9: зовёт «Что показать»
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
                Picker::Listed { sources, chosen: None, error: None }
            }
            Err(error) => Picker::Failed(error),
        };
    }

    /// Клик по источнику в списке.
    #[allow(dead_code)] // до задачи 9: зовёт «Что показать»
    pub fn choose(&mut self, target: &CaptureTarget) {
        if let Picker::Listed { chosen, .. } = &mut self.state {
            *chosen = Some(target.clone());
        }
    }

    /// «Показывать» или Enter после выбора: отдаёт источник и закрывает диалог.
    #[allow(dead_code)] // до задачи 9: зовёт «Что показать»
    pub fn confirm(&mut self) -> Option<CaptureTarget> {
        let Picker::Listed { sources, chosen: Some(chosen), .. } = &self.state else {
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
    #[allow(dead_code)] // до задачи 9: причина от `UiEvent::ShareFailed`
    pub fn failed(&mut self, reason: String) {
        let Some((sources, chosen)) = self.remembered.clone() else { return };
        self.state = Picker::Listed { sources, chosen: Some(chosen), error: Some(reason) };
    }
}

/// Вопрос о выходе во время записи: что именно пользователь собирается сделать (6.5).
#[allow(dead_code)] // до задачи 9
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitQuestion {
    /// «Выйти»: комната → лобби.
    LeaveRoom,
    /// «Выйти с сервера» в меню: комната → «Ваши серверы» (решение 11).
    LeaveServer,
    /// Закрытие окна (MVP 7.5).
    CloseWindow,
}

#[allow(dead_code)] // до задачи 9
impl ExitQuestion {
    /// Текст вопроса — один на все три случая (решение 21).
    pub fn ask(self) -> &'static str {
        "Остановить запись и выйти из комнаты?"
    }

    /// Подпись подтверждающей кнопки.
    pub fn confirm(self) -> &'static str {
        match self {
            Self::CloseWindow => "Остановить запись и выйти",
            Self::LeaveRoom | Self::LeaveServer => "Выйти",
        }
    }
}

/// Пункт списка поповера и диалога: строка 34 px, текст слева, галочка справа у выбранного.
fn item(ui: &mut egui::Ui, id: egui::Id, text: &str, chosen: bool) -> bool {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 34.0), egui::Sense::hover());
    // Подсветка наведения с прошлого кадра: рисуется до содержимого, чтобы не закрыть текст.
    if ui.ctx().read_response(id).is_some_and(|previous| previous.hovered()) {
        ui.painter().rect_filled(rect, 8.0, egui::Color32::from_white_alpha(0x0F));
    }
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(10.0, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    let color = if chosen { theme::TEXT } else { theme::TEXT_SECONDARY };
    row.add(egui::Label::new(egui::RichText::new(text).size(13.0).color(color)).truncate());
    row.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if chosen {
            let (mark, _) = ui.allocate_exact_size(egui::vec2(15.0, 15.0), egui::Sense::hover());
            check_mark(ui.painter(), mark.center(), theme::IVORY);
        }
    });
    ui.interact(rect, id, egui::Sense::click()).clicked()
}

/// Заголовок раздела поповера: 13 px 600, вторым цветом.
fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(8.0);
    ui.label(egui::RichText::new(title).font(egui::FontId::new(13.0, theme::heavy_family())).color(theme::TEXT_SECONDARY));
    ui.add_space(2.0);
}

/// Поповер устройств над «▾», пока `open`; клик мимо и Esc закрывают.
pub fn show_devices(anchor: &egui::Response, open: &mut bool, devices: Devices<'_>) -> Vec<DialogAction> {
    let mut actions = Vec::new();
    if !*open {
        return actions;
    }
    let frame = egui::Frame::new()
        .fill(theme::RAISED)
        .stroke(egui::Stroke::new(1.0, theme::LINE_STRONG))
        .corner_radius(14.0)
        .inner_margin(egui::Margin::same(8))
        .shadow(egui::epaint::Shadow { offset: [0, 22], blur: 36, spread: 0, color: egui::Color32::from_black_alpha(0x8C) });
    egui::Popup::from_response(anchor)
        .open_bool(open)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .align(egui::RectAlign::TOP_END)
        .align_alternatives(&[egui::RectAlign::BOTTOM_END])
        .gap(10.0)
        .width(300.0)
        .frame(frame)
        .show(|ui| {
            section(ui, "Микрофон");
            for device in devices.microphones {
                let chosen = devices.microphone == Some(device.id.as_str());
                if item(ui, egui::Id::unique(("device", "microphone", &device.id)), &device.name, chosen) {
                    actions.push(DialogAction::SelectMicrophone(device.id.clone()));
                }
            }
            // Уровень сигнала своего микрофона; выключенный микрофон — пустая шкала.
            ui.add_space(8.0);
            ui.label(egui::RichText::new(level_caption(devices.microphone_on)).size(12.0).color(theme::TEXT_TERTIARY_RAISED));
            ui.add_space(6.0);
            level_bar(ui, devices.level, devices.microphone_on);
            ui.add_space(4.0);
            section(ui, "Выход");
            for device in devices.outputs {
                let chosen = devices.output == Some(device.id.as_str());
                if item(ui, egui::Id::unique(("device", "output", &device.id)), &device.name, chosen) {
                    actions.push(DialogAction::SelectOutput(device.id.clone()));
                }
            }
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);
            // Одна галочка (решение 20): снята — RNNoise, поставлена — DeepFilterNet 3;
            // при выключенном микрофоне неактивна.
            if checkbox(ui, devices.enhanced, ENHANCED, devices.microphone_on) {
                actions.push(DialogAction::ToggleEnhanced);
            }
        });
    actions
}

/// Рисует диалог «Что показать», пока он открыт. Возвращает источник, когда показ начинается
/// («Показывать» или Enter после выбора); клик по фону, «Отмена» и Esc закрывают диалог без показа.
#[allow(dead_code)] // до задачи 9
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
        ui.label(egui::RichText::new("Участники увидят только выбранный экран или окно").size(15.0).color(theme::TEXT_SECONDARY));
        ui.add_space(6.0);
        match &mut picker.state {
            Picker::Closed => {}
            Picker::Loading => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(14.0));
                    ui.label(egui::RichText::new(LOADING).small().color(theme::TEXT_TERTIARY));
                });
            }
            Picker::Failed(error) => {
                ui.label(egui::RichText::new(format!("Захват экрана недоступен: {error}")).small().color(theme::RED));
            }
            Picker::Listed { sources, chosen, error } => {
                if sources.is_empty() {
                    ui.label(egui::RichText::new("Не найдено ни одного монитора или окна").small().color(theme::TEXT_SECONDARY));
                } else {
                    egui::ScrollArea::vertical().max_height(320.0).id_salt("what-to-show-list").show(ui, |ui| {
                        let mut kind = None;
                        for source in &*sources {
                            if kind != Some(source.kind) {
                                kind = Some(source.kind);
                                section(ui, kind_heading(source.kind));
                            }
                            let chosen_here = chosen.as_ref() == Some(source);
                            if item(ui, egui::Id::unique(("source", source.kind as usize, source.id)), &source.label, chosen_here) {
                                *chosen = Some(source.clone());
                            }
                        }
                    });
                }
                // Показ с одного из этих источников не начался: причина остаётся в диалоге.
                if let Some(error) = error {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(format!("Не удалось начать показ экрана: {error}")).small().color(theme::RED));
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
    let enter =
        matches!(picker.state, Picker::Listed { chosen: Some(_), .. }) && ctx.input(|i| i.key_pressed(egui::Key::Enter));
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

/// Рисует вопрос о выходе. `Some(true)` — подтверждено, `Some(false)` — «Отмена», фон или Esc,
/// `None` — решения в этом кадре нет.
#[allow(dead_code)] // до задачи 9
pub fn show_exit_question(ctx: &egui::Context, question: ExitQuestion) -> Option<bool> {
    let mut answer = None;
    let response = egui::Modal::new(egui::Id::unique("room-exit-question")).show(ctx, |ui| {
        // «Узкий» диалог: 460 px; кнопки — как у вопроса «Забыть сервер».
        ui.set_min_width(460.0);
        ui.label(egui::RichText::new(question.ask()).font(egui::FontId::new(18.0, theme::heavy_family())));
        ui.add_space(14.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::button(ui, question.confirm()).clicked() {
                answer = Some(true);
            }
            if widgets::button(ui, CANCEL).clicked() {
                answer = Some(false);
            }
        });
    });
    // Фон или Esc — то же, что «Отмена».
    answer.or_else(|| response.should_close().then_some(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor() -> CaptureTarget {
        CaptureTarget { kind: CaptureKind::Screen, id: 1, label: "Монитор 1".to_string() }
    }

    fn window() -> CaptureTarget {
        CaptureTarget { kind: CaptureKind::Window, id: 7, label: "Документ — Word".to_string() }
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
        let Picker::Listed { sources, chosen, error } = &picker.state else { panic!("список показан") };
        assert_eq!(sources.as_slice(), &[monitor(), window()], "мониторы первыми");
        assert!(chosen.is_none() && error.is_none(), "ничего не выбрано, причины нет");
        assert_eq!(picker.confirm(), None, "ничего не выбрано — показ не начинается");
        picker.choose(&monitor());
        assert_eq!(picker.confirm(), Some(monitor()), "«Показывать» отдаёт источник и закрывает диалог");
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
        assert_eq!(picker.state, Picker::Failed("захват экрана недоступен на этой системе".to_string()));
        let mut picker = SourcePicker::default();
        picker.open();
        picker.listed(Ok(Vec::new()));
        assert!(matches!(&picker.state, Picker::Listed { sources, .. } if sources.is_empty()));
    }

    #[test]
    fn exit_questions_share_the_ask_and_name_their_confirming_button() {
        for question in [ExitQuestion::LeaveRoom, ExitQuestion::LeaveServer, ExitQuestion::CloseWindow] {
            assert_eq!(question.ask(), "Остановить запись и выйти из комнаты?");
        }
        assert_eq!(ExitQuestion::LeaveRoom.confirm(), "Выйти");
        assert_eq!(ExitQuestion::LeaveServer.confirm(), "Выйти");
        assert_eq!(ExitQuestion::CloseWindow.confirm(), "Остановить запись и выйти");
    }

    #[test]
    fn level_caption_names_the_microphone_state() {
        assert_eq!(level_caption(true), "Уровень сигнала");
        assert_eq!(level_caption(false), "Микрофон выключен");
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
        let shapes: Vec<_> = output.shapes.drain(..).collect();
        output.drop_without_applying_deltas();
        let drawn = shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) => {
                    Some(Drawn { text: text.galley.text().to_string(), rect: egui::Rect::from_min_size(text.pos, text.galley.size()) })
                }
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
        drawn.iter().find(|d| d.text == s).map(|d| d.rect.top()).unwrap_or_else(|| panic!("«{s}» не нарисован"))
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
        egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::default() }
    }

    /// «Нажимает» на текст `label` в открытом «Что показать»; возвращает результат кадра с отпусканием.
    fn click(ctx: &egui::Context, picker: &mut SourcePicker, label: &str) -> Option<CaptureTarget> {
        let drawn = texts_of(ctx, |ui| {
            let _ = show_what_to_show(ui.ctx(), picker);
        });
        let target = drawn.iter().find(|d| d.text == label).map(|d| d.rect.center()).unwrap_or_else(|| panic!("«{label}» не нарисован"));
        let _ = draw_frame(ctx, vec![press(target, true)], |ui| show_what_to_show(ui.ctx(), picker)).0;
        draw_frame(ctx, vec![press(target, false)], |ui| show_what_to_show(ui.ctx(), picker)).0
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
        assert!(top(&drawn, "Монитор 1") < top(&drawn, "Окна") && top(&drawn, "Окна") < top(&drawn, "Документ — Word"), "потом окна");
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
        assert!(text(&drawn, "Захват экрана недоступен: захват экрана недоступен на этой системе"));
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
        assert!(text(&drawn, "Не удалось начать показ экрана: захватчик не смог начать захват"), "причина — в диалоге");
        assert!(text(&drawn, "Монитор 1"), "список на месте: есть из чего выбрать другой источник");
    }

    #[test]
    fn share_starts_only_by_show_button_or_enter() {
        let ctx = egui::Context::default();
        // Клик по источнику выбирает его — показ не начинается.
        let mut picker = SourcePicker::default();
        listed(&mut picker, vec![monitor()]);
        assert_eq!(click(&ctx, &mut picker, "Монитор 1"), None, "выбор источника сам по себе показ не начинает");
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
        let (started, _, _) = draw_frame(&ctx, vec![key(egui::Key::Enter)], |ui| show_what_to_show(ui.ctx(), &mut picker));
        assert_eq!(started, Some(monitor()));
        assert!(picker.is_closed());

        let mut picker = SourcePicker::default();
        listed(&mut picker, vec![monitor()]);
        picker.choose(&monitor());
        let _ = texts_of(&ctx, |ui| {
            let _ = show_what_to_show(ui.ctx(), &mut picker);
        });
        let (started, _, _) = draw_frame(&ctx, vec![key(egui::Key::Escape)], |ui| show_what_to_show(ui.ctx(), &mut picker));
        assert_eq!(started, None);
        assert!(picker.is_closed(), "Esc закрывает диалог без показа");
    }

    #[test]
    fn exit_question_is_drawn_with_its_buttons() {
        let ctx = egui::Context::default();
        for (question, confirm) in [
            (ExitQuestion::LeaveRoom, "Выйти"),
            (ExitQuestion::LeaveServer, "Выйти"),
            (ExitQuestion::CloseWindow, "Остановить запись и выйти"),
        ] {
            let drawn = texts_of(&ctx, |ui| {
                let _ = show_exit_question(ui.ctx(), question);
            });
            assert!(text(&drawn, "Остановить запись и выйти из комнаты?"), "{question:?}: текст вопроса");
            assert!(text(&drawn, confirm) && text(&drawn, "Отмена"), "{question:?}: кнопки");
        }
        // Без клика решения нет.
        let (answer, _, _) = draw_frame(&ctx, Vec::new(), |ui| show_exit_question(ui.ctx(), ExitQuestion::LeaveRoom));
        assert_eq!(answer, None);
    }

    fn microphones() -> Vec<Device> {
        vec![Device { id: "m1".to_string(), name: "Микрофон (Logitech USB)".to_string() }]
    }

    fn outputs() -> Vec<Device> {
        vec![Device { id: "s1".to_string(), name: "Динамики (Realtek)".to_string() }]
    }

    fn devices<'a>(microphone_on: bool, microphones: &'a [Device], outputs: &'a [Device]) -> Devices<'a> {
        Devices {
            microphones,
            outputs,
            microphone: Some("m1"),
            output: None,
            enhanced: true,
            level: 0.4,
            microphone_on,
        }
    }

    /// Один кадр: «▾» внизу окна, поповер — над ним. Возвращает действия и тексты.
    fn draw_devices(
        ctx: &egui::Context,
        state: Devices<'_>,
        events: Vec<egui::Event>,
        open: &mut bool,
    ) -> (Vec<DialogAction>, Vec<Drawn>) {
        let (actions, drawn, _) = draw_frame(ctx, events, |ui| {
            let mut actions = Vec::new();
            ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                // «▾» — по центру внизу; поповер открывается над ним.
                let (_, anchor) = ui.allocate_exact_size(egui::vec2(26.0, 40.0), egui::Sense::click());
                actions = show_devices(&anchor, open, state);
            });
            actions
        });
        (actions, drawn)
    }

    fn devices_texts(ctx: &egui::Context, state: Devices<'_>) -> (Vec<DialogAction>, Vec<Drawn>) {
        let mut open = true;
        for _ in 0..2 {
            let _ = draw_devices(ctx, state, Vec::new(), &mut open);
        }
        draw_devices(ctx, state, Vec::new(), &mut open)
    }

    fn click_devices(ctx: &egui::Context, state: Devices<'_>, label: &str) -> Vec<DialogAction> {
        let mut open = true;
        let (_, drawn) = devices_texts(ctx, state);
        let target = drawn.iter().find(|d| d.text == label).map(|d| d.rect.center()).unwrap_or_else(|| panic!("«{label}» не нарисован"));
        let _ = draw_devices(ctx, state, vec![press(target, true)], &mut open);
        draw_devices(ctx, state, vec![press(target, false)], &mut open).0
    }

    #[test]
    fn devices_popover_lists_devices_and_one_checkbox() {
        let ctx = egui::Context::default();
        let microphones = microphones();
        let outputs = outputs();
        let state = devices(true, &microphones, &outputs);
        let (_, drawn) = devices_texts(&ctx, state);
        assert!(top(&drawn, "Микрофон") < top(&drawn, "Микрофон (Logitech USB)"), "список под своим заголовком");
        assert!(top(&drawn, "Микрофон (Logitech USB)") < top(&drawn, "Уровень сигнала"), "уровень между списками");
        assert!(top(&drawn, "Уровень сигнала") < top(&drawn, "Выход") && top(&drawn, "Выход") < top(&drawn, "Динамики (Realtek)"));
        assert!(top(&drawn, "Динамики (Realtek)") < top(&drawn, "Улучшенное шумоподавление"), "галочка — в конце");
        // Одна галочка (решение 20): отдельной «Шумоподавление» и запасных строк нет.
        assert!(!text(&drawn, "Шумоподавление"), "отдельной галочки RNNoise нет");
        assert!(!drawn.iter().any(|d| d.text.contains("встроенное")), "запасной строки нет");
    }

    #[test]
    fn off_microphone_disables_the_checkbox_and_names_itself() {
        let ctx = egui::Context::default();
        let microphones = microphones();
        let outputs = outputs();
        let off = devices(false, &microphones, &outputs);
        let (_, drawn) = devices_texts(&ctx, off);
        assert!(text(&drawn, "Микрофон выключен"), "вместо «Уровень сигнала»");
        assert!(!text(&drawn, "Уровень сигнала"));
        // Клик по неактивной галочке ничего не переключает; у включённого микрофона — переключает.
        assert!(click_devices(&ctx, off, "Улучшенное шумоподавление").is_empty());
        let on = devices(true, &microphones, &outputs);
        assert_eq!(click_devices(&ctx, on, "Улучшенное шумоподавление"), vec![DialogAction::ToggleEnhanced]);
        // Пункт списка выбирает устройство.
        assert_eq!(click_devices(&ctx, on, "Динамики (Realtek)"), vec![DialogAction::SelectOutput("s1".to_string())]);
    }
}
