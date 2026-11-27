//! Комната (5.3, 5.4): сайдбар в состоянии «в комнате», шапка, основная область — чужой экран,
//! своё превью или плитки, — панель участников и панель управления.
//!
//! Сети экран не касается: состояние комнаты пишут события сессии (машина состояний окна),
//! экран только сообщает о намерениях пользователя — `RoomAction`.

use std::sync::Arc;
use std::time::Instant;

use kiotalk_core::screen;

use crate::api::RoomInfo;
use crate::dialogs::{self, DialogAction, SourcePicker};
use crate::screen_capture::CaptureTarget;
use crate::screen_cursor::{CursorState, CursorView};
use crate::screen_view::{LatestFrame, ScreenTarget};
use crate::session::{CONNECTION_CONNECTED, Device, ParticipantRow, RecordingState, Sharing};
use crate::shell::{self, Occupant, ShellAction};
use crate::theme;
use crate::widgets::{self, Icon, Tone};

/// Идентификатор панели управления.
const DOCK_ID: &str = "room-dock";
const RECONNECTING: &str = "Связь с комнатой потеряна. Переподключение…";
const DEVICES_HINT: &str = "Устройства";
const STARTING_HINT: &str = "Показ вот-вот начнётся";

/// Действие пользователя в комнате.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoomAction {
    ToggleMicrophone,
    /// Переключает улучшенное шумоподавление (DeepFilterNet 3) в тракте микрофона.
    ToggleEnhanced,
    /// Аргумент — идентификатор устройства, `Device::id`.
    SelectMicrophone(String),
    SelectOutput(String),
    /// Открывает выбор папки для новой записи.
    StartRecording,
    StopRecording,
    /// Открывает выбор монитора или окна для показа.
    PickScreenSource,
    /// Показывает выбранный монитор или окно.
    #[allow(dead_code)] // до задачи 9: источник отдаёт «Что показать»
    StartScreenShare(CaptureTarget),
    StopScreenShare,
    /// Смотреть экран участника; `None` — «Перестать смотреть».
    Watch(Option<String>),
    Leave,
    ExitServer,
    CopyLink,
    /// «Сохранить» в поповере имени; в значении — имя после trim.
    SaveName(String),
    CancelName,
}

impl From<DialogAction> for RoomAction {
    fn from(action: DialogAction) -> Self {
        match action {
            DialogAction::SelectMicrophone(id) => Self::SelectMicrophone(id),
            DialogAction::SelectOutput(id) => Self::SelectOutput(id),
            DialogAction::ToggleEnhanced => Self::ToggleEnhanced,
        }
    }
}

/// Кадры показа и курсор, общие с сессией: сессия пишет, окно читает.
#[derive(Clone, Debug, Default)]
pub struct RoomMedia {
    /// Последний кадр чужого экрана и цель его уменьшения.
    pub frames: Arc<LatestFrame>,
    pub screen: Arc<ScreenTarget>,
    /// Последний кадр своего захвата и цель уменьшения для превью.
    pub preview: Arc<LatestFrame>,
    pub preview_target: Arc<ScreenTarget>,
    /// Образцы курсора показа.
    pub cursor: Arc<CursorState>,
}

/// Состояние комнаты: всё, что окно знает о встрече, и раскладка между кадрами.
pub struct Room {
    pub room: RoomInfo,
    pub server_name: String,
    /// Имя пользователя: строка пользователя сайдбара и черновик поповера «Имя».
    pub user_name: String,
    pub connection: String,
    pub participants: Vec<ParticipantRow>,
    pub microphones: Vec<Device>,
    pub outputs: Vec<Device>,
    /// Идентификаторы выбранных устройств; `None` — системное устройство по умолчанию.
    pub microphone: Option<String>,
    pub output: Option<String>,
    /// Включено ли улучшенное шумоподавление (DeepFilterNet 3).
    pub enhanced: bool,
    /// Уровень сигнала своего микрофона 0…1.
    pub mic_level: f32,
    pub recording: RecordingState,
    /// Кто из остальных участников пишет встречу.
    pub recorders: Vec<String>,
    pub sharing: Sharing,
    /// Чей экран смотрят; `None` — ничей.
    pub watching: Option<String>,
    /// Имя того, чей экран смотрят: остаётся в шапке, когда показывающий вышел из комнаты.
    pub watched_name: Option<String>,
    /// Экран выбранного участника не принимается: имя и причина (раздел 8).
    pub screen_error: Option<(String, String)>,
    pub picker: SourcePicker,
    pub chrome: shell::Chrome,
    /// Открыт ли поповер устройств у кнопки «Микрофон».
    pub devices_open: bool,
    /// Панель участников: `None` — по ширине окна, `Some` — выбор пользователя.
    pub people: Option<bool>,
    pub cursor_view: CursorView,
    pub media: RoomMedia,
    pub(crate) screen: ScreenTexture,
    pub(crate) preview: ScreenTexture,
    record_toasts: RecordToasts,
    share_toasts: ShareToasts,
}

impl Room {
    pub fn new(media: RoomMedia, room: RoomInfo, server_name: String, user_name: String, enhanced: bool) -> Self {
        Self {
            room,
            server_name,
            user_name,
            connection: CONNECTION_CONNECTED.to_string(),
            participants: Vec::new(),
            microphones: Vec::new(),
            outputs: Vec::new(),
            microphone: None,
            output: None,
            enhanced,
            mic_level: 0.0,
            recording: RecordingState::Idle,
            recorders: Vec::new(),
            sharing: Sharing::Idle,
            watching: None,
            watched_name: None,
            screen_error: None,
            picker: SourcePicker::default(),
            chrome: shell::Chrome::default(),
            devices_open: false,
            people: None,
            cursor_view: CursorView::default(),
            media,
            screen: ScreenTexture::new("screen"),
            preview: ScreenTexture::new("preview"),
            record_toasts: RecordToasts::default(),
            share_toasts: ShareToasts::default(),
        }
    }

    /// Загружает новейшие кадры — чужого экрана и своего превью — в текстуры окна.
    pub fn refresh_textures(&mut self, ctx: &egui::Context) {
        self.screen.refresh(ctx, &self.media.frames, &self.media.screen);
        // Кадр пришёл — отказ приёма больше неактуален.
        if self.screen.size().is_some() {
            self.screen_error = None;
        }
        if self.shows_preview() {
            self.preview.refresh(ctx, &self.media.preview, &self.media.preview_target);
        } else {
            // Превью не показывается: текстура не нужна, и поток захвата не переводит кадры зря.
            self.preview.clear();
            self.media.preview_target.set(None);
        }
    }

    /// Своё превью показывается, когда не смотрится чужой экран и свой показ идёт (5.4).
    fn shows_preview(&self) -> bool {
        self.watching.is_none() && matches!(self.sharing, Sharing::Active(_))
    }

    /// Новый список участников: обновляет строки и возвращает имена тех, чей показ кончился
    /// (тост «<Имя> закончил(а) показ», 6.2). `connected` — связь в порядке: во время
    /// собственного переподключения строки исчезают и возвращаются, тоста нет.
    #[allow(dead_code)] // до задачи 9: имена тостами (машина состояний окна)
    pub fn participants_changed(&mut self, rows: Vec<ParticipantRow>, connected: bool) -> Vec<String> {
        let ended = self.share_toasts.update(&rows, connected);
        self.participants = rows;
        ended
    }

    /// Новый список пишущих: возвращает имена тех, о ком ещё не говорили
    /// (тост «<Имя> начал(а) запись» — один раз при появлении пишущего, 6.3).
    #[allow(dead_code)] // до задачи 9: имена тостами (машина состояний окна)
    pub fn recorders_changed(&mut self, names: Vec<String>, connected: bool) -> Vec<String> {
        let fresh = self.record_toasts.update(&names, connected);
        self.recorders = names;
        fresh
    }

    /// Смена выбора просмотра: кадр прежнего экрана и его отказ не должны остаться на месте
    /// нового; имя показывающего запоминается для шапки.
    pub fn watching_changed(&mut self, identity: Option<String>) {
        if self.watching == identity {
            return;
        }
        self.watching = identity.clone();
        self.screen.clear();
        self.media.screen.set(None);
        self.screen_error = None;
        if let Some(row) = self.participants.iter().find(|row| Some(row.identity.as_str()) == identity.as_deref()) {
            self.watched_name = Some(row.name.clone());
        }
    }
}

/// Что стоит в основной области (5.4).
#[derive(Debug, PartialEq, Eq)]
enum Content {
    /// Экран выбранного показывающего — живой показ или последний кадр.
    Screen,
    OwnPreview,
    Tiles,
    /// Экран выбранного не принимается: сообщение вместо содержимого (раздел 8).
    ScreenFailed,
}

/// Выбор основной области: смотрим чужой экран, если выбор есть и кадр пришёл; без кадра —
/// плитки, кроме отказа приёма (решение 22); свой показ без чужого — своё превью; иначе плитки.
fn content(watching: bool, has_frame: bool, failed: bool, sharing: bool, has_preview: bool) -> Content {
    if watching {
        if has_frame {
            Content::Screen
        } else if failed {
            Content::ScreenFailed
        } else {
            Content::Tiles
        }
    } else if sharing && has_preview {
        Content::OwnPreview
    } else {
        Content::Tiles
    }
}

/// Строка состояния плитки (5.3): одна, с приоритетом «показывает экран → ведёт запись →
/// микрофон выключен».
#[derive(Debug, PartialEq, Eq)]
enum TileStatus {
    Showing,
    Recording,
    MicrophoneOff,
    None,
}

fn tile_status(showing: bool, recording: bool, microphone_on: bool) -> TileStatus {
    if showing {
        TileStatus::Showing
    } else if recording {
        TileStatus::Recording
    } else if !microphone_on {
        TileStatus::MicrophoneOff
    } else {
        TileStatus::None
    }
}

impl TileStatus {
    /// Текст строки; своего участника зовут «вы показываете экран», «вы ведёте запись».
    fn text(&self, is_self: bool) -> Option<&'static str> {
        match (self, is_self) {
            (Self::Showing, true) => Some("вы показываете экран"),
            (Self::Showing, false) => Some("показывает экран"),
            (Self::Recording, true) => Some("вы ведёте запись"),
            (Self::Recording, false) => Some("ведёт запись"),
            (Self::MicrophoneOff, _) => Some("микрофон выключен"),
            (Self::None, _) => None,
        }
    }
}

/// Плитка участника (5.3).
#[derive(Debug, PartialEq, Eq)]
struct Tile {
    identity: String,
    name: String,
    is_self: bool,
    speaking: bool,
    microphone_on: bool,
    status: TileStatus,
}

/// Плитки основной области: остальные в порядке списка, собой — последним. Своим показом
/// считается `Sharing::Active` — строка своего участника его не несёт.
fn tiles(participants: &[ParticipantRow], sharing: &Sharing, own_recording: bool, recorders: &[String]) -> Vec<Tile> {
    let tile = |row: &ParticipantRow| Tile {
        identity: row.identity.clone(),
        name: row.name.clone(),
        is_self: row.is_self,
        speaking: row.speaking,
        microphone_on: row.microphone_on,
        status: tile_status(
            row.screen_on || (row.is_self && matches!(sharing, Sharing::Active(_))),
            if row.is_self { own_recording } else { recorders.contains(&row.name) },
            row.microphone_on,
        ),
    };
    let mut ordered: Vec<Tile> = participants.iter().filter(|row| !row.is_self).map(tile).collect();
    ordered.extend(participants.iter().filter(|row| row.is_self).map(tile));
    ordered
}

/// Размеры плитки и промежутки по прототипу (5.3).
const TILE_WIDTH: f32 = 136.0;
const TILE_HEIGHT: f32 = 156.0;
const TILE_GAP_X: f32 = 16.0;
const TILE_GAP_Y: f32 = 28.0;

/// Прямоугольники плиток: ряды по ширине области, каждый ряд и вся стопка — по центру (7.3).
fn tile_rects(area: egui::Rect, count: usize) -> Vec<egui::Rect> {
    // Отступы по прототипу: 28 по бокам, 24 сверху, 4 снизу.
    let inner = area.shrink2(egui::vec2(28.0, 0.0));
    let step_x = TILE_WIDTH + TILE_GAP_X;
    let per_row = (((inner.width() + TILE_GAP_X) / step_x).floor() as usize).max(1);
    let rows = count.div_ceil(per_row);
    let stack = rows as f32 * TILE_HEIGHT + rows.saturating_sub(1) as f32 * TILE_GAP_Y;
    let free = (inner.height() - 28.0 - stack).max(0.0);
    let top = area.top() + 24.0 + free * 0.5;
    (0..count)
        .map(|index| {
            let (row, column) = (index / per_row, index % per_row);
            let in_row = per_row.min(count - row * per_row);
            let row_width = in_row as f32 * TILE_WIDTH + in_row.saturating_sub(1) as f32 * TILE_GAP_X;
            let left = inner.left() + (inner.width() - row_width) * 0.5;
            egui::Rect::from_min_size(
                egui::pos2(left + column as f32 * step_x, top + row as f32 * (TILE_HEIGHT + TILE_GAP_Y)),
                egui::vec2(TILE_WIDTH, TILE_HEIGHT),
            )
        })
        .collect()
}

/// «N человек в комнате» для шапки (5.4).
fn count_line(count: usize) -> String {
    format!("{} {} в комнате", count, widgets::plural(count, "человек", "человека", "человек"))
}

/// Метка чужой записи в шапке (6.3): одна — «Запись ведёт <имя>», несколько — «Запись ведут <имя> и <имя>».
fn recorders_line(recorders: &[String]) -> Option<String> {
    match recorders {
        [] => None,
        [one] => Some(format!("Запись ведёт {one}")),
        many => Some(format!("Запись ведут {}", many.join(" и "))),
    }
}

/// Подсказка левой части шапки при просмотре: «<ширина>×<высота> · <кодек>» (5.4).
fn screen_hint(size: Option<(usize, usize)>, codec: &str) -> Option<String> {
    let (width, height) = size?;
    if codec.is_empty() { Some(format!("{width}×{height}")) } else { Some(format!("{width}×{height} · {codec}")) }
}

/// Кого смотрят: имя (остаётся, когда показывающего нет в списке), кодек и живой ли показ.
struct Watched {
    name: String,
    codec: String,
    live: bool,
}

fn watched(state: &Room) -> Option<Watched> {
    let identity = state.watching.as_deref()?;
    let row = state.participants.iter().find(|row| row.identity == identity);
    Some(Watched {
        name: row.map_or_else(|| state.watched_name.clone().unwrap_or_default(), |row| row.name.clone()),
        codec: row.map(|row| row.screen_codec.clone()).unwrap_or_default(),
        live: row.is_some_and(|row| row.screen_on),
    })
}

/// Панель участников по умолчанию открыта в широком окне, в узком — скрыта (7.3).
fn people_default(width: f32) -> bool {
    width > shell::PEOPLE_AUTO_WIDTH
}

fn microphone_on(state: &Room) -> bool {
    state.participants.iter().any(|row| row.is_self && row.microphone_on)
}

fn recording_active(recording: &RecordingState) -> bool {
    matches!(recording, RecordingState::Active { .. })
}

/// Тост о чужой записи — один раз при появлении пишущего, а не на каждом повторе сообщения
/// раз в 5 секунд (6.3). О ком уже говорили, помнится до конца встречи: после собственного
/// переподключения список пустеет и возвращается — тоста не должно быть.
#[derive(Debug, Default)]
struct RecordToasts {
    previous: Vec<String>,
    announced: Vec<String>,
}

impl RecordToasts {
    /// Новый список пишущих; возвращает имена тех, о ком пора сказать.
    fn update(&mut self, current: &[String], connected: bool) -> Vec<String> {
        let mut fresh = Vec::new();
        for name in current {
            if !self.previous.iter().any(|known| known == name) && !self.announced.contains(name) {
                self.announced.push(name.clone());
                fresh.push(name.clone());
            }
        }
        if connected {
            // Пишущий действительно закончил: о следующей его записи скажем снова.
            self.announced.retain(|name| current.contains(name));
        }
        self.previous = current.to_vec();
        fresh
    }
}

/// Тост о конце чужого показа — по смене списка участников (6.2, 9.1).
#[derive(Debug, Default)]
struct ShareToasts {
    showing: Vec<(String, String)>,
}

impl ShareToasts {
    /// Новый список участников; возвращает имена тех, чей показ кончился — перестал
    /// показывать или вышел. Не при живой связи — строки исчезают и возвращаются сами.
    fn update(&mut self, current: &[ParticipantRow], connected: bool) -> Vec<String> {
        let now: Vec<(String, String)> =
            current.iter().filter(|row| row.screen_on).map(|row| (row.identity.clone(), row.name.clone())).collect();
        let ended =
            if connected { self.showing.iter().filter(|(identity, _)| !now.iter().any(|(known, _)| known == identity)).map(|(_, name)| name.clone()).collect() } else { Vec::new() };
        self.showing = now;
        ended
    }
}

/// Рисует комнату и возвращает действия пользователя за этот кадр.
pub fn show(ui: &mut egui::Ui, ctx: &egui::Context, state: &mut Room) -> Vec<RoomAction> {
    let mut actions = Vec::new();
    let people_open = state.people.unwrap_or_else(|| people_default(ui.ctx().content_rect().width()));
    state.refresh_textures(ctx);

    if people_open {
        egui::Panel::right(shell::PARTICIPANTS_ID)
            .resizable(false)
            .exact_size(shell::PARTICIPANTS_WIDTH)
            .frame(egui::Frame::new().fill(theme::SIDEBAR).inner_margin(egui::Margin::same(8)))
            .show(ui, |ui| actions.extend(people_panel(ui, state)));
    }
    egui::Panel::left(shell::SIDEBAR_ID)
        .resizable(false)
        .exact_size(shell::SIDEBAR_WIDTH)
        .frame(egui::Frame::new().fill(theme::SIDEBAR).inner_margin(egui::Margin::same(8)))
        .show(ui, |ui| actions.extend(sidebar(ui, state)));
    egui::Panel::top(shell::HEADER_ID)
        .resizable(false)
        .exact_size(shell::HEADER_HEIGHT)
        .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(16, 0)))
        .show(ui, |ui| actions.extend(header(ui, state)));
    // Панель управления возвращает «▾» — якорь поповера устройств.
    let caret = egui::Panel::bottom(DOCK_ID)
        .resizable(false)
        .frame(egui::Frame::new().inner_margin(egui::Margin { left: 16, right: 16, top: 12, bottom: 18 }))
        .show(ui, |ui| dock(ui, state, &mut actions))
        .inner;
    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(theme::MAIN).inner_margin(egui::Margin::same(16)))
        .show(ui, |ui| main_area(ui, state, &mut actions));
    devices(ui, state, &caret, &mut actions);
    actions
}

/// Сайдбар в состоянии «в комнате» (5.3): строка комнаты активна, индикаторы комнаты, все,
/// кто в ней, включая пользователя.
fn sidebar(ui: &mut egui::Ui, state: &mut Room) -> Vec<RoomAction> {
    let Room { server_name, room, participants, sharing, recording, recorders, user_name, chrome, .. } = state;
    let occupants: Vec<Occupant<'_>> = participants.iter().map(Occupant::from).collect();
    let flags = shell::RoomFlags {
        active: true,
        screen_on: participants.iter().any(|row| row.screen_on) || matches!(sharing, Sharing::Active(_)),
        recording: recording_active(recording) || !recorders.is_empty(),
    };
    let status = shell::StatusLine::in_room(participants.iter().any(|row| row.is_self && row.microphone_on));
    shell::show_sidebar(ui, shell::Server { name: server_name.as_str(), room: &*room }, &occupants, flags, status, user_name, chrome)
        .into_iter()
        .filter_map(|action| match action {
            // Пользователь уже в комнате: клик по её строке ничего не меняет.
            ShellAction::RoomRow => None,
            ShellAction::CopyLink => Some(RoomAction::CopyLink),
            ShellAction::ExitServer => Some(RoomAction::ExitServer),
            ShellAction::SaveName(name) => Some(RoomAction::SaveName(name)),
            ShellAction::CancelName => Some(RoomAction::CancelName),
        })
        .collect()
}

/// Панель участников (5.3): «Участники N» и строки — аватар со значками, имя, «Смотреть».
fn people_panel(ui: &mut egui::Ui, state: &mut Room) -> Vec<RoomAction> {
    let mut actions = Vec::new();
    let count = state.participants.len();
    ui.horizontal(|ui| {
        ui.set_height(shell::HEADER_HEIGHT);
        ui.add_space(8.0);
        ui.label(egui::RichText::new("Участники").font(egui::FontId::new(14.0, theme::heavy_family())));
        ui.label(egui::RichText::new(count.to_string()).color(theme::TEXT_TERTIARY));
    });
    ui.separator();
    let own_sharing = matches!(state.sharing, Sharing::Active(_));
    egui::ScrollArea::vertical().id_salt("room-people").show(ui, |ui| {
        for row in &state.participants {
            person_row(
                ui,
                row,
                own_sharing,
                state.watching.as_deref() == Some(row.identity.as_str()),
                state.recorders.contains(&row.name),
                &mut actions,
            );
        }
    });
    actions
}

/// Строка участника: аватар со значками, имя и «(вы)»; у показывающих — «Смотреть», у себя
/// при показе — синий значок экрана.
fn person_row(
    ui: &mut egui::Ui,
    row: &ParticipantRow,
    own_sharing: bool,
    watching: bool,
    recording: bool,
    actions: &mut Vec<RoomAction>,
) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 48.0), egui::Sense::hover());
    // Подсветка наведения с прошлого кадра: рисуется до содержимого, чтобы не закрыть его.
    if ui.ctx().read_response(egui::Id::unique(("person-hover", &row.identity))).is_some_and(|previous| previous.hovered()) {
        ui.painter().rect_filled(rect, 8.0, egui::Color32::from_white_alpha(0x0D));
    }
    let mut line = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(8.0, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    // У выключенного микрофона кольца не бывает (6.1).
    let ring = widgets::speaking_ring(line.ctx(), "people-speaking", &row.identity, row.speaking && row.microphone_on);
    let avatar = widgets::avatar_ring(&mut line, &row.name, &row.identity, 32.0, ring, theme::SIDEBAR).rect;
    // Значки на аватаре: перечёркнутый микрофон справа снизу, точка записи слева снизу.
    if !row.microphone_on {
        widgets::mic_off_badge(line.painter(), avatar);
    }
    if recording {
        widgets::record_badge(line.painter(), avatar);
    }
    line.add_space(6.0);
    line.label(&row.name);
    if row.is_self {
        line.label(egui::RichText::new("(вы)").color(theme::TEXT_TERTIARY));
    }
    line.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if row.screen_on || (row.is_self && own_sharing) {
            if row.is_self {
                // Синий значок экрана у своего имени при показе (6.2).
                let (rect, _) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
                widgets::icon(ui.painter(), Icon::MonitorUp, rect, theme::BLUE);
            } else if widgets::watch_button(ui, watching).clicked() {
                // «Смотреть»; активная — «Смотрю», повторное нажатие возвращает плитки (6.2).
                actions.push(RoomAction::Watch(if watching { None } else { Some(row.identity.clone()) }));
            }
        }
    });
}

/// Шапка (5.4): слева — состояние основной области, справа — метка чужой записи, действие
/// показа или просмотра и переключатель панели участников.
fn header(ui: &mut egui::Ui, state: &mut Room) -> Vec<RoomAction> {
    let mut actions = Vec::new();
    let watched = watched(state);
    let sharing_active = matches!(state.sharing, Sharing::Active(_));
    // Подпись слева: «Экран <имя>» и размер, `Вы показываете «<источник>»` или комната со счётом.
    let (title, detail) = match (&watched, &state.sharing) {
        (Some(watched), _) => {
            (format!("Экран {}", watched.name), state.screen.size().map(|(width, height)| format!("{width}×{height}")))
        }
        (None, Sharing::Active(source)) => (format!("Вы показываете «{source}»"), None),
        (None, _) => (state.room.name.clone(), Some(count_line(state.participants.len()))),
    };
    let last_frame = watched.as_ref().is_some_and(|watched| !watched.live);
    let hint = watched.as_ref().and_then(|watched| screen_hint(state.screen.size(), &watched.codec));
    let recorders = recorders_line(&state.recorders);
    let live = watched.is_some() || sharing_active;
    let people_open = state.people.unwrap_or_else(|| people_default(ui.ctx().content_rect().width()));
    ui.horizontal(|ui| {
        // Слева: значок и подпись состояния основной области.
        let (symbol, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
        let (icon, color) = match (&watched, sharing_active) {
            (Some(_), _) => (Icon::MonitorPlay, theme::BLUE),
            (None, true) => (Icon::MonitorUp, theme::BLUE),
            (None, false) => (Icon::Volume, theme::TEXT_SECONDARY),
        };
        widgets::icon(ui.painter(), icon, symbol, color);
        let left = ui
            .horizontal(|ui| {
                ui.label(egui::RichText::new(title).font(egui::FontId::new(15.0, theme::heavy_family())).color(if live { theme::BLUE } else { theme::TEXT }));
                if let Some(detail) = detail {
                    ui.label(egui::RichText::new(detail).size(13.0).color(theme::TEXT_TERTIARY));
                }
                if last_frame {
                    // Показывающий закончил показ или ушёл: в области последний кадр (6.2).
                    ui.label(egui::RichText::new("последний кадр").size(13.0).color(theme::TEXT_TERTIARY));
                }
            })
            .response;
        if let Some(hint) = hint {
            left.on_hover_text(hint);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::icon_button(ui, Icon::Users, "Участники", people_open).clicked() {
                state.people = Some(!people_open);
            }
            if watched.is_some() {
                if small_button(ui, "Перестать смотреть").clicked() {
                    actions.push(RoomAction::Watch(None));
                }
            } else if sharing_active && small_button(ui, "Закончить показ").clicked() {
                actions.push(RoomAction::StopScreenShare);
            }
            // Метка чужой записи (6.3).
            if let Some(line) = recorders {
                ui.add_space(8.0);
                pill(ui, &line);
            }
        });
    });
    actions
}

/// Малая кнопка шапки: высота 30, радиус 8, текст 13 px.
fn small_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::WidgetText::from(text).size(13.0))
            .fill(theme::SURFACE)
            .stroke(egui::Stroke::new(1.0, theme::LINE_STRONG))
            .corner_radius(8.0)
            .min_size(egui::vec2(0.0, 30.0)),
    )
}

/// Метка чужой записи: красная точка и текст на красной подложке, пилюля (7.4).
fn pill(ui: &mut egui::Ui, text: &str) {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), egui::FontId::proportional(13.0), theme::RED_TEXT);
    let width = 10.0 + 9.0 + 8.0 + galley.size().x + 10.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 28.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 14.0, theme::red_tint());
    ui.painter().circle_filled(egui::pos2(rect.left() + 14.5, rect.center().y), 4.5, theme::RED);
    ui.painter().galley(egui::pos2(rect.left() + 27.0, rect.center().y - galley.size().y * 0.5), galley, theme::RED_TEXT);
}

fn main_area(ui: &mut egui::Ui, state: &mut Room, actions: &mut Vec<RoomAction>) {
    let area = ui.available_rect_before_wrap();
    let watched = watched(state);
    let has_frame = state.screen.size().is_some();
    let failed = state.screen_error.is_some();
    match content(state.watching.is_some(), has_frame, failed, matches!(state.sharing, Sharing::Active(_)), state.preview.size().is_some()) {
        Content::Screen => show_screen(ui, state, area),
        Content::ScreenFailed => {
            let reason = state.screen_error.as_ref().map_or_else(String::new, |(_, reason)| reason.clone());
            message(ui, area, format!("Не удалось показать экран {}: {reason}", watched.map_or_else(String::new, |watched| watched.name)));
        }
        Content::OwnPreview => {
            let _ = state.preview.show(ui, area, &state.media.preview_target);
        }
        Content::Tiles => tiles_area(ui, state, area, actions),
    }
    banner(ui, state, area);
}

/// Чужой экран (V1, V2): кадр по пиксельной сетке и курсор отдельным слоем поверх него.
fn show_screen(ui: &mut egui::Ui, state: &mut Room, area: egui::Rect) {
    if let Some(rect) = state.screen.show(ui, area, &state.media.screen) {
        state.cursor_view.observe(state.watching.as_deref(), &state.media.cursor);
        if let Some((x, y)) = state.cursor_view.tick(Instant::now()) {
            let pp = ui.ctx().pixels_per_point();
            paint_cursor(ui, egui::pos2(rect.left() + x * rect.width(), rect.top() + y * rect.height()), pp);
        }
    }
}

/// Сообщение вместо содержимого основной области (раздел 8).
fn message(ui: &mut egui::Ui, area: egui::Rect, text: String) {
    ui.painter().text(area.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(15.0), theme::RED_TEXT);
}

/// Плитки участников (5.3): ряды по ширине области, по центру.
fn tiles_area(ui: &mut egui::Ui, state: &Room, area: egui::Rect, actions: &mut Vec<RoomAction>) {
    let tiles = tiles(&state.participants, &state.sharing, recording_active(&state.recording), &state.recorders);
    for (rect, tile) in tile_rects(area, tiles.len()).into_iter().zip(tiles) {
        let mut column = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Center)));
        let ring = widgets::speaking_ring(column.ctx(), "tile-speaking", &tile.identity, tile.speaking && tile.microphone_on);
        widgets::avatar_ring(&mut column, &tile.name, &tile.identity, 96.0, ring, theme::MAIN);
        column.add_space(10.0);
        column.horizontal(|ui| {
            ui.label(egui::RichText::new(&tile.name).font(egui::FontId::new(15.0, theme::heavy_family())));
            if tile.is_self {
                ui.label(egui::RichText::new("(вы)").size(15.0).color(theme::TEXT_TERTIARY));
            }
        });
        column.add_space(10.0);
        column.set_min_height(20.0);
        status_line(&mut column, &tile, actions);
    }
}

/// Строка состояния плитки: 13 px со значком; у чужого показа это кнопка — клик начинает
/// смотреть (решение P4).
fn status_line(ui: &mut egui::Ui, tile: &Tile, actions: &mut Vec<RoomAction>) {
    let Some(text) = tile.status.text(tile.is_self) else { return };
    let (color, symbol) = match tile.status {
        TileStatus::Showing => (theme::BLUE, Some((Icon::MonitorUp, 14.0))),
        TileStatus::Recording => (theme::RED, Some((Icon::Record, 12.0))),
        TileStatus::MicrophoneOff => (theme::TEXT_TERTIARY, None),
        TileStatus::None => return,
    };
    let galley = ui.painter().layout_no_wrap(text.to_owned(), egui::FontId::proportional(13.0), color);
    let icon_width = symbol.map_or(0.0, |(_, side)| side + 5.0);
    let width = icon_width + galley.size().x;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 20.0), egui::Sense::hover());
    if let Some((symbol, side)) = symbol {
        let center = egui::pos2(rect.left() + side * 0.5, rect.center().y);
        widgets::icon(ui.painter(), symbol, egui::Rect::from_center_size(center, egui::vec2(side, side)), color);
    }
    let text_left = rect.left() + icon_width;
    let text_top = rect.center().y - galley.size().y * 0.5;
    ui.painter().galley(egui::pos2(text_left, text_top), galley.clone(), color);
    if tile.status == TileStatus::Showing && !tile.is_self {
        let id = egui::Id::unique(("tile-status", &tile.identity));
        // Наведение подчёркивает строку; регистрация после рисования — хит-тест egui отдаёт
        // клик нарисованному позже.
        if ui.ctx().read_response(id).is_some_and(|previous| previous.hovered()) {
            ui.painter().line_segment(
                [egui::pos2(text_left, text_top + galley.size().y), egui::pos2(text_left + galley.size().x, text_top + galley.size().y)],
                egui::Stroke::new(1.0, color),
            );
        }
        if ui.interact(rect, id, egui::Sense::click()).clicked() {
            actions.push(RoomAction::Watch(Some(tile.identity.clone())));
        }
    }
}

/// Панель управления (5.3): микрофон с ▾, показ, запись, «Выйти». Возвращает «▾» — якорь
/// поповера устройств.
fn dock(ui: &mut egui::Ui, state: &mut Room, actions: &mut Vec<RoomAction>) -> egui::Response {
    let microphone_on = microphone_on(state);
    let (share_symbol, share_text, share_tone) = match &state.sharing {
        Sharing::Active(_) => (Icon::MonitorX, "Закончить показ", Tone::Live),
        Sharing::Idle | Sharing::Starting => (Icon::MonitorUp, "Показать экран", Tone::Plain),
    };
    let starting = matches!(state.sharing, Sharing::Starting);
    let recording = recording_active(&state.recording);
    let (record_symbol, record_text, detail, record_tone) = match &state.recording {
        // Таймер «мм:сс» от старта записи (6.3).
        RecordingState::Active { started_at, .. } => (Icon::Stop, "Остановить запись", Some(widgets::clock(started_at.elapsed())), Tone::Record),
        RecordingState::Idle | RecordingState::Finished(_) => (Icon::Record, "Запись", None, Tone::Plain),
    };
    // Путь к папке записи — в подсказке кнопки (6.3).
    let folder = match &state.recording {
        RecordingState::Active { folder, .. } => Some(folder.display().to_string()),
        RecordingState::Idle | RecordingState::Finished(_) => None,
    };
    let container = egui::Frame::new()
        .fill(theme::SURFACE)
        .stroke(egui::Stroke::new(1.0, theme::LINE))
        .corner_radius(16.0)
        .inner_margin(egui::Margin::same(8))
        .shadow(egui::epaint::Shadow { offset: [0, 14], blur: 36, spread: 0, color: egui::Color32::from_black_alpha(0x8C) });
    ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
        container.show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                // Микрофон: кнопка и ▾ в одной группе; выключенный — красная группа.
                let group = egui::Frame::new()
                    .fill(if microphone_on { egui::Color32::from_white_alpha(0x0D) } else { theme::red_tint() })
                    .corner_radius(10.0)
                    .inner_margin(egui::Margin::symmetric(2, 0));
                let caret = group.show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        let (symbol, tone) = if microphone_on { (Icon::Mic, Tone::Ghost) } else { (Icon::MicOff, Tone::GhostOff) };
                        if widgets::status_button(ui, symbol, "Микрофон", None, tone).clicked() {
                            actions.push(RoomAction::ToggleMicrophone);
                        }
                        // ▾ — устройства: поповер открывается над ним.
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(26.0, widgets::DOCK_BUTTON), egui::Sense::hover());
                        let caret = ui.interact(rect, egui::Id::unique("room-devices-caret"), egui::Sense::click());
                        if ui.ctx().read_response(caret.id).is_some_and(|previous| previous.hovered()) {
                            ui.painter().rect_filled(rect, 8.0, egui::Color32::from_black_alpha(0x38));
                        }
                        widgets::icon(ui.painter(), Icon::ChevronDown, egui::Rect::from_center_size(rect.center(), egui::vec2(14.0, 14.0)), if microphone_on { theme::TEXT_SECONDARY } else { theme::RED_TEXT });
                        caret
                    })
                }).inner.inner;
                if caret.clicked() {
                    state.devices_open = !state.devices_open;
                }
                let _ = caret.clone().on_hover_text(DEVICES_HINT);
                // Показ экрана: пока запускается, кнопка недоступна с подсказкой (6.2).
                let share = ui.add_enabled_ui(!starting, |ui| widgets::status_button(ui, share_symbol, share_text, None, share_tone)).inner;
                if share.clicked() {
                    actions.push(if matches!(state.sharing, Sharing::Active(_)) { RoomAction::StopScreenShare } else { RoomAction::PickScreenSource });
                }
                if starting {
                    let _ = share.on_disabled_hover_text(STARTING_HINT);
                }
                let record = widgets::status_button(ui, record_symbol, record_text, detail.as_deref(), record_tone);
                if record.clicked() {
                    actions.push(if recording { RoomAction::StopRecording } else { RoomAction::StartRecording });
                }
                if let Some(folder) = folder {
                    let _ = record.on_hover_text(folder);
                }
                // Разделитель перед выходом.
                ui.add_space(6.0);
                let (rect, _) = ui.allocate_exact_size(egui::vec2(1.0, 24.0), egui::Sense::hover());
                ui.painter().rect_filled(rect, 0.0, theme::LINE_STRONG);
                ui.add_space(6.0);
                if widgets::status_button(ui, Icon::LogOut, "Выйти", None, Tone::Leave).clicked() {
                    actions.push(RoomAction::Leave);
                }
                caret
            })
        })
    }).inner.inner.inner
}

/// Плашка переподключения (6.6): сверху по центру основной области, пока SDK переподключается.
fn banner(ui: &mut egui::Ui, state: &Room, area: egui::Rect) {
    if state.connection == CONNECTION_CONNECTED {
        return;
    }
    // Спиннер живой: окно перерисовывается чаще, пока плашка стоит.
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    let galley = ui.painter().layout_no_wrap(RECONNECTING.to_owned(), egui::FontId::proportional(13.0), theme::TEXT);
    let width = 14.0 + 14.0 + 10.0 + galley.size().x + 14.0;
    let rect = egui::Rect::from_min_size(egui::pos2(area.center().x - width * 0.5, area.top() + 12.0), egui::vec2(width, 36.0));
    let painter = ui.painter();
    painter.rect_filled(rect, 18.0, theme::RAISED);
    painter.rect_stroke(rect, 18.0, egui::Stroke::new(1.0, theme::LINE_STRONG), egui::StrokeKind::Inside);
    let mut row = ui.new_child(
        egui::UiBuilder::new().max_rect(rect.shrink2(egui::vec2(14.0, 11.0))).layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    row.add(egui::Spinner::new().size(14.0));
    row.add_space(10.0);
    row.label(egui::RichText::new(RECONNECTING).size(13.0).color(theme::TEXT));
}

/// Поповер устройств над «▾» (5.6), пока открыт.
fn devices(ui: &mut egui::Ui, state: &mut Room, caret: &egui::Response, actions: &mut Vec<RoomAction>) {
    if !state.devices_open {
        return;
    }
    let microphone_on = microphone_on(state);
    let Room { devices_open, microphones, outputs, microphone, output, enhanced, mic_level, .. } = state;
    let shown = dialogs::show_devices(
        caret,
        devices_open,
        dialogs::Devices {
            microphones: microphones.as_slice(),
            outputs: outputs.as_slice(),
            microphone: microphone.as_deref(),
            output: output.as_deref(),
            enhanced: *enhanced,
            level: *mic_level,
            microphone_on,
        },
    );
    actions.extend(shown.into_iter().map(RoomAction::from));
    // Индикатор живой: пока поповер открыт, окно перерисовывается чаще.
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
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
        Self { name, texture: None, loaded: None, source: None }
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

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::screen_cursor;

    const WINDOW: egui::Vec2 = egui::vec2(1280.0, 800.0);

    fn row(identity: &str, name: &str) -> ParticipantRow {
        ParticipantRow {
            identity: identity.to_string(),
            name: name.to_string(),
            is_self: false,
            speaking: false,
            microphone_on: true,
            screen_on: false,
            screen_codec: String::new(),
        }
    }

    fn me() -> ParticipantRow {
        ParticipantRow { identity: "me".into(), name: "Дима".into(), is_self: true, ..row("", "") }
    }

    /// Анна показывает экран.
    fn anna() -> ParticipantRow {
        ParticipantRow { screen_on: true, screen_codec: "VP9".into(), ..row("a", "Анна") }
    }

    fn room() -> Room {
        let info = RoomInfo { id: "default".into(), name: "Default".into() };
        Room::new(RoomMedia::default(), info, "Штаб".into(), "Дима".into(), false)
    }

    /// Нарисованный текст кадра: текст и прямоугольник.
    #[derive(Clone)]
    struct Drawn {
        text: String,
        rect: egui::Rect,
    }

    /// Один кадр окна заданного размера с событиями: действия, тексты и фигуры.
    fn draw_frame(
        ctx: &egui::Context,
        state: &mut Room,
        size: egui::Vec2,
        events: Vec<egui::Event>,
    ) -> (Vec<RoomAction>, Vec<Drawn>, Vec<egui::epaint::ClippedShape>) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            events,
            ..Default::default()
        };
        let mut actions = Vec::new();
        let mut output = ctx.run_ui(input, |ui| actions = show(ui, ctx, state));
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
        (actions, drawn, shapes)
    }

    /// Рисует комнату без ввода; первый кадр раскладывает панели, смотрим второй.
    fn show_offscreen(ctx: &egui::Context, state: &mut Room) -> (Vec<RoomAction>, Vec<Drawn>, Vec<egui::epaint::ClippedShape>) {
        show_offscreen_at(ctx, state, WINDOW)
    }

    fn show_offscreen_at(
        ctx: &egui::Context,
        state: &mut Room,
        size: egui::Vec2,
    ) -> (Vec<RoomAction>, Vec<Drawn>, Vec<egui::epaint::ClippedShape>) {
        let _ = draw_frame(ctx, state, size, Vec::new());
        draw_frame(ctx, state, size, Vec::new())
    }

    /// Рисует комнату и возвращает действия и тексты второго кадра.
    fn look(ctx: &egui::Context, state: &mut Room) -> (Vec<RoomAction>, Vec<Drawn>) {
        let (actions, drawn, _) = show_offscreen(ctx, state);
        (actions, drawn)
    }

    fn text(drawn: &[Drawn], s: &str) -> bool {
        drawn.iter().any(|d| d.text == s)
    }

    fn count(drawn: &[Drawn], s: &str) -> usize {
        drawn.iter().filter(|d| d.text == s).count()
    }

    /// Прямоугольник кадра среди фигур: фигура с текстурой.
    fn image_rect(shapes: &[egui::epaint::ClippedShape]) -> Option<egui::Rect> {
        shapes.iter().find_map(|clipped| match &clipped.shape {
            egui::Shape::Rect(rect) if rect.fill_texture_id() != egui::TextureId::default() => Some(rect.rect),
            _ => None,
        })
    }

    fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        }
    }

    /// «Нажимает» на текст `label` и возвращает действия кадра с отпусканием.
    fn click(ctx: &egui::Context, state: &mut Room, label: &str) -> Vec<RoomAction> {
        let (_, drawn, _) = show_offscreen(ctx, state);
        let target = drawn.iter().find(|d| d.text == label).map(|d| d.rect.center()).unwrap_or_else(|| panic!("«{label}» не нарисован"));
        let _ = draw_frame(ctx, state, WINDOW, vec![press(target, true)]);
        draw_frame(ctx, state, WINDOW, vec![press(target, false)]).0
    }

    /// Кладёт в очередь чужой экран белый кадр: исходный 1920×1080, текстура 64×36.
    fn load_screen(ctx: &egui::Context, state: &mut Room) {
        let generation = state.media.frames.generation();
        state.media.frames.replace(generation, (1920, 1080), egui::ColorImage::filled([64, 36], egui::Color32::WHITE));
        state.refresh_textures(ctx);
    }

    /// То же для своего превью.
    fn load_preview(ctx: &egui::Context, state: &mut Room) {
        let generation = state.media.preview.generation();
        state.media.preview.replace(generation, (1920, 1080), egui::ColorImage::filled([64, 36], egui::Color32::WHITE));
        state.refresh_textures(ctx);
    }

    // ---- чистые функции ----

    #[test]
    fn content_follows_the_table_of_states() {
        use Content::*;
        // Смотрю чужой показ — его экран, даже при своём показе.
        assert_eq!(content(true, true, false, true, true), Screen);
        assert_eq!(content(true, true, true, false, false), Screen, "кадр есть — показываем его, отказ не мешает");
        // Кадр ещё не пришёл — плитки (решение 22); экран не принимается — сообщение.
        assert_eq!(content(true, false, false, false, false), Tiles);
        assert_eq!(content(true, false, true, false, false), ScreenFailed);
        // Своё превью — только когда чужой экран не смотрится; без своего кадра — плитки.
        assert_eq!(content(false, false, false, true, true), OwnPreview);
        assert_eq!(content(false, false, false, true, false), Tiles);
        assert_eq!(content(false, true, false, false, false), Tiles, "кадр без выбора не показывается");
    }

    #[test]
    fn tile_status_keeps_its_priority() {
        // Приоритет: показывает экран, затем ведёт запись, затем микрофон выключен.
        assert_eq!(tile_status(true, true, false), TileStatus::Showing);
        assert_eq!(tile_status(false, true, false), TileStatus::Recording);
        assert_eq!(tile_status(false, false, false), TileStatus::MicrophoneOff);
        assert_eq!(tile_status(false, false, true), TileStatus::None);
        let texts = |showing, recording, microphone_on, is_self| tile_status(showing, recording, microphone_on).text(is_self);
        assert_eq!(texts(true, false, true, false), Some("показывает экран"));
        assert_eq!(texts(true, false, true, true), Some("вы показываете экран"));
        assert_eq!(texts(false, true, true, false), Some("ведёт запись"));
        assert_eq!(texts(false, true, true, true), Some("вы ведёте запись"));
        assert_eq!(texts(false, false, false, false), Some("микрофон выключен"));
        assert_eq!(texts(false, false, true, false), None);
    }

    #[test]
    fn tiles_put_the_user_last_and_count_own_showing() {
        let mut boris = row("b", "Борис");
        boris.microphone_on = false;
        let participants = vec![me(), anna(), boris, row("v", "Вера")];
        let names = |sharing: &Sharing, recording: bool| {
            tiles(&participants, sharing, recording, &["Вера".to_string()])
                .into_iter()
                .map(|tile| (tile.name, tile.status))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(&Sharing::Idle, false),
            vec![
                ("Анна".to_string(), TileStatus::Showing),
                ("Борис".to_string(), TileStatus::MicrophoneOff),
                ("Вера".to_string(), TileStatus::Recording),
                ("Дима".to_string(), TileStatus::None),
            ],
            "остальные в порядке списка, пользователь последним"
        );
        assert_eq!(
            names(&Sharing::Active("Монитор 1".to_string()), true)[3],
            ("Дима".to_string(), TileStatus::Showing),
            "свой показ важнее своей записи"
        );
        assert_eq!(names(&Sharing::Starting, true)[3].1, TileStatus::Recording, "запускающийся показ ещё не показ");
    }

    #[test]
    fn tile_rows_are_centred() {
        // Основная область 1280 − сайдбар 232 − панель 288 = 760 в ширину.
        let area = egui::Rect::from_min_size(egui::pos2(232.0, 64.0), egui::vec2(760.0, 654.0));
        let four = tile_rects(area, 4);
        assert_eq!(four.len(), 4);
        assert_eq!((four[0].width(), four[0].height()), (136.0, 156.0));
        let row = egui::Rect::from_min_max(four[0].min, four[3].max);
        assert!((row.center().x - area.center().x).abs() < 0.5, "ряд по центру: {row:?}");
        // Стопка центрируется между отступами: 24 сверху и 4 снизу.
        let middle = area.top() + 24.0 + (area.height() - 28.0) * 0.5;
        assert!((row.center().y - middle).abs() < 2.0, "стопка по центру: {row:?}");
        assert!((four[1].left() - four[0].right() - 16.0).abs() < 0.5, "промежуток 16");
        // Шесть плиток: ряд из четырёх и ряд из двух; второй ряд ниже первого и тоже по центру.
        let six = tile_rects(area, 6);
        assert!((six[4].top() - six[0].bottom() - 28.0).abs() < 0.5, "между рядами 28");
        let last = egui::Rect::from_min_max(six[4].min, six[5].max);
        assert!((last.center().x - area.center().x).abs() < 0.5, "неполный ряд по центру: {last:?}");
        // Узкая область: по одной в ряду.
        let narrow = tile_rects(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(320.0, 600.0)), 3);
        assert!(narrow[2].top() > narrow[0].top(), "третья плитка переносится");
    }

    #[test]
    fn header_counts_people_and_names_recorders() {
        assert_eq!(count_line(1), "1 человек в комнате");
        assert_eq!(count_line(2), "2 человека в комнате");
        assert_eq!(count_line(5), "5 человек в комнате");
        assert_eq!(recorders_line(&[]), None, "чужой записи нет — метки нет");
        let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        assert_eq!(recorders_line(&names(&["Вера"])).as_deref(), Some("Запись ведёт Вера"));
        assert_eq!(recorders_line(&names(&["Анна", "Вера"])).as_deref(), Some("Запись ведут Анна и Вера"));
        assert_eq!(screen_hint(Some((1920, 1080)), "VP9").as_deref(), Some("1920×1080 · VP9"));
        assert_eq!(screen_hint(Some((1920, 1080)), "").as_deref(), Some("1920×1080"));
        assert_eq!(screen_hint(None, "VP9"), None);
    }

    #[test]
    fn record_toast_is_shown_once_per_recording() {
        let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        let mut toasts = RecordToasts::default();
        assert_eq!(toasts.update(&names(&["Вера"]), true), vec!["Вера".to_string()], "пишущий появился");
        // Сообщение повторяется раз в 5 секунд — тост не повторяется.
        for _ in 0..5 {
            assert!(toasts.update(&names(&["Вера"]), true).is_empty(), "повтор сообщения не даёт тоста");
        }
        assert!(toasts.update(&names(&["Вера", "Анна"]), true).contains(&"Анна".to_string()), "новый пишущий — новый тост");
        // Собственное переподключение: список пустеет и возвращается — молча.
        assert!(toasts.update(&[], false).is_empty());
        assert!(toasts.update(&names(&["Вера"]), true).is_empty(), "после переподключения о прежнем не говорят");
        // Запись закончилась при живой связи и началась снова — тост снова.
        assert!(toasts.update(&[], true).is_empty());
        assert_eq!(toasts.update(&names(&["Вера"]), true), vec!["Вера".to_string()]);
    }

    #[test]
    fn share_toast_names_who_stopped_and_skips_reconnects() {
        let mut toasts = ShareToasts::default();
        assert!(toasts.update(&[me(), anna()], true).is_empty(), "вход в комнату с идущим показом — без тоста");
        assert!(toasts.update(&[me(), anna()], true).is_empty());
        // Анна закончила показ.
        assert_eq!(toasts.update(&[me(), row("a", "Анна")], true), vec!["Анна".to_string()]);
        // Анна снова показывает и выходит из комнаты — показ кончился.
        assert!(toasts.update(&[me(), anna()], true).is_empty());
        assert_eq!(toasts.update(&[me()], true), vec!["Анна".to_string()], "уход показывающего — конец показа");
        // Собственное переподключение: строки исчезают и возвращаются — тоста нет.
        toasts.update(&[me(), anna()], true);
        assert!(toasts.update(&[], false).is_empty(), "во время переподключения — молча");
        assert!(toasts.update(&[me(), anna()], true).is_empty(), "показывающий вернулся");
    }

    #[test]
    fn people_panel_is_hidden_on_narrow_windows_by_default() {
        assert!(people_default(1280.0), "1280 — открыта");
        assert!(!people_default(1120.0), "до 1120 включительно — скрыта");
        assert!(!people_default(960.0));
    }

    #[test]
    fn preview_is_fed_only_while_it_is_shown() {
        let ctx = egui::Context::default();
        let mut state = room();
        state.media.preview_target.set(Some((320, 180)));
        state.refresh_textures(&ctx);
        assert_eq!(state.media.preview_target.get(), None, "показа нет — цель снята, захват не переводит кадры");
        state.sharing = Sharing::Active("Монитор 1".to_string());
        load_preview(&ctx, &mut state);
        state.media.preview_target.set(Some((320, 180)));
        state.refresh_textures(&ctx);
        assert_eq!(state.media.preview_target.get(), Some((320, 180)), "превью показывается — цель живёт");
        state.watching = Some("a".into());
        state.refresh_textures(&ctx);
        assert_eq!(state.media.preview_target.get(), None, "смотрим чужой экран — своё превью не переводится");
        assert_eq!(state.preview.size(), None, "и его текстура сброшена");
    }

    #[test]
    fn new_choice_resets_the_screen_and_keeps_the_name() {
        let mut state = room();
        state.participants = vec![me(), anna()];
        state.screen_error = Some(("Анна".to_string(), "тик".to_string()));
        state.watching_changed(Some("a".into()));
        assert_eq!(state.watched_name.as_deref(), Some("Анна"), "имя показывающего — для шапки");
        assert_eq!(state.screen_error, None, "новый выбор снимает отказ приёма");
        state.watching_changed(None);
        assert_eq!(state.watched_name.as_deref(), Some("Анна"), "имя прошлого выбора не мешает");
    }

    // ---- состояния 5.5 без окна ----

    /// `#room`: комната без показа.
    #[test]
    fn room_shows_tiles_header_dock_and_the_people_panel() {
        let ctx = egui::Context::default();
        let mut state = room();
        state.participants = vec![me(), row("a", "Анна"), row("b", "Борис"), row("c", "Вера")];
        let (actions, drawn, shapes) = show_offscreen(&ctx, &mut state);
        assert!(actions.is_empty(), "без кликов действий нет");
        assert!(text(&drawn, "Default") && text(&drawn, "4 человека в комнате"), "шапка: комната и счёт");
        for label in ["Микрофон", "Показать экран", "Запись", "Выйти"] {
            assert!(text(&drawn, label), "кнопка «{label}» на месте");
        }
        assert!(text(&drawn, "Участники") && text(&drawn, "4"), "панель участников открыта и считает всех");
        for label in ["Анна", "Борис", "Вера", "Дима", "(вы)", "В комнате Default"] {
            assert!(text(&drawn, label), "«{label}» не нарисован");
        }
        assert!(!text(&drawn, "Закончить показ") && !text(&drawn, "Остановить запись") && !text(&drawn, "Перестать смотреть"));
        assert!(!text(&drawn, "показывает экран"), "никто не показывает");
        assert!(image_rect(&shapes).is_none(), "кадра нет");
        // На плитках остальные в порядке списка, пользователь — последним.
        let tile = |name: &str| {
            drawn
                .iter()
                .filter(|d| d.text == name && d.rect.top() > 300.0)
                .last()
                .unwrap_or_else(|| panic!("плитка «{name}»"))
                .rect
                .left()
        };
        assert!(tile("Анна") < tile("Борис") && tile("Борис") < tile("Вера") && tile("Вера") < tile("Дима"), "пользователь на плитках последний");
    }

    /// `#room,anna`: смотрю чужой экран.
    #[test]
    fn watching_shows_the_screen_and_its_caption() {
        let ctx = egui::Context::default();
        let mut state = room();
        state.participants = vec![me(), anna(), row("b", "Борис")];
        state.watching = Some("a".into());
        state.watched_name = Some("Анна".into());
        load_screen(&ctx, &mut state);
        let (_, drawn, shapes) = show_offscreen(&ctx, &mut state);
        assert!(text(&drawn, "Экран Анна") && text(&drawn, "1920×1080"), "шапка называет экран и размер");
        assert!(!text(&drawn, "последний кадр"), "показ идёт");
        assert!(text(&drawn, "Перестать смотреть"));
        assert!(text(&drawn, "Смотрю"), "кнопка Анны активна");
        assert!(!text(&drawn, "показывает экран"), "плиток нет — в области экран");
        let image = image_rect(&shapes).expect("кадр нарисован");
        assert!(image.left() >= 232.0 && image.right() <= 992.0 && image.top() >= 48.0, "кадр в основной области: {image:?}");
        // Показывающий закончил показ: последний кадр остаётся с пометкой (6.2).
        state.participants = vec![me(), row("a", "Анна"), row("b", "Борис")];
        let (_, drawn, shapes) = show_offscreen(&ctx, &mut state);
        assert!(text(&drawn, "последний кадр") && text(&drawn, "Экран Анна"), "шапка помечает последний кадр");
        assert!(image_rect(&shapes).is_some(), "последний кадр стоит в области");
        // Показывающий вышел: кадр стоит, имя помним.
        state.participants = vec![me(), row("b", "Борис")];
        let (_, drawn, shapes) = show_offscreen(&ctx, &mut state);
        assert!(text(&drawn, "Экран Анна") && text(&drawn, "последний кадр"));
        assert!(image_rect(&shapes).is_some());
    }

    /// Решение 22: пока кадр выбранного экрана не пришёл — плитки.
    #[test]
    fn tiles_wait_for_the_first_frame() {
        let ctx = egui::Context::default();
        let mut state = room();
        state.participants = vec![me(), anna()];
        state.watching = Some("a".into());
        state.watched_name = Some("Анна".into());
        let (_, drawn, shapes) = show_offscreen(&ctx, &mut state);
        assert!(text(&drawn, "Экран Анна") && text(&drawn, "Перестать смотреть"), "шапка уже называет экран");
        assert!(text(&drawn, "показывает экран"), "кадра нет — плитки");
        assert!(image_rect(&shapes).is_none());
        assert!(!drawn.iter().any(|d| d.text.starts_with("Ждём экран")), "заглушек ожидания нет");
    }

    #[test]
    fn screen_failure_lands_in_the_main_area() {
        let ctx = egui::Context::default();
        let mut state = room();
        state.participants = vec![me(), anna()];
        state.watching = Some("a".into());
        state.watched_name = Some("Анна".into());
        state.screen_error = Some(("Анна".to_string(), "тик".to_string()));
        let (_, drawn, shapes) = show_offscreen(&ctx, &mut state);
        assert!(text(&drawn, "Не удалось показать экран Анна: тик"), "сообщение в основной области");
        assert!(!text(&drawn, "показывает экран"), "плиток нет — только сообщение");
        assert!(text(&drawn, "Перестать смотреть"), "выбор держится");
        assert!(image_rect(&shapes).is_none());
    }

    /// `#room,meShare,meRec`: сам показываю и пишу.
    #[test]
    fn own_share_shows_the_preview_and_recording_shows_the_timer() {
        let ctx = egui::Context::default();
        let mut state = room();
        state.participants = vec![me(), row("a", "Анна")];
        state.sharing = Sharing::Active("Монитор 1".to_string());
        state.recording = RecordingState::Active {
            folder: std::path::PathBuf::from("C:/Записи/встреча"),
            started_at: Instant::now() - Duration::from_secs(754),
        };
        load_preview(&ctx, &mut state);
        let (_, drawn, shapes) = show_offscreen(&ctx, &mut state);
        assert!(text(&drawn, "Вы показываете «Монитор 1»"), "шапка называет источник");
        assert_eq!(count(&drawn, "Закончить показ"), 2, "в шапке и в панели управления");
        assert!(text(&drawn, "Остановить запись") && text(&drawn, "12:34"), "таймер идёт от старта записи");
        assert!(!text(&drawn, "Запись"), "кнопки «Запись» нет, пока идёт запись");
        assert!(image_rect(&shapes).is_some(), "своё превью в основной области");
        assert!(!text(&drawn, "показывает экран"), "плиток нет");
        // Смотрим чужой экран при своём показе: в области чужой экран, синяя кнопка на месте (5.4).
        state.participants = vec![me(), anna()];
        state.watching = Some("a".into());
        state.watched_name = Some("Анна".into());
        load_screen(&ctx, &mut state);
        let (_, drawn, _) = show_offscreen(&ctx, &mut state);
        assert!(text(&drawn, "Экран Анна") && text(&drawn, "Перестать смотреть"), "в шапке — просмотр (5.4)");
        assert_eq!(count(&drawn, "Закончить показ"), 1, "своя кнопка показа — в панели управления");
    }

    #[test]
    fn starting_share_keeps_the_button_silent() {
        let ctx = egui::Context::default();
        let mut state = room();
        state.participants = vec![me()];
        state.sharing = Sharing::Starting;
        let (_, drawn) = look(&ctx, &mut state);
        assert!(text(&drawn, "Показать экран"), "пока показ запускается, кнопка на месте");
        assert!(!text(&drawn, "Закончить показ"));
        // Кнопка недоступна: клик не открывает диалог и второй показ не запускает.
        assert!(!click(&ctx, &mut state, "Показать экран").iter().any(|a| matches!(a, RoomAction::PickScreenSource)));
    }

    /// `#room,veraRec`: другой участник пишет.
    #[test]
    fn another_recorder_is_marked_in_the_header_and_on_the_tile() {
        let ctx = egui::Context::default();
        let mut state = room();
        state.participants = vec![me(), anna(), row("v", "Вера")];
        state.recorders = vec!["Вера".to_string()];
        let (_, drawn) = look(&ctx, &mut state);
        assert!(text(&drawn, "Запись ведёт Вера"), "метка в шапке");
        assert!(text(&drawn, "ведёт запись"), "строка на плитке Веры");
        assert!(!text(&drawn, "вы ведёте запись"), "своей записи нет");
        state.recorders = vec!["Анна".to_string(), "Вера".to_string()];
        let (_, drawn) = look(&ctx, &mut state);
        assert!(text(&drawn, "Запись ведут Анна и Вера"), "несколько пишущих — «Запись ведут … и …»");
    }

    /// `#room,anna,micOff,reconnect`: микрофон выключен, идёт переподключение.
    #[test]
    fn off_microphone_and_reconnecting_are_named() {
        let ctx = egui::Context::default();
        let mut state = room();
        let mut user = me();
        user.microphone_on = false;
        state.participants = vec![user, anna()];
        state.connection = "Переподключение…".to_string();
        let (_, drawn) = look(&ctx, &mut state);
        assert!(text(&drawn, "микрофон выключен"), "строка состояния на своей плитке");
        assert!(text(&drawn, "Микрофон выключен"), "строка пользователя в сайдбаре");
        assert!(!text(&drawn, "В комнате Default"), "выключенный микрофон важнее (решение P2)");
        assert!(text(&drawn, "Связь с комнатой потеряна. Переподключение…"), "плашка переподключения");
        // Показ при переподключении всё равно можно выбрать — правила MVP 8 без изменений.
        assert!(text(&drawn, "показывает экран"));
    }

    /// Приёмка 11 №17: окно 960×600.
    #[test]
    fn narrow_window_hides_the_people_panel_and_keeps_the_dock_whole() {
        let ctx = egui::Context::default();
        let mut state = room();
        state.participants = vec![me(), anna()];
        let small = egui::vec2(960.0, 600.0);
        let (_, drawn) = {
            let (actions, drawn, _) = show_offscreen_at(&ctx, &mut state, small);
            (actions, drawn)
        };
        assert!(!text(&drawn, "Участники"), "до 1120 px панель участников по умолчанию скрыта");
        for label in ["Микрофон", "Показать экран", "Запись", "Выйти"] {
            let rect = drawn.iter().find(|d| d.text == label).unwrap_or_else(|| panic!("«{label}»")).rect;
            assert!(rect.bottom() <= 600.0 && rect.left() >= 0.0 && rect.right() <= 960.0, "{label} обрезан: {rect:?}");
        }
        state.people = Some(true);
        let (_, drawn) = {
            let (actions, drawn, _) = show_offscreen_at(&ctx, &mut state, small);
            (actions, drawn)
        };
        assert!(text(&drawn, "Участники"), "выбор переключателя открывает панель и в узком окне");
    }

    #[test]
    fn clicks_report_the_users_intention() {
        let ctx = egui::Context::default();
        let mut state = room();
        state.participants = vec![me(), anna()];
        // Строка «показывает экран» на плитке — кнопка (решение P4).
        assert!(click(&ctx, &mut state, "показывает экран").contains(&RoomAction::Watch(Some("a".into()))));
        assert!(click(&ctx, &mut state, "Смотреть").contains(&RoomAction::Watch(Some("a".into()))), "«Смотреть» в панели участников");
        state.watching = Some("a".into());
        state.watched_name = Some("Анна".into());
        assert!(click(&ctx, &mut state, "Перестать смотреть").contains(&RoomAction::Watch(None)));
        assert!(click(&ctx, &mut state, "Микрофон").contains(&RoomAction::ToggleMicrophone));
        assert!(click(&ctx, &mut state, "Выйти").contains(&RoomAction::Leave));
        assert!(click(&ctx, &mut state, "Запись").contains(&RoomAction::StartRecording));
        assert!(click(&ctx, &mut state, "Показать экран").contains(&RoomAction::PickScreenSource));
    }

    // ---- экран и курсор (перенесены из прежнего файла) ----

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

    #[test]
    fn cursor_is_painted_over_the_frame_rect() {
        // Курсор в центре кадра: рисуется внутри прямоугольника кадра.
        let ctx = egui::Context::default();
        let mut state = room();
        state.participants = vec![me(), anna()];
        state.watching = Some("a".into());
        state.watched_name = Some("Анна".into());
        state.media.cursor.update("a", screen_cursor::Sample { seq: 1, visible: true, x: 0.5, y: 0.5 }, Instant::now());
        load_screen(&ctx, &mut state);
        let (_, _, shapes) = show_offscreen(&ctx, &mut state);
        let arrow = shapes.iter().find_map(|clipped| match &clipped.shape {
            egui::Shape::Path(path) if path.closed && path.fill == egui::Color32::WHITE => {
                Some(egui::Rect::from_points(&path.points))
            }
            _ => None,
        });
        let arrow = arrow.expect("стрелка курсора нарисована");
        let frame = image_rect(&shapes).expect("кадр нарисован");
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
