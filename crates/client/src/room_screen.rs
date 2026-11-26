//! Окно встречи: верхняя панель, «Смотрю», список участников и основная область с экраном.

use std::time::Instant;

use kiotalk_core::screen;

use crate::screen_capture::{CaptureKind, CaptureTarget};
use crate::screen_cursor::{CursorState, CursorView};
use crate::screen_view::{LatestFrame, ScreenTarget};
use crate::session::{CONNECTION_CONNECTED, Device, ParticipantRow, RecordingState, Sharing};

/// Просьба окна встречи к приложению.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoomAction {
    ToggleMicrophone,
    /// Переключает RNNoise в тракте микрофона.
    ToggleNoiseSuppression,
    /// Переключает улучшенное шумоподавление (DeepFilterNet 3) в тракте микрофона.
    ToggleEnhancedNoiseSuppression,
    /// Аргумент — идентификатор устройства, `Device::id`.
    SelectMicrophone(String),
    SelectOutput(String),
    /// Открывает выбор папки для новой записи.
    StartRecording,
    StopRecording,
    /// Открывает выбор монитора или окна для показа.
    PickScreenSource,
    /// Показывает выбранный монитор или окно.
    StartScreenShare(CaptureTarget),
    StopScreenShare,
    /// Смотреть экран участника; `None` — «Ничего».
    Watch(Option<String>),
    /// Копирует ссылку на текущую встречу.
    CopyLink,
    Leave,
    HideNotice,
}

/// Действие в вопросе о выходе во время записи.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitAction {
    /// Остановить запись и закрыть окно.
    Leave,
    /// Остаться во встрече.
    Cancel,
}

/// Выбор того, что показывать.
#[derive(Debug, Default, PartialEq, Eq)]
pub enum SourcePicker {
    #[default]
    Closed,
    /// Список мониторов и окон ещё собирается.
    Loading,
    Listed(Vec<CaptureTarget>),
    /// Захват недоступен; в значении — причина.
    Failed(String),
}

/// Данные, по которым рисуется окно встречи.
#[derive(Clone, Copy)]
pub struct RoomState<'a> {
    pub room: &'a str,
    pub connection: &'a str,
    pub participants: &'a [ParticipantRow],
    pub microphones: &'a [Device],
    pub outputs: &'a [Device],
    /// Идентификаторы выбранных устройств; `None` — системное устройство по умолчанию.
    pub microphone: Option<&'a str>,
    pub output: Option<&'a str>,
    /// Включён ли RNNoise в тракте микрофона.
    pub noise_suppression: bool,
    /// Включено ли улучшенное шумоподавление (DeepFilterNet 3, спека A9).
    pub enhanced_noise_suppression: bool,
    /// Запись на этом компьютере.
    pub recording: &'a RecordingState,
    /// Показ своего экрана.
    pub sharing: &'a Sharing,
    /// Чей экран смотрят; `None` — «Ничего».
    pub watching: Option<&'a str>,
    /// Кто из остальных участников пишет встречу.
    pub recorders: &'a [String],
    pub notice: Option<&'a str>,
}

const DEFAULT_DEVICE: &str = "По умолчанию";

/// Галочка улучшенного шумоподавления активна, когда включены микрофон и «Шумоподавление»
/// (спека A9, раздел 5).
fn enhanced_enabled(microphone_on: bool, noise_suppression: bool) -> bool {
    microphone_on && noise_suppression
}

/// Подсказка индикатора «ШП» называет работающий фильтр (спека A9, раздел 5): без
/// «Шумоподавления» улучшенное не действует, даже если галочка включена.
fn suppression_hint(noise_suppression: bool, enhanced: bool) -> &'static str {
    if noise_suppression && enhanced {
        "Шумоподавление микрофона (DeepFilterNet 3): клавиатура и фон чистятся глубже; шёпот может ослаблять, задержка +30 мс"
    } else {
        "Шумоподавление микрофона (RNNoise): клавиатура и фон; шёпот может ослаблять"
    }
}

/// Рисует окно встречи и возвращает действия пользователя за этот кадр.
pub fn show(
    ui: &mut egui::Ui,
    state: RoomState<'_>,
    picker: &mut SourcePicker,
    screen: &ScreenTexture,
    screen_target: &ScreenTarget,
    cursor_state: &CursorState,
    cursor_view: &mut CursorView,
) -> Vec<RoomAction> {
    let mut actions = Vec::new();
    let reconnecting = state.connection != CONNECTION_CONNECTED;
    let microphone_on = state.participants.iter().any(|row| row.is_self && row.microphone_on);

    egui::Panel::top("room_top").show(ui, |ui| {
        ui.horizontal(|ui| {
            let caption = if microphone_on { "Микрофон: вкл" } else { "Микрофон: выкл" };
            if ui.selectable_label(microphone_on, caption).clicked() {
                actions.push(RoomAction::ToggleMicrophone);
            }
            // Меню микрофона: устройства и переключатель шумоподавления рядом — всё,
            // что меняет звук микрофона, живёт в одном месте.
            let mic_caption = state
                .microphone
                .and_then(|id| state.microphones.iter().find(|device| device.id == id))
                .map_or(DEFAULT_DEVICE, |device| device.name.as_str());
            let mut noise_suppression = state.noise_suppression;
            let mut enhanced_noise_suppression = state.enhanced_noise_suppression;
            let mut mic_choice = None;
            egui::ComboBox::from_id_salt("microphone").selected_text(mic_caption).show_ui(ui, |ui| {
                ui.add_enabled(microphone_on, egui::Checkbox::new(&mut noise_suppression, "Шумоподавление"));
                ui.add_enabled(
                    enhanced_enabled(microphone_on, noise_suppression),
                    egui::Checkbox::new(&mut enhanced_noise_suppression, "Улучшенное шумоподавление"),
                )
                .on_disabled_hover_text("Сначала включите «Шумоподавление»");
                ui.separator();
                for device in state.microphones {
                    if ui
                        .selectable_label(state.microphone == Some(device.id.as_str()), device.name.as_str())
                        .clicked()
                    {
                        mic_choice = Some(device.id.clone());
                    }
                }
            });
            if noise_suppression != state.noise_suppression {
                actions.push(RoomAction::ToggleNoiseSuppression);
            }
            if enhanced_noise_suppression != state.enhanced_noise_suppression {
                actions.push(RoomAction::ToggleEnhancedNoiseSuppression);
            }
            if let Some(id) = mic_choice {
                actions.push(RoomAction::SelectMicrophone(id));
            }
            device_picker(ui, "output", state.outputs, state.output, RoomAction::SelectOutput, &mut actions);
            // Индикатор — состояние переключателя RNNoise, а не встроенной обработки SDK:
            // встроенной у тракта микрофона больше нет.
            ui.label(if state.noise_suppression { "ШП Вкл" } else { "ШП Выкл" })
                .on_hover_text(suppression_hint(state.noise_suppression, state.enhanced_noise_suppression));
            if reconnecting {
                ui.colored_label(egui::Color32::YELLOW, "Переподключение…");
            }
        });
        ui.horizontal(|ui| {
            match state.sharing {
                Sharing::Idle => {
                    if ui.button("Экран").clicked() {
                        actions.push(RoomAction::PickScreenSource);
                    }
                }
                Sharing::Starting => {
                    ui.add_enabled(false, egui::Button::new("Экран")).on_disabled_hover_text("Показ вот-вот начнётся");
                    ui.spinner();
                }
                Sharing::Active(title) => {
                    if ui.button("Закончить показ").clicked() {
                        actions.push(RoomAction::StopScreenShare);
                    }
                    ui.label(format!("Показ: {title}"));
                }
            }
            recording_controls(ui, state.recording, &mut actions);
            if ui.button("Пригласить").clicked() {
                actions.push(RoomAction::CopyLink);
            }
            if ui.button("Покинуть встречу").clicked() {
                actions.push(RoomAction::Leave);
            }
        });
        if let RecordingState::Active(folder) = state.recording {
            ui.add(
                egui::Label::new(egui::RichText::new(format!("Пишется в {}", folder.display())).weak()).truncate(),
            );
        }
    });

    egui::Panel::right("room_participants").resizable(false).default_size(280.0).show(ui, |ui| {
        // Смотрят не больше одного экрана; показывающие идут в порядке списка участников.
        ui.label("Смотрю:");
        if ui.radio(state.watching.is_none(), "Ничего").clicked() {
            actions.push(RoomAction::Watch(None));
        }
        for row in state.participants.iter().filter(|row| row.screen_on && !row.is_self) {
            let selected = state.watching == Some(row.identity.as_str());
            if ui.radio(selected, &row.name).clicked() {
                actions.push(RoomAction::Watch(Some(row.identity.clone())));
            }
        }
        ui.separator();
        ui.heading("Участники");
        ui.separator();
        for row in state.participants {
            ui.horizontal(|ui| {
                // Метка говорящего стоит всегда, только меняет цвет: список не прыггал бы.
                let color = if row.speaking { egui::Color32::GREEN } else { egui::Color32::TRANSPARENT };
                ui.colored_label(color, "*");
                let name = if row.is_self { format!("{} (вы)", row.name) } else { row.name.clone() };
                ui.label(name);
                if !row.microphone_on {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.weak("микр. выкл"));
                }
            });
        }
        // Раздел «Пишут» стоит внизу панели, как в макете окна встречи.
        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            ui.label(recorders_line(state.recorders)).on_hover_text(
                "Эти участники сохраняют встречу на свой компьютер",
            );
            ui.separator();
        });
    });

    egui::CentralPanel::default().show(ui, |ui| {
        if let Some(notice) = state.notice {
            ui.horizontal(|ui| {
                ui.colored_label(egui::Color32::YELLOW, notice);
                if ui.small_button("Скрыть").clicked() {
                    actions.push(RoomAction::HideNotice);
                }
            });
            ui.separator();
        }
        // Смотрим чей-то экран: рисуется по пиксельной сетке — натуральный размер, если помещается, иначе вписанный.
        let watched = state
            .watching
            .and_then(|identity| state.participants.iter().find(|row| row.identity == identity));
        match watched {
            Some(row) if screen.size().is_some() => {
                let height = screen.size().expect("только что проверено").1;
                let codec = (!row.screen_codec.is_empty()).then(|| format!(" · {}", row.screen_codec)).unwrap_or_default();
                // Выбор переживает конец показа: пока показывающий не показывает, в области стоит последний кадр.
                let ended = (!row.screen_on).then_some(" (последний кадр)").unwrap_or_default();
                ui.label(format!("Экран: {}, {height}p{codec}{ended}", row.name));
                let rect = screen.show(ui, ui.available_rect_before_wrap(), screen_target);
                if let Some(rect) = rect {
                    cursor_view.observe(state.watching, cursor_state);
                    if let Some((x, y)) = cursor_view.tick(Instant::now()) {
                        let pp = ui.ctx().pixels_per_point();
                        paint_cursor(ui, egui::pos2(rect.left() + x * rect.width(), rect.top() + y * rect.height()), pp);
                    }
                }
            }
            // Выбран, но первый кадр ещё не пришёл.
            Some(row) => placeholder(ui, format!("Ждём экран: {}", row.name)),
            // Показывающий вышел: последний кадр остаётся до смены выбора, имени уже нет.
            None if state.watching.is_some() && screen.size().is_some() => {
                let rect = screen.show(ui, ui.available_rect_before_wrap(), screen_target);
                if let Some(rect) = rect {
                    cursor_view.observe(state.watching, cursor_state);
                    if let Some((x, y)) = cursor_view.tick(Instant::now()) {
                        let pp = ui.ctx().pixels_per_point();
                        paint_cursor(ui, egui::pos2(rect.left() + x * rect.width(), rect.top() + y * rect.height()), pp);
                    }
                }
            }
            // Выбран, но показывающего нет в списке: зритель переподключается и ждёт его возвращения.
            None if state.watching.is_some() => placeholder(ui, "Ждём экран…".to_string()),
            None => placeholder(ui, state.room.to_string()),
        }
    });

    show_source_picker(ui.ctx(), picker, &mut actions);

    actions
}

/// Рисует вопрос о выходе во время записи и возвращает действие за этот кадр.
pub fn show_exit_confirmation(ctx: &egui::Context) -> Vec<ExitAction> {
    let mut actions = Vec::new();
    egui::Window::new("Идёт запись")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.label("Закрыть окно? Запись будет остановлена и сохранена.");
            ui.horizontal(|ui| {
                if ui.button("Остановить запись и выйти").clicked() {
                    actions.push(ExitAction::Leave);
                }
                if ui.button("Отмена").clicked() {
                    actions.push(ExitAction::Cancel);
                }
            });
        });
    actions
}

/// Рисует выбор источника показа, если он открыт. Выбор источника закрывает окно.
fn show_source_picker(ctx: &egui::Context, picker: &mut SourcePicker, actions: &mut Vec<RoomAction>) {
    if *picker == SourcePicker::Closed {
        return;
    }
    let (mut open, mut close) = (true, false);
    egui::Window::new("Что показать")
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            match picker {
                SourcePicker::Closed => {}
                SourcePicker::Loading => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Собираем список мониторов и окон…");
                    });
                }
                SourcePicker::Failed(error) => {
                    ui.colored_label(egui::Color32::RED, format!("Захват экрана недоступен: {error}"));
                }
                SourcePicker::Listed(sources) if sources.is_empty() => {
                    ui.label("Не найдено ни одного монитора или окна");
                }
                SourcePicker::Listed(sources) => {
                    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                        let mut kind = None;
                        for source in sources {
                            if kind != Some(source.kind) {
                                kind = Some(source.kind);
                                ui.strong(kind_heading(source.kind));
                            }
                            if ui.selectable_label(false, &source.label).clicked() {
                                actions.push(RoomAction::StartScreenShare(source.clone()));
                                close = true;
                            }
                        }
                    });
                }
            }
            if *picker != SourcePicker::Loading && ui.button("Отмена").clicked() {
                close = true;
            }
        });
    // Окно закрыли крестиком, выбрали источник или нажали «Отмена».
    if !open || close {
        *picker = SourcePicker::Closed;
    }
}

fn kind_heading(kind: CaptureKind) -> &'static str {
    match kind {
        CaptureKind::Screen => "Мониторы",
        CaptureKind::Window => "Окна",
    }
}

/// Заглушка основной области: название встречи или состояние экрана.
fn placeholder(ui: &mut egui::Ui, text: String) {
    ui.with_layout(egui::Layout::centered_and_justified(egui::Direction::TopDown), |ui| {
        ui.heading(text);
    });
}

/// Кадр показываемого экрана в текстуре окна.
#[derive(Default)]
pub struct ScreenTexture {
    texture: Option<egui::TextureHandle>,
    /// Номер кадра, который загружен.
    loaded: Option<u64>,
    /// Исходный размер кадра, пикселей: изображение в текстуре может быть уменьшенной
    /// копией, подпись и прямоугольник показа считаются по исходному. `None` — кадра ещё нет.
    source: Option<(usize, usize)>,
}

impl ScreenTexture {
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
            None => self.texture = Some(ctx.load_texture("screen", frame.image, options)),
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
    fn show(&self, ui: &egui::Ui, area: egui::Rect, target: &ScreenTarget) -> Option<egui::Rect> {
        let Some(texture) = &self.texture else {
            return None;
        };
        let Some(source) = self.source else {
            return None;
        };
        let (rect, target_size) =
            screen_rect(area, (source.0 as u32, source.1 as u32), ui.ctx().pixels_per_point());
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
fn screen_rect(area: egui::Rect, source: (u32, u32), pixels_per_point: f32) -> (egui::Rect, (u32, u32)) {
    let ((origin_x, origin_y), (area_width, area_height)) =
        screen::area_in_pixels((area.left(), area.top()), (area.width(), area.height()), pixels_per_point);
    let fit = screen::fitted(source, (area_width, area_height));
    let rect = egui::Rect::from_min_size(
        egui::pos2(
            (origin_x + fit.left as i32) as f32 / pixels_per_point,
            (origin_y + fit.top as i32) as f32 / pixels_per_point,
        ),
        egui::vec2(fit.width as f32 / pixels_per_point, fit.height as f32 / pixels_per_point),
    );
    (rect, (fit.width, fit.height))
}

/// Классический указатель: белый с чёрной обводкой, кончик — точка курсора.
/// Координаты контура — в физических пикселях устройства, как у системного курсора.
/// Порядок точек — по часовой на экране (ось y вниз): тесселлятор epaint требует
/// «preferred winding order is clockwise», иначе реверсирует путь, и веер заливки
/// растёт уже не из кончика — заливка лезет за контур по вогнутой выемке.
const ARROW_OUTLINE: &[(f32, f32)] = &[
    (0.0, 0.0),
    (10.0, 11.5),
    (5.5, 11.5),
    (8.0, 17.0),
    (6.0, 18.0),
    (3.5, 12.5),
    (0.0, 16.0),
];

fn paint_cursor(ui: &egui::Ui, tip: egui::Pos2, pixels_per_point: f32) {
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

/// Кнопка «Запись», а пока идёт запись — индикатор и кнопка «Остановить запись».
fn recording_controls(ui: &mut egui::Ui, recording: &RecordingState, actions: &mut Vec<RoomAction>) {
    match recording {
        RecordingState::Idle | RecordingState::Finished(_) => {
            if ui.button("Запись").clicked() {
                actions.push(RoomAction::StartRecording);
            }
        }
        RecordingState::Active(_) => {
            ui.colored_label(egui::Color32::RED, "● Идёт запись");
            if ui.button("Остановить запись").clicked() {
                actions.push(RoomAction::StopRecording);
            }
        }
    }
}

/// Строка «Пишут»: имена через запятую или прочерк, когда не пишет никто.
fn recorders_line(recorders: &[String]) -> String {
    if recorders.is_empty() {
        "Пишут: —".to_string()
    } else {
        format!("Пишут: {}", recorders.join(", "))
    }
}

/// Выпадающий список устройств. Показывает имя выбранного устройства или «По умолчанию».
fn device_picker(
    ui: &mut egui::Ui,
    id_salt: &'static str,
    devices: &[Device],
    selected: Option<&str>,
    action: fn(String) -> RoomAction,
    actions: &mut Vec<RoomAction>,
) {
    let caption = selected
        .and_then(|id| devices.iter().find(|device| device.id == id))
        .map_or(DEFAULT_DEVICE, |device| device.name.as_str());
    let mut choice = None;
    egui::ComboBox::from_id_salt(id_salt).selected_text(caption).show_ui(ui, |ui| {
        for device in devices {
            if ui.selectable_label(selected == Some(device.id.as_str()), device.name.as_str()).clicked() {
                choice = Some(device.id.clone());
            }
        }
    });
    if let Some(id) = choice {
        actions.push(action(id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen_cursor;

    #[test]
    fn screen_rect_maps_the_area_to_whole_device_pixels() {
        let (rect, target) = screen_rect(
            egui::Rect::from_min_size(egui::pos2(100.33, 50.2), egui::vec2(800.0, 600.0)),
            (1920, 1080),
            1.5,
        );
        // Область 1200×900 px с началом (150, 75): кадр 1920×1080 → 1200×675, тесна ширина,
        // чётность даёт 674, отступ (900−674)/2 = 113 px сверху. Начало результата — от
        // округлённого начала области.
        assert_eq!(target, (1200, 674));
        assert_eq!(rect.min.x, 150.0 / 1.5, "начало области встало на пиксельную сетку");
        assert_eq!(rect.min.y, (75.0 + 113.0) / 1.5);
        assert_eq!((rect.width(), rect.height()), (800.0, 674.0 / 1.5));
    }

    #[test]
    fn screen_rect_at_100_percent_keeps_pixels() {
        let (rect, target) = screen_rect(
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0)),
            (400, 300),
            1.0,
        );
        assert_eq!(target, (400, 300));
        assert_eq!(rect, egui::Rect::from_min_size(egui::pos2(200.0, 150.0), egui::vec2(400.0, 300.0)));
    }

    fn row(identity: &str, name: &str) -> ParticipantRow {
        ParticipantRow {
            identity: identity.to_string(),
            name: name.to_string(),
            is_self: false,
            speaking: false,
            microphone_on: false,
            screen_on: false,
            screen_codec: String::new(),
        }
    }

    /// Состояние окна: запись не идёт, никто не пишет.
    fn state<'a>(
        participants: &'a [ParticipantRow],
        sharing: &'a Sharing,
        watching: Option<&'a str>,
    ) -> RoomState<'a> {
        static IDLE: RecordingState = RecordingState::Idle;
        static NO_RECORDERS: [String; 0] = [];

        RoomState {
            room: "room1",
            connection: CONNECTION_CONNECTED,
            participants,
            microphones: &[],
            outputs: &[],
            microphone: None,
            output: None,
            noise_suppression: false,
            enhanced_noise_suppression: false,
            recording: &IDLE,
            sharing,
            watching,
            recorders: &NO_RECORDERS,
            notice: None,
        }
    }

    /// Нарисованные тексты кадра с их положением.
    type Texts = Vec<(String, egui::Pos2)>;

    /// Рисует окно без экрана и возвращает действия пользователя, нарисованные тексты
    /// и фигуры кадра. Подпись попадает в тексты, только если она не обрезана:
    /// так проверяется видимость.
    fn show_offscreen(
        ctx: &egui::Context,
        state: RoomState<'_>,
        picker: &mut SourcePicker,
        screen: &ScreenTexture,
    ) -> (Vec<RoomAction>, Texts, Vec<egui::epaint::ClippedShape>) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))),
            ..Default::default()
        };
        let mut cursor_view = CursorView::default();
        // Первым кадром верхняя панель узнаёт свою высоту и обрезает нижние ряды; смотрим второй.
        ctx.run_ui(input.clone(), |ui| {
            show(ui, state, picker, screen, &ScreenTarget::default(), &CursorState::default(), &mut cursor_view);
        })
        .drop_without_applying_deltas();
        let mut actions = Vec::new();
        let mut output =
            ctx.run_ui(input, |ui| actions = show(ui, state, picker, screen, &ScreenTarget::default(), &CursorState::default(), &mut cursor_view));
        let shapes: Vec<egui::epaint::ClippedShape> = output.shapes.drain(..).collect();
        output.drop_without_applying_deltas();
        let texts = shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) => Some((text.galley.text().to_string(), text.pos)),
                _ => None,
            })
            .collect();
        (actions, texts, shapes)
    }

    /// Положение текста, который начинается с `prefix`.
    fn position(texts: &Texts, prefix: &str) -> Option<egui::Pos2> {
        texts.iter().find(|(text, _)| text.starts_with(prefix)).map(|(_, pos)| *pos)
    }

    /// Число текстов, которые начинаются с `prefix`.
    fn count(texts: &Texts, prefix: &str) -> usize {
        texts.iter().filter(|(text, _)| text.starts_with(prefix)).count()
    }

    /// Прямоугольник кадра экрана среди фигур кадра.
    fn image_rect(shapes: &[egui::epaint::ClippedShape]) -> Option<egui::Rect> {
        shapes.iter().find_map(|clipped| match &clipped.shape {
            egui::Shape::Rect(rect) if rect.fill_texture_id() != egui::TextureId::default() => Some(rect.rect),
            _ => None,
        })
    }

    /// Текстура с загруженным белым кадром 64×36.
    /// Текстура намеренно не совпадает с source: тест различает расчёт прямоугольника от исходного размера кадра, а не от размера текстуры.
    fn loaded_screen(ctx: &egui::Context) -> ScreenTexture {
        let frames = LatestFrame::default();
        frames.replace(frames.generation(), (36, 36), egui::ColorImage::filled([64, 36], egui::Color32::WHITE));
        let mut screen = ScreenTexture::default();
        screen.refresh(ctx, &frames, &ScreenTarget::default());
        screen
    }

    #[test]
    fn recorders_line_lists_names_or_a_dash() {
        assert_eq!(recorders_line(&[]), "Пишут: —");
        let names = ["Анна".to_string(), "Борис".to_string()];
        assert_eq!(recorders_line(&names), "Пишут: Анна, Борис");
    }

    #[test]
    fn enhanced_checkbox_is_enabled_only_with_suppression() {
        assert!(enhanced_enabled(true, true));
        assert!(!enhanced_enabled(true, false), "при выключенном «Шумоподавлении» галочка неактивна");
        assert!(!enhanced_enabled(false, true), "при выключенном микрофоне галочка неактивна");
    }

    #[test]
    fn suppression_hint_names_the_working_filter() {
        assert!(suppression_hint(true, true).contains("DeepFilterNet 3"));
        assert!(suppression_hint(true, false).contains("RNNoise"));
        assert!(suppression_hint(false, true).contains("RNNoise"), "без шумоподавления DFN не работает");
    }

    #[test]
    fn recorders_are_shown_at_the_bottom_of_the_side_panel() {
        let ctx = egui::Context::default();
        let participants = [row("me", "Я"), row("a", "Анна")];
        let names = ["Анна".to_string()];
        let base = state(&participants, &Sharing::Idle, None);
        let (_, texts, _) = show_offscreen(&ctx, RoomState { recorders: &names, ..base }, &mut SourcePicker::Closed, &mut ScreenTexture::default());
        let recorders = position(&texts, "Пишут: Анна").expect("строка «Пишут» нарисована");
        let heading = position(&texts, "Участники").expect("заголовок нарисован");
        let watching = position(&texts, "Смотрю:").expect("раздел «Смотрю» нарисован");
        assert!(recorders.x > 1000.0, "раздел в правой панели: {recorders:?}");
        assert!(recorders.y > 700.0, "раздел прижат к низу окна: {recorders:?}");
        assert!(watching.y < 60.0, "«Смотрю» в самом верху панели: {watching:?}");
        assert!(heading.y > watching.y && heading.y < 120.0, "участники ниже «Смотрю»: {heading:?}");
    }

    #[test]
    fn idle_recording_offers_to_start_and_active_to_stop() {
        let ctx = egui::Context::default();
        let participants = [row("me", "Я")];
        let base = state(&participants, &Sharing::Idle, None);
        let (actions, texts, _) = show_offscreen(&ctx, base, &mut SourcePicker::Closed, &mut ScreenTexture::default());
        assert!(actions.is_empty(), "без кликов действий нет");
        assert!(position(&texts, "Запись").is_some(), "есть кнопка «Запись»");
        assert!(position(&texts, "Пишется в").is_none());

        let active = RecordingState::Active(std::path::PathBuf::from("C:/Записи/встреча"));
        let (_, texts, _) = show_offscreen(
            &ctx,
            RoomState { recording: &active, ..base },
            &mut SourcePicker::Closed,
            &mut ScreenTexture::default(),
        );
        assert!(position(&texts, "● Идёт запись").is_some());
        assert!(position(&texts, "Остановить запись").is_some());
        assert!(position(&texts, "Пишется в C:/Записи/встреча").is_some());
        assert!(position(&texts, "Запись").is_none(), "кнопки «Запись» больше нет");
    }

    #[test]
    fn screen_button_offers_to_pick_or_to_stop_the_share() {
        let ctx = egui::Context::default();
        let participants = [row("me", "Я")];
        let base = state(&participants, &Sharing::Idle, None);
        let (actions, texts, _) = show_offscreen(&ctx, base, &mut SourcePicker::Closed, &mut ScreenTexture::default());
        assert!(actions.is_empty());
        assert!(position(&texts, "Экран").is_some(), "есть кнопка «Экран»");
        assert!(position(&texts, "Закончить показ").is_none());

        let sharing = Sharing::Active("Монитор 1".to_string());
        let (_, texts, _) = show_offscreen(
            &ctx,
            RoomState { sharing: &sharing, ..base },
            &mut SourcePicker::Closed,
            &mut ScreenTexture::default(),
        );
        assert!(position(&texts, "Закончить показ").is_some());
        assert!(position(&texts, "Показ: Монитор 1").is_some());
        assert!(position(&texts, "Экран").is_none(), "кнопки «Экран» нет, пока идёт показ");
    }

    #[test]
    fn watch_list_offers_only_others_who_show_a_screen() {
        let ctx = egui::Context::default();
        let mut participants = vec![row("me", "Я"), row("a", "Анна"), row("b", "Борис"), row("c", "Вера")];
        participants[0].is_self = true;
        // Свой экран в «Смотрю» не попадает: его не смотрят через сеть.
        participants[0].screen_on = true;
        participants[1].screen_on = true;
        participants[3].screen_on = true;
        let (_, texts, _) =
            show_offscreen(&ctx, state(&participants, &Sharing::Idle, None), &mut SourcePicker::Closed, &mut ScreenTexture::default());
        assert!(position(&texts, "Смотрю:").is_some());
        assert!(position(&texts, "Ничего").is_some());
        assert_eq!(count(&texts, "Анна"), 2, "в «Смотрю» и в списке участников");
        assert_eq!(count(&texts, "Вера"), 2);
        assert_eq!(count(&texts, "Борис"), 1, "только в списке участников");
        assert_eq!(count(&texts, "Я (вы)"), 1);
    }

    #[test]
    fn watched_screen_is_shown_at_natural_size_centred() {
        let ctx = egui::Context::default();
        let mut anna = row("a", "Анна");
        anna.screen_on = true;
        anna.screen_codec = "VP9".to_string();
        let participants = [row("me", "Я"), anna];
        let (actions, texts, shapes) =
            show_offscreen(&ctx, state(&participants, &Sharing::Idle, Some("a")), &mut SourcePicker::Closed, &loaded_screen(&ctx));
        assert!(actions.is_empty());
        assert!(position(&texts, "Экран: Анна, 36p · VP9").is_some(), "подпись называет экран");
        assert!(position(&texts, "room1").is_none(), "заглушки с названием встречи нет");
        assert!(position(&texts, "Ждём экран").is_none());
        // Кадр нарисован в прямоугольнике исходного размера (V1: помещающийся кадр не
        // растягивается; прямоугольник считается по исходному размеру кадра, текстура может
        // быть уменьшенной копией) и выровнен по центру основной области — 1280 по ширине
        // окна без 280 на панель участников и полей панели.
        let image = image_rect(&shapes).expect("кадр экрана нарисован");
        assert_eq!((image.width(), image.height()), (36.0, 36.0), "размер по исходному кадру: {image:?}");
        let center = image.center();
        assert!((center.x - 500.0).abs() < 15.0, "по центру области: {image:?}");
        assert!(image.left() >= 0.0 && image.right() <= 1000.0, "не заезжает на правую панель: {image:?}");
    }

    #[test]
    fn cursor_is_painted_over_the_frame_rect() {
        // Курсор в центре кадра 400×300 в области 800×600: рисуется внутри прямоугольника кадра.
        let ctx = egui::Context::default();
        let mut anna = row("a", "Анна");
        anna.screen_on = true;
        let participants = [row("me", "Я"), anna];
        let base = state(&participants, &Sharing::Idle, Some("a"));
        let screen = loaded_screen(&ctx);
        let mut cursor_view = CursorView::default();
        let samples = CursorState::default();
        samples.update("a", screen_cursor::Sample { seq: 1, visible: true, x: 0.5, y: 0.5 }, Instant::now());
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))),
            ..Default::default()
        };
        ctx.run_ui(input.clone(), |ui| {
            show(ui, base, &mut SourcePicker::Closed, &screen, &ScreenTarget::default(), &samples, &mut cursor_view);
        })
        .drop_without_applying_deltas();
        let output = ctx.run_ui(input, |ui| {
            show(ui, base, &mut SourcePicker::Closed, &screen, &ScreenTarget::default(), &samples, &mut cursor_view);
        });
        let arrow = output.shapes.iter().find_map(|clipped| match &clipped.shape {
            egui::Shape::Path(path) if path.closed && path.fill == egui::Color32::WHITE => {
                Some(egui::Rect::from_points(&path.points))
            }
            _ => None,
        });
        let arrow = arrow.expect("стрелка курсора нарисована");
        let frame = image_rect(&output.shapes).expect("кадр нарисован");
        assert!(arrow.intersects(frame), "курсор внутри кадра: {arrow:?} против {frame:?}");
        let center = frame.center();
        assert!((arrow.center().x - center.x).abs() < 20.0, "кончик у центра кадра: {arrow:?}");
    }

    #[test]
    fn arrow_outline_is_clockwise_on_screen() {
        // Тесселлятор epaint реверсирует путь с отрицательной shoelace-площадью — и веер
        // заливки растёт уже не из кончика, а из первой точки после реверса: белая заливка
        // лезет за контур по вогнутой выемке. Контракт: точки идут по часовой на экране,
        // где ось y смотрит вниз, — сумма (x_i·y_{i+1} − x_{i+1}·y_i) по кольцу положительна.
        let mut area = 0.0;
        for i in 0..ARROW_OUTLINE.len() {
            let (x0, y0) = ARROW_OUTLINE[i];
            let (x1, y1) = ARROW_OUTLINE[(i + 1) % ARROW_OUTLINE.len()];
            area += x0 * y1 - x1 * y0;
        }
        assert!(area > 0.0, "контур стрелки по часовой (y вниз): площадь {area}");
    }

    #[test]
    fn watched_screen_is_waited_for_until_the_first_frame() {
        let ctx = egui::Context::default();
        let mut anna = row("a", "Анна");
        anna.screen_on = true;
        let participants = [row("me", "Я"), anna];
        let (_, texts, shapes) =
            show_offscreen(&ctx, state(&participants, &Sharing::Idle, Some("a")), &mut SourcePicker::Closed, &mut ScreenTexture::default());
        assert!(position(&texts, "Ждём экран: Анна").is_some());
        assert!(position(&texts, "room1").is_none());
        assert!(image_rect(&shapes).is_none());
    }

    #[test]
    fn watched_screen_whose_participant_is_missing_is_still_waited_for() {
        let ctx = egui::Context::default();
        let participants = [row("me", "Я")];
        let (_, texts, shapes) = show_offscreen(
            &ctx,
            state(&participants, &Sharing::Idle, Some("gone")),
            &mut SourcePicker::Closed,
            &ScreenTexture::default(),
        );
        assert!(position(&texts, "Ждём экран…").is_some(), "выбор держится, пока зритель переподключается");
        assert!(position(&texts, "room1").is_none());
        assert!(image_rect(&shapes).is_none());
    }

    #[test]
    fn nothing_watched_shows_the_room_name_even_with_a_frame() {
        let ctx = egui::Context::default();
        let participants = [row("me", "Я")];
        let (_, texts, shapes) = show_offscreen(
            &ctx,
            state(&participants, &Sharing::Idle, None),
            &mut SourcePicker::Closed,
            &loaded_screen(&ctx),
        );
        assert!(position(&texts, "room1").is_some());
        assert!(image_rect(&shapes).is_none(), "кадр не рисуется");
    }

    #[test]
    fn source_picker_lists_monitors_then_windows() {
        let ctx = egui::Context::default();
        let participants = [row("me", "Я")];
        let sources = vec![
            CaptureTarget { kind: CaptureKind::Screen, id: 1, label: "Монитор 1".to_string() },
            CaptureTarget { kind: CaptureKind::Window, id: 7, label: "Документ — Word".to_string() },
        ];
        let (actions, texts, _) = show_offscreen(
            &ctx,
            state(&participants, &Sharing::Idle, None),
            &mut SourcePicker::Listed(sources),
            &mut ScreenTexture::default(),
        );
        assert!(actions.is_empty(), "без клика источник не выбирается");
        let monitors = position(&texts, "Мониторы").expect("заголовок раздела");
        let monitor = position(&texts, "Монитор 1").expect("монитор в списке");
        let windows = position(&texts, "Окна").expect("заголовок раздела");
        let window = position(&texts, "Документ — Word").expect("окно в списке");
        assert!(monitors.y < monitor.y && monitor.y < windows.y && windows.y < window.y, "мониторы идут первыми");
        assert!(position(&texts, "Что показать").is_some());
        assert!(position(&texts, "Отмена").is_some());
    }

    #[test]
    fn source_picker_reports_why_nothing_can_be_shown() {
        let ctx = egui::Context::default();
        let participants = [row("me", "Я")];
        let state = state(&participants, &Sharing::Idle, None);
        let failed = SourcePicker::Failed("захват экрана недоступен на этой системе".to_string());
        let (_, texts, _) = show_offscreen(&ctx, state, &mut { failed }, &mut ScreenTexture::default());
        assert!(position(&texts, "Захват экрана недоступен: захват экрана недоступен на этой системе").is_some());

        let empty = SourcePicker::Listed(Vec::new());
        let (_, texts, _) = show_offscreen(&ctx, state, &mut { empty }, &mut ScreenTexture::default());
        assert!(position(&texts, "Не найдено ни одного монитора или окна").is_some());
    }

    #[test]
    fn screen_texture_follows_new_frames_and_clears() {
        let ctx = egui::Context::default();
        let frames = LatestFrame::default();
        let mut screen = ScreenTexture::default();
        screen.refresh(&ctx, &frames, &ScreenTarget::default());
        assert_eq!(screen.size(), None, "кадра ещё не было");

        frames.replace(frames.generation(), (64, 36), egui::ColorImage::filled([64, 36], egui::Color32::WHITE));
        screen.refresh(&ctx, &frames, &ScreenTarget::default());
        assert_eq!(screen.size(), Some((64, 36)));

        frames.replace(frames.generation(), (32, 32), egui::ColorImage::filled([32, 32], egui::Color32::BLACK));
        screen.refresh(&ctx, &frames, &ScreenTarget::default());
        assert_eq!(screen.size(), Some((32, 32)), "новый кадр заменяет прежний");

        // Вместе с текстурой сессия очищает и очередь кадров: прежний кадр не возвращается.
        screen.clear();
        frames.clear();
        assert_eq!(screen.size(), None, "после сброса кадра нет");
        screen.refresh(&ctx, &frames, &ScreenTarget::default());
        assert_eq!(screen.size(), None);

        frames.replace(frames.generation(), (8, 8), egui::ColorImage::filled([8, 8], egui::Color32::BLACK));
        screen.refresh(&ctx, &frames, &ScreenTarget::default());
        assert_eq!(screen.size(), Some((8, 8)), "новый кадр загружается в новую текстуру");
    }

    #[test]
    fn screen_texture_is_dropped_with_the_frame_queue() {
        let ctx = egui::Context::default();
        let frames = LatestFrame::default();
        let mut screen = ScreenTexture::default();
        frames.replace(frames.generation(), (64, 36), egui::ColorImage::filled([64, 36], egui::Color32::WHITE));
        screen.refresh(&ctx, &frames, &ScreenTarget::default());
        assert_eq!(screen.size(), Some((64, 36)));

        // Очередь очистилась без текстуры: при отрисовке пустой кадр не остаётся в окне.
        frames.clear();
        screen.refresh(&ctx, &frames, &ScreenTarget::default());
        assert_eq!(screen.size(), None, "пустая очередь сбрасывает текстуру");
    }
}
