//! Комната (5.3, 5.4): сайдбар в состоянии «в комнате», шапка, основная область — чужой экран,
//! своё превью или плитки, — панель участников и панель управления.
//!
//! Сети экран не касается: состояние комнаты пишут события сессии (машина состояний окна),
//! экран только сообщает о намерениях пользователя — `RoomAction`.

pub mod dialogs;

use std::sync::Arc;
use std::time::Instant;

use crate::api::{Account, RoomInfo};
use crate::session::{CONNECTION_CONNECTED, Device, ParticipantRow, RecordingState, Sharing};
use crate::share::capture::CaptureTarget;
use crate::share::cursor::{CursorState, CursorView};
use crate::share::view::{LatestFrame, ScreenTarget};
use crate::ui::screens::room::dialogs::DialogAction;
use crate::ui::screens::room::pickers::SourcePicker;
use crate::ui::screens::room::texture::{ScreenTexture, ScreenView, clamp_offset, paint_cursor};
use crate::ui::screens::shell::{self, Occupant, ShellAction, UserLineAction};
use crate::ui::theme;
use crate::ui::widgets::{self, Icon, Tone};

/// Режим показа чужого экрана (V4): «Вписать» — по правилам шага 8; «100 %» —
/// натуральный размер (один тексель — один пиксель устройства) с прокруткой.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Zoom {
    /// Кадр вписывается в область, не помещающийся уменьшается (V1, V2).
    #[default]
    Fitted,
    /// Один тексель — один пиксель устройства; прокрутка и перетаскивание.
    Actual,
}

/// Идентификатор панели управления.
const DOCK_ID: &str = "room-dock";
const SHARED_RECORDING: &str = "Расшифровать запись смогут участники встречи. Каждый получит весь текст.";
const REGISTRATION_ONLY: &str = "Встреча появится в истории. Распознавание сейчас приостановлено.";
pub(crate) const LOCAL_RECORDING_ONLY: &str = "Запись сохранится на этом компьютере. Общая расшифровка недоступна.";
const HELPERS: &str = "Доверенные компьютеры";
const EXTERNAL_RECORDING: &str = "Участники получат весь текст записи. Обработку может выполнить доверенный компьютер команды. Его владелец может сохранить аудио и промежуточный текст.";
const UNKNOWN_POLICY: &str = "Участники получат весь текст. Проверяем список доверенных компьютеров. Их владельцы могут сохранить аудио и промежуточный текст.";
const RECONNECTING: &str = "Связь с комнатой потеряна. Переподключение…";
const DEVICES_HINT: &str = "Устройства";
const STARTING_HINT: &str = "Показ вот-вот начнётся";
/// Переключатель «Вписать / 100 %» (V4): подпись показывает режим, в который переходим.
const ZOOM_IN_BUTTON: &str = "100 %";
const ZOOM_FIT_BUTTON: &str = "Вписать";
/// Комната без участников: подпись в основной области вместо тёмного прямоугольника.
const NO_ONE: &str = "В комнате пока никого нет";

/// Действие пользователя в комнате.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoomAction {
    ToggleMicrophone,
    /// Переключает улучшенное шумоподавление (`DeepFilterNet` 3) в тракте микрофона.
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
    StartScreenShare(CaptureTarget),
    StopScreenShare,
    /// Смотреть экран участника; `None` — «Перестать смотреть».
    Watch(Option<String>),
    Leave,
    /// «К серверам» в меню сайдбара: закрыть сервер, вернуться к списку.
    ToServers,
    /// «Покинуть сервер» в меню сайдбара (Р16): закрыть встречу, подтвердить и
    /// удалиться из состава.
    LeaveServer,
    /// Действие строки пользователя сайдбара: поповер и «Выйти» (Р14).
    User(UserLineAction),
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
#[expect(
    clippy::struct_excessive_bools,
    reason = "независимые состояния окна (шумоподавление, микрофон, поповер устройств): сворачивать в структуру — отдельный шаг"
)]
pub struct Room {
    pub info: RoomInfo,
    pub server_name: String,
    /// Отображаемое имя пользователя: своя плитка (Р15). Меняется сразу из профиля
    /// (`apply_name`), не дожидаясь следующего входа; строки остальных приходят из
    /// сессии, имя там ставит сервис при выдаче токена.
    pub display_name: String,
    pub connection: String,
    pub participants: Vec<ParticipantRow>,
    pub microphones: Vec<Device>,
    pub outputs: Vec<Device>,
    /// Идентификаторы выбранных устройств; `None` — системное устройство по умолчанию.
    pub microphone: Option<String>,
    pub output: Option<String>,
    /// Включено ли улучшенное шумоподавление (`DeepFilterNet` 3).
    pub enhanced: bool,
    /// Включён ли микрофон — состояние кнопки дока и поповера устройств. Источник —
    /// событие сессии и оптимистичный клик; список участников его не задаёт.
    pub mic_on: bool,
    /// Приказ микрофона в работе: кнопка приглушена («в процессе»), клики принимает.
    pub mic_pending: bool,
    /// Уровень сигнала своего микрофона 0…1.
    pub mic_level: f32,
    pub recording: RecordingState,
    pub shared_recording: bool,
    pub recognition_paused: bool,
    pub helpers: Vec<String>,
    pub policy_unknown: bool,
    /// Кто из остальных участников пишет встречу.
    pub recorders: Vec<String>,
    pub sharing: Sharing,
    /// Чей экран смотрят; `None` — ничей.
    pub watching: Option<String>,
    /// Имя того, чей экран смотрят: остаётся в шапке, когда показывающий вышел из комнаты.
    pub watched_name: Option<String>,
    /// Режим показа чужого экрана: «Вписать» или «100 %» (V4). Настройка сессии
    /// просмотра: смена показа и выход из комнаты возвращают «Вписать».
    pub zoom: Zoom,
    /// Смещение прокрутки в режиме 100 %: угол кадра относительно угла области, поинты.
    /// `None` — центр кадра в окне (вход в режим, новый показ).
    pub scroll: Option<egui::Vec2>,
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
    #[must_use]
    pub fn new(
        media: RoomMedia,
        room: RoomInfo,
        server_name: String,
        display_name: String,
        enhanced: bool,
        mic_on: bool,
    ) -> Self {
        Self {
            info: room,
            server_name,
            display_name,
            connection: CONNECTION_CONNECTED.to_string(),
            participants: Vec::new(),
            microphones: Vec::new(),
            outputs: Vec::new(),
            microphone: None,
            output: None,
            enhanced,
            mic_on,
            mic_pending: false,
            mic_level: 0.0,
            recording: RecordingState::Idle,
            shared_recording: false,
            recognition_paused: false,
            helpers: Vec::new(),
            policy_unknown: false,
            recorders: Vec::new(),
            sharing: Sharing::Idle,
            watching: None,
            watched_name: None,
            zoom: Zoom::default(),
            scroll: None,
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

    /// Своё превью показывается, когда не смотрится чужой экран и свой показ идёт (5.4).
    fn shows_preview(&self) -> bool {
        self.watching.is_none() && matches!(self.sharing, Sharing::Active(_))
    }

    /// Сессия сообщила фактическое состояние кнопки микрофона: подтвердить оптимистичный
    /// клик или вернуть его на факт.
    pub fn microphone_changed(&mut self, on: bool, pending: bool) {
        self.mic_on = on;
        self.mic_pending = pending;
    }

    /// Смена отображаемого имени из профиля (Р15): своя плитка показывает новое имя
    /// сразу; сайдбар и строка пользователя рисуют учётную запись окна и обновляются
    /// сами.
    pub fn apply_name(&mut self, name: String) {
        self.display_name = name;
    }

    /// Новый список участников: обновляет строки и возвращает имена тех, чей показ кончился
    /// (тост «<Имя> закончил(а) показ», 6.2). `connected` — связь в порядке: во время
    /// собственного переподключения строки исчезают и возвращаются, тоста нет.
    pub fn participants_changed(&mut self, rows: Vec<ParticipantRow>, connected: bool) -> Vec<String> {
        let ended = self.share_toasts.update(&rows, connected);
        self.participants = rows;
        ended
    }

    /// Новый список пишущих: возвращает имена тех, о ком ещё не говорили
    /// (тост «<Имя> начал(а) запись» — один раз при появлении пишущего, 6.3).
    pub fn recorders_changed(&mut self, names: Vec<String>, connected: bool) -> Vec<String> {
        let fresh = self.record_toasts.update(&names, connected);
        self.recorders = names;
        fresh
    }

    /// Смена выбора просмотра: кадр прежнего экрана и его отказ не должны остаться на месте
    /// нового; имя показывающего запоминается для шапки. Режим «100 %» и прокрутка
    /// сбрасываются: новый показ начинается «Вписать» (V4).
    pub fn watching_changed(&mut self, identity: Option<String>) {
        if self.watching == identity {
            return;
        }
        self.screen.clear();
        self.media.screen.set(None);
        self.screen_error = None;
        self.zoom = Zoom::default();
        self.scroll = None;
        if let Some(row) = self
            .participants
            .iter()
            .find(|row| Some(row.identity.as_str()) == identity.as_deref())
        {
            self.watched_name = Some(row.name.clone());
        }
        self.watching = identity;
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

/// Что известно о комнате для выбора основной области.
#[expect(
    clippy::struct_excessive_bools,
    reason = "таблица решений расклада: пять независимых сведений о комнате, каждый — свой член таблицы, а не режим работы"
)]
#[derive(Debug, PartialEq, Eq)]
struct ContentInput {
    /// Смотрим ли чужой экран.
    watching: bool,
    /// Пришёл ли кадр чужого экрана.
    has_frame: bool,
    /// Отказ приёма экрана выбранного показывающего (раздел 8).
    failed: bool,
    /// Идёт ли собственный показ.
    sharing: bool,
    /// Есть ли кадр своего превью.
    has_preview: bool,
}

/// Выбор основной области: смотрим чужой экран, если выбор есть и кадр пришёл; без кадра —
/// плитки, кроме отказа приёма (решение 22); свой показ без чужого — своё превью; иначе плитки.
fn content(input: &ContentInput) -> Content {
    if input.watching {
        if input.has_frame {
            Content::Screen
        } else if input.failed {
            Content::ScreenFailed
        } else {
            Content::Tiles
        }
    } else if input.sharing && input.has_preview {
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
/// считается `Sharing::Active` — строка своего участника его не несёт. Имя своей плитки —
/// `display_name` комнаты (Р15): новое из профиля видно сразу.
fn tiles(
    participants: &[ParticipantRow],
    sharing: &Sharing,
    own_recording: bool,
    recorders: &[String],
    display_name: &str,
) -> Vec<Tile> {
    let tile = |row: &ParticipantRow| Tile {
        identity: row.identity.clone(),
        name: if row.is_self {
            display_name.to_owned()
        } else {
            row.name.clone()
        },
        is_self: row.is_self,
        speaking: row.speaking,
        microphone_on: row.microphone_on,
        status: tile_status(
            row.screen_on || (row.is_self && matches!(sharing, Sharing::Active(_))),
            if row.is_self {
                own_recording
            } else {
                recorders.contains(&row.name)
            },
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
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "расклад плиток: число рядов и столбцов намеренно округляется вниз, значения в диапазоне макета"
)]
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
                egui::pos2(
                    left + column as f32 * step_x,
                    top + row as f32 * (TILE_HEIGHT + TILE_GAP_Y),
                ),
                egui::vec2(TILE_WIDTH, TILE_HEIGHT),
            )
        })
        .collect()
}

/// «N человек в комнате» для шапки (5.4).
fn count_line(count: usize) -> String {
    format!(
        "{} {} в комнате",
        count,
        widgets::plural(count, "человек", "человека", "человек")
    )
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
    if codec.is_empty() {
        Some(format!("{width}×{height}"))
    } else {
        Some(format!("{width}×{height} · {codec}"))
    }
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
        name: row.map_or_else(
            || state.watched_name.clone().unwrap_or_default(),
            |row| row.name.clone(),
        ),
        codec: row.map(|row| row.screen_codec.clone()).unwrap_or_default(),
        live: row.is_some_and(|row| row.screen_on),
    })
}

/// Панель участников по умолчанию открыта в широком окне, в узком — скрыта (7.3).
fn people_default(width: f32) -> bool {
    width > shell::PEOPLE_AUTO_WIDTH
}

/// Состояние кнопки микрофона в доке и поповере устройств: у кнопки свой источник —
/// событие сессии и оптимистичный клик, список участников его не задаёт.
fn microphone_on(state: &Room) -> bool {
    state.mic_on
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
        let now: Vec<(String, String)> = current
            .iter()
            .filter(|row| row.screen_on)
            .map(|row| (row.identity.clone(), row.name.clone()))
            .collect();
        let ended = if connected {
            self.showing
                .iter()
                .filter(|(identity, _)| !now.iter().any(|(known, _)| known == identity))
                .map(|(_, name)| name.clone())
                .collect()
        } else {
            Vec::new()
        };
        self.showing = now;
        ended
    }
}

/// Рисует комнату и возвращает действия пользователя за этот кадр. Сайдбар рисует
/// строку пользователя по учётной записи окна (Р14).
pub fn show(ui: &mut egui::Ui, ctx: &egui::Context, state: &mut Room, account: &Account) -> Vec<RoomAction> {
    let mut actions = Vec::new();
    let people_open = state
        .people
        .unwrap_or_else(|| people_default(ui.ctx().content_rect().width()));
    state.refresh_textures(ctx);

    if people_open {
        egui::Panel::right(shell::PARTICIPANTS_ID)
            .resizable(false)
            .exact_size(shell::PARTICIPANTS_WIDTH)
            .frame(
                egui::Frame::new()
                    .fill(theme::SIDEBAR)
                    .inner_margin(egui::Margin::same(8)),
            )
            .show(ui, |ui| actions.extend(people_panel(ui, state)));
    }
    egui::Panel::left(shell::SIDEBAR_ID)
        .resizable(false)
        .exact_size(shell::SIDEBAR_WIDTH)
        .frame(
            egui::Frame::new()
                .fill(theme::SIDEBAR)
                .inner_margin(egui::Margin::same(8)),
        )
        .show(ui, |ui| actions.extend(sidebar(ui, state, account)));
    egui::Panel::top(shell::HEADER_ID)
        .resizable(false)
        .exact_size(shell::HEADER_HEIGHT)
        .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(16, 0)))
        .show(ui, |ui| actions.extend(header(ui, state)));
    if state.shared_recording {
        egui::Panel::top("recording-policy")
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::SIDEBAR)
                    .inner_margin(egui::Margin::symmetric(16, 6)),
            )
            .show(ui, |ui| {
                recording_policy(ui, state);
            });
    }
    // Панель управления возвращает «▾» — якорь поповера устройств.
    let caret = egui::Panel::bottom(DOCK_ID)
        .resizable(false)
        .frame(egui::Frame::new().inner_margin(egui::Margin {
            left: 16,
            right: 16,
            top: 12,
            bottom: 18,
        }))
        .show(ui, |ui| dock(ui, state, &mut actions))
        .inner;
    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(theme::MAIN)
                .inner_margin(egui::Margin::same(16)),
        )
        .show(ui, |ui| main_area(ui, state, &mut actions));
    devices(ui, state, &caret, &mut actions);
    actions
}

/// Сайдбар в состоянии «в комнате» (5.3): строка комнаты активна, индикаторы комнаты, все,
/// кто в ней, включая пользователя; низ — строка пользователя по учётной записи (Р14)
/// со строкой статуса «В комнате <комната>» или красным «Микрофон выключен» (У5 5.4).
fn sidebar(ui: &mut egui::Ui, state: &mut Room, account: &Account) -> Vec<RoomAction> {
    // Состояние микрофона для строки статуса — кнопки, как у панели управления: его
    // ведёт сессия и оптимистичный клик, список участников его не задаёт.
    let status = shell::StatusLine::in_room(microphone_on(state));
    let Room {
        server_name,
        info,
        participants,
        sharing,
        recording,
        recorders,
        chrome,
        ..
    } = state;
    let occupants: Vec<Occupant<'_>> = participants.iter().map(Occupant::from).collect();
    let flags = shell::RoomFlags {
        active: true,
        screen_on: participants.iter().any(|row| row.screen_on) || matches!(sharing, Sharing::Active(_)),
        recording: recording_active(recording) || !recorders.is_empty(),
    };
    shell::show_sidebar(
        ui,
        shell::Server {
            name: server_name.as_str(),
            room: &*info,
        },
        &occupants,
        flags,
        status,
        account,
        chrome,
    )
    .into_iter()
    .filter_map(|action| match action {
        // Пользователь уже в комнате: клик по её строке ничего не меняет.
        ShellAction::RoomRow => None,
        ShellAction::ToServers => Some(RoomAction::ToServers),
        ShellAction::LeaveServer => Some(RoomAction::LeaveServer),
        ShellAction::User(user) => Some(RoomAction::User(user)),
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
    let hovered = ui
        .interact(
            rect,
            egui::Id::unique(("person-hover", &row.identity)),
            egui::Sense::hover(),
        )
        .hovered();
    // Подсветка наведения текущего кадра: rect прошлого кадра отставал при смене
    // расклада над строкой и рисовался не на месте строки.
    if hovered {
        ui.painter()
            .rect_filled(rect, 8.0, egui::Color32::from_white_alpha(0x0D));
    }
    let mut line = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(widgets::ROW_INSET, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    // У выключенного микрофона кольца не бывает (6.1).
    let ring = widgets::speaking_ring(
        line.ctx(),
        "people-speaking",
        &row.identity,
        row.speaking && row.microphone_on,
    );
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
                actions.push(RoomAction::Watch(if watching {
                    None
                } else {
                    Some(row.identity.clone())
                }));
            }
        }
    });
}

fn recording_policy(ui: &mut egui::Ui, state: &Room) {
    let text = if state.policy_unknown {
        UNKNOWN_POLICY
    } else if state.recognition_paused {
        REGISTRATION_ONLY
    } else if state.helpers.is_empty() {
        SHARED_RECORDING
    } else {
        EXTERNAL_RECORDING
    };
    ui.label(egui::RichText::new(text).small().color(theme::TEXT_SECONDARY));
    if !state.helpers.is_empty() {
        ui.collapsing(format!("{HELPERS} ({})", state.helpers.len()), |ui| {
            egui::ScrollArea::vertical().max_height(96.0).show(ui, |ui| {
                for name in &state.helpers {
                    ui.label(name);
                }
            });
        });
    }
}

/// Шапка (5.4): слева — состояние основной области, справа — метка чужой записи, действие
/// показа или просмотра и переключатель панели участников.
fn header(ui: &mut egui::Ui, state: &mut Room) -> Vec<RoomAction> {
    let mut actions = Vec::new();
    let watched = watched(state);
    let sharing_active = matches!(state.sharing, Sharing::Active(_));
    // Подпись слева: «Экран <имя>» и размер, `Вы показываете «<источник>»` или комната со счётом.
    let (title, detail) = match (&watched, &state.sharing) {
        (Some(watched), _) => (
            format!("Экран {}", watched.name),
            state.screen.size().map(|(width, height)| format!("{width}×{height}")),
        ),
        (None, Sharing::Active(source)) => (format!("Вы показываете «{source}»"), None),
        (None, _) => (state.info.name.clone(), Some(count_line(state.participants.len()))),
    };
    let last_frame = watched.as_ref().is_some_and(|watched| !watched.live);
    let hint = watched
        .as_ref()
        .and_then(|watched| screen_hint(state.screen.size(), &watched.codec));
    let recorders = recorders_line(&state.recorders);
    let live = watched.is_some() || sharing_active;
    let people_open = state
        .people
        .unwrap_or_else(|| people_default(ui.ctx().content_rect().width()));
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
                ui.label(
                    egui::RichText::new(title)
                        .font(egui::FontId::new(15.0, theme::heavy_family()))
                        .color(if live { theme::BLUE } else { theme::TEXT }),
                );
                if let Some(detail) = detail {
                    ui.label(egui::RichText::new(detail).size(13.0).color(theme::TEXT_TERTIARY));
                }
                if last_frame {
                    // Показывающий закончил показ или ушёл: в области последний кадр (6.2).
                    ui.label(
                        egui::RichText::new("последний кадр")
                            .size(13.0)
                            .color(theme::TEXT_TERTIARY),
                    );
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
                // Переключатель «Вписать / 100 %» (V4): состояние — свойство сессии
                // просмотра, как выбор панели участников, — меняется без действия окна.
                let (label, next) = match state.zoom {
                    Zoom::Fitted => (ZOOM_IN_BUTTON, Zoom::Actual),
                    Zoom::Actual => (ZOOM_FIT_BUTTON, Zoom::Fitted),
                };
                if small_button(ui, label).clicked() {
                    state.zoom = next;
                    state.scroll = None;
                }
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
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), egui::FontId::proportional(13.0), theme::RED_TEXT);
    let width = 10.0 + 9.0 + 8.0 + galley.size().x + 10.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 28.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 14.0, theme::red_tint());
    ui.painter()
        .circle_filled(egui::pos2(rect.left() + 14.5, rect.center().y), 4.5, theme::RED);
    ui.painter().galley(
        egui::pos2(rect.left() + 27.0, rect.center().y - galley.size().y * 0.5),
        galley,
        theme::RED_TEXT,
    );
}

fn main_area(ui: &mut egui::Ui, state: &mut Room, actions: &mut Vec<RoomAction>) {
    let area = ui.available_rect_before_wrap();
    // Первому кадру уже нужен размер области. Когда придёт изображение,
    // ScreenTexture::show уточнит размер с учётом пропорций источника.
    if state.shows_preview() && state.preview.size().is_none() {
        let (_, size) = kiotalk_core::screen::area_in_pixels(
            (area.left(), area.top()),
            (area.width(), area.height()),
            ui.ctx().pixels_per_point(),
        );
        state
            .media
            .preview_target
            .set((size.0 > 0 && size.1 > 0).then_some(size));
    }
    let watched = watched(state);
    let has_frame = state.screen.size().is_some();
    let failed = state.screen_error.is_some();
    match content(&ContentInput {
        watching: state.watching.is_some(),
        has_frame,
        failed,
        sharing: matches!(state.sharing, Sharing::Active(_)),
        has_preview: state.preview.size().is_some(),
    }) {
        Content::Screen => show_screen(ui, state, area),
        Content::ScreenFailed => {
            let reason = state
                .screen_error
                .as_ref()
                .map_or_else(String::new, |(_, reason)| reason.clone());
            message(
                ui,
                area,
                format!(
                    "Не удалось показать экран {}: {reason}",
                    watched.map_or_else(String::new, |watched| watched.name)
                ),
            );
        }
        Content::OwnPreview => {
            let _ = state
                .preview
                .show(ui, area, &state.media.preview_target, ScreenView::Fitted);
        }
        Content::Tiles => tiles_area(ui, state, area, actions),
    }
    banner(ui, state, area);
}

/// Чужой экран (V1, V2, V4): кадр по пиксельной сетке либо натурального размера
/// с прокруткой, курсор отдельным слоем поверх него — только в пределах области.
fn show_screen(ui: &mut egui::Ui, state: &mut Room, area: egui::Rect) {
    let pp = ui.ctx().pixels_per_point();
    if matches!(state.zoom, Zoom::Actual) {
        scroll_screen(ui, state, area, pp);
    }
    let view = match (&state.zoom, state.scroll.as_mut()) {
        (Zoom::Actual, Some(offset)) => ScreenView::Actual(offset),
        // Прокрутки ещё нет — кадра нет и в области плитки; вписанный вид безопасен.
        _ => ScreenView::Fitted,
    };
    if let Some(rect) = state.screen.show(ui, area, &state.media.screen, view) {
        state
            .cursor_view
            .observe(state.watching.as_deref(), &state.media.cursor);
        if let Some((x, y)) = state.cursor_view.tick(Instant::now()) {
            let painter = ui.painter().clone().with_clip_rect(area);
            paint_cursor(
                &painter,
                egui::pos2(rect.left() + x * rect.width(), rect.top() + y * rect.height()),
                pp,
            );
        }
    }
}

/// Прокрутка режима 100 % (V4): перетаскивание и колесо двигают кадр (Shift+колесо —
/// по горизонтали, как в egui); без истории прокрутки кадр встаёт центром в окно.
/// За края кадра выйти нельзя.
#[expect(
    clippy::cast_precision_loss,
    reason = "стороны кадра в поинтах: размеры кадров заведомо в пределах точности f32, дробный хвост пикселя не значим"
)]
fn scroll_screen(ui: &mut egui::Ui, state: &mut Room, area: egui::Rect, pixels_per_point: f32) {
    let Some(source) = state.screen.size() else {
        return;
    };
    let frame = egui::vec2(source.0 as f32 / pixels_per_point, source.1 as f32 / pixels_per_point);
    let mut offset = state
        .scroll
        .unwrap_or_else(|| egui::vec2((area.width() - frame.x) * 0.5, (area.height() - frame.y) * 0.5));
    let response = ui.allocate_rect(area, egui::Sense::drag());
    offset += response.drag_delta();
    offset += ui.input(|input| input.smooth_scroll_delta);
    clamp_offset(&mut offset, area, frame);
    state.scroll = Some(offset);
}

/// Сообщение вместо содержимого основной области (раздел 8).
fn message(ui: &mut egui::Ui, area: egui::Rect, text: String) {
    ui.painter().text(
        area.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(15.0),
        theme::RED_TEXT,
    );
}

/// Плитки участников (5.3): ряды по ширине области, по центру.
fn tiles_area(ui: &mut egui::Ui, state: &Room, area: egui::Rect, actions: &mut Vec<RoomAction>) {
    let tiles = tiles(
        &state.participants,
        &state.sharing,
        recording_active(&state.recording),
        &state.recorders,
        &state.display_name,
    );
    if tiles.is_empty() {
        // Комната без участников — не тёмный прямоугольник: подпись по центру, как в лобби.
        ui.painter().text(
            area.center(),
            egui::Align2::CENTER_CENTER,
            NO_ONE,
            egui::FontId::proportional(15.0),
            theme::TEXT_TERTIARY,
        );
        return;
    }
    for (rect, tile) in tile_rects(area, tiles.len()).into_iter().zip(tiles) {
        let mut column = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(egui::Layout::top_down(egui::Align::Center)),
        );
        let ring = widgets::speaking_ring(
            column.ctx(),
            "tile-speaking",
            &tile.identity,
            tile.speaking && tile.microphone_on,
        );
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
    let Some(text) = tile.status.text(tile.is_self) else {
        return;
    };
    let (color, symbol) = match tile.status {
        TileStatus::Showing => (theme::BLUE, Some((Icon::MonitorUp, 14.0))),
        TileStatus::Recording => (theme::RED, Some((Icon::Record, 12.0))),
        TileStatus::MicrophoneOff => (theme::TEXT_TERTIARY, None),
        TileStatus::None => return,
    };
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), egui::FontId::proportional(13.0), color);
    let icon_width = symbol.map_or(0.0, |(_, side)| side + 5.0);
    let width = icon_width + galley.size().x;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 20.0), egui::Sense::hover());
    if let Some((symbol, side)) = symbol {
        let center = egui::pos2(rect.left() + side * 0.5, rect.center().y);
        widgets::icon(
            ui.painter(),
            symbol,
            egui::Rect::from_center_size(center, egui::vec2(side, side)),
            color,
        );
    }
    let text_left = rect.left() + icon_width;
    let text_top = rect.center().y - galley.size().y * 0.5;
    ui.painter()
        .galley(egui::pos2(text_left, text_top), galley.clone(), color);
    if tile.status == TileStatus::Showing && !tile.is_self {
        let id = egui::Id::unique(("tile-status", &tile.identity));
        // Наведение подчёркивает строку; регистрация после рисования — хит-тест egui отдаёт
        // клик нарисованному позже.
        if ui.ctx().read_response(id).is_some_and(|previous| previous.hovered()) {
            ui.painter().line_segment(
                [
                    egui::pos2(text_left, text_top + galley.size().y),
                    egui::pos2(text_left + galley.size().x, text_top + galley.size().y),
                ],
                egui::Stroke::new(1.0, color),
            );
        }
        if ui.interact(rect, id, egui::Sense::click()).clicked() {
            actions.push(RoomAction::Watch(Some(tile.identity.clone())));
        }
    }
}

/// Группа «Микрофон»: кнопка и «▾» в одной подложке; выключенный — красная группа.
/// Возвращает «▾» — якорь поповера устройств.
fn microphone_group(
    ui: &mut egui::Ui,
    state: &mut Room,
    microphone_on: bool,
    actions: &mut Vec<RoomAction>,
) -> egui::Response {
    // «В процессе»: приказ у сессии в работе — иконка и фон приглушены, без таймерных
    // анимаций (детерминированный кадр для вёрстки). Кнопка клики принимает.
    let dim = |color: egui::Color32| {
        if state.mic_pending {
            color.gamma_multiply(0.5)
        } else {
            color
        }
    };
    let tone = match (microphone_on, state.mic_pending) {
        (true, true) => Tone::GhostPending,
        (false, true) => Tone::GhostOffPending,
        (true, false) => Tone::Ghost,
        (false, false) => Tone::GhostOff,
    };
    let group = egui::Frame::new()
        .fill(dim(if microphone_on {
            egui::Color32::from_white_alpha(0x0D)
        } else {
            theme::red_tint()
        }))
        .corner_radius(10.0)
        .inner_margin(egui::Margin::symmetric(2, 0));
    let caret = group
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let symbol = if microphone_on { Icon::Mic } else { Icon::MicOff };
                if widgets::status_button(ui, symbol, "Микрофон", None, tone).clicked() {
                    actions.push(RoomAction::ToggleMicrophone);
                }
                // ▾ — устройства: поповер открывается над ним. Каретка 20: панель
                // сжималась под минимум окна 760 (узкий вьюпорт v2).
                let (rect, _) = ui.allocate_exact_size(egui::vec2(20.0, widgets::DOCK_BUTTON), egui::Sense::hover());
                let caret = ui.interact(rect, egui::Id::unique("room-devices-caret"), egui::Sense::click());
                if ui
                    .ctx()
                    .read_response(caret.id)
                    .is_some_and(|previous| previous.hovered())
                {
                    ui.painter()
                        .rect_filled(rect, 8.0, egui::Color32::from_black_alpha(0x38));
                }
                widgets::icon(
                    ui.painter(),
                    Icon::ChevronDown,
                    egui::Rect::from_center_size(rect.center(), egui::vec2(14.0, 14.0)),
                    if microphone_on {
                        theme::TEXT_SECONDARY
                    } else {
                        theme::RED_TEXT
                    },
                );
                caret
            })
        })
        .inner
        .inner;
    if caret.clicked() {
        state.devices_open = !state.devices_open;
    }
    let _ = caret.clone().on_hover_text(DEVICES_HINT);
    caret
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
        RecordingState::Active { started_at, .. } => (
            Icon::Stop,
            "Остановить запись",
            Some(widgets::clock(started_at.elapsed())),
            Tone::Record,
        ),
        RecordingState::Idle | RecordingState::Finished(_) | RecordingState::Incomplete(_) => {
            (Icon::Record, "Запись", None, Tone::Plain)
        }
    };
    // Путь к папке записи — в подсказке кнопки (6.3).
    let folder = match &state.recording {
        RecordingState::Active { folder, .. } => Some(folder.display().to_string()),
        RecordingState::Idle | RecordingState::Finished(_) | RecordingState::Incomplete(_) => None,
    };
    let container = egui::Frame::new()
        .fill(theme::SURFACE)
        .stroke(egui::Stroke::new(1.0, theme::LINE))
        .corner_radius(16.0)
        .inner_margin(egui::Margin::same(8))
        .shadow(egui::epaint::Shadow {
            offset: [0, 14],
            blur: 36,
            spread: 0,
            color: egui::Color32::from_black_alpha(0x8C),
        });
    ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
        container.show(ui, |ui| {
            ui.horizontal(|ui| {
                // Промежутки 4: панель сжималась под минимум окна 760 (узкий вьюпорт v2).
                ui.spacing_mut().item_spacing.x = 4.0;
                let caret = microphone_group(ui, state, microphone_on, actions);
                // Показ экрана: пока запускается, кнопка недоступна с подсказкой (6.2).
                let share = ui
                    .add_enabled_ui(!starting, |ui| {
                        widgets::status_button(ui, share_symbol, share_text, None, share_tone)
                    })
                    .inner;
                if share.clicked() {
                    actions.push(if matches!(state.sharing, Sharing::Active(_)) {
                        RoomAction::StopScreenShare
                    } else {
                        RoomAction::PickScreenSource
                    });
                }
                if starting {
                    let _ = share.on_disabled_hover_text(STARTING_HINT);
                }
                let record = widgets::status_button(ui, record_symbol, record_text, detail.as_deref(), record_tone);
                if record.clicked() {
                    actions.push(if recording {
                        RoomAction::StopRecording
                    } else {
                        RoomAction::StartRecording
                    });
                }
                if let Some(folder) = folder {
                    let _ = record.on_hover_text(folder);
                } else if !state.shared_recording {
                    let _ = record.on_hover_text(LOCAL_RECORDING_ONLY);
                }
                // Разделитель перед выходом.
                ui.add_space(4.0);
                let (rect, _) = ui.allocate_exact_size(egui::vec2(1.0, 24.0), egui::Sense::hover());
                ui.painter().rect_filled(rect, 0.0, theme::LINE_STRONG);
                ui.add_space(4.0);
                if widgets::status_button(ui, Icon::LogOut, "Выйти", None, Tone::Leave).clicked() {
                    actions.push(RoomAction::Leave);
                }
                caret
            })
        })
    })
    .inner
    .inner
    .inner
}

/// Плашка переподключения (6.6): сверху по центру основной области, пока SDK переподключается.
fn banner(ui: &mut egui::Ui, state: &Room, area: egui::Rect) {
    if state.connection == CONNECTION_CONNECTED {
        return;
    }
    // Спиннер живой: окно перерисовывается чаще, пока плашка стоит.
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    let galley = ui
        .painter()
        .layout_no_wrap(RECONNECTING.to_owned(), egui::FontId::proportional(13.0), theme::TEXT);
    let width = 14.0 + 14.0 + 10.0 + galley.size().x + 14.0;
    let rect = egui::Rect::from_min_size(
        egui::pos2(area.center().x - width * 0.5, area.top() + 12.0),
        egui::vec2(width, 36.0),
    );
    let painter = ui.painter();
    painter.rect_filled(rect, 18.0, theme::RAISED);
    painter.rect_stroke(
        rect,
        18.0,
        egui::Stroke::new(1.0, theme::LINE_STRONG),
        egui::StrokeKind::Inside,
    );
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(14.0, 11.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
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
    let Room {
        devices_open,
        microphones,
        outputs,
        microphone,
        output,
        enhanced,
        mic_level,
        ..
    } = state;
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

pub mod pickers;
pub(crate) mod texture;

#[cfg(test)]
mod tests;
