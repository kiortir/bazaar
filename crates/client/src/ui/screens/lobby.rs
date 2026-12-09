//! Лобби сервера (5.2, У5 5.3): постоянный состав сервера с пометками «в комнате»,
//! «Присоединиться», устройства и уровень.
//!
//! Сети лобби не касается: состав и список участников запрашивает машина состояний
//! окна (задача 10) по расписанию `Poll`, а экран только сообщает о намерениях
//! пользователя — `LobbyAction`.

use std::time::{Duration, Instant};

use crate::api::{Account, Member, RoomInfo, RoomMember};
use crate::audio::devices::LobbyAudio;
use crate::session::JoinError;
use crate::ui::screens::shell::{self, UserLineAction};

/// Расписание опроса: сразу при открытии лобби и раз в 5 секунд (8.5).
pub struct Poll {
    next: Option<Instant>,
}

impl Poll {
    #[must_use]
    pub fn start(now: Instant) -> Self {
        Self { next: Some(now) }
    }

    /// Ссылка на опрос, если пора; после — пауза 5 секунд.
    pub fn due(&mut self, now: Instant) -> bool {
        match self.next {
            Some(deadline) if deadline <= now => {
                self.next = Some(now + Duration::from_secs(5));
                true
            }
            _ => false,
        }
    }

    pub fn stop(&mut self) {
        self.next = None;
    }

    /// Остановлен ли опрос. Тестовый интерфейс: машина состояний окна бросает лобби
    /// целиком вместе с расписанием, проверять его ей незачем.
    #[must_use]
    pub fn stopped(&self) -> bool {
        self.next.is_none()
    }
}

/// Действие пользователя в лобби.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LobbyAction {
    /// «Присоединиться» или «Повторить» после отказа; то же — клик по строке комнаты.
    Join,
    /// Клик по строке комнаты в сайдбаре — тот же вход.
    RoomRow,
    /// «К серверам» в меню шапки: закрыть сервер, вернуться к списку.
    ToServers,
    /// «Покинуть сервер» в меню шапки (Р16): машина спросит подтверждение и удалит
    /// из состава.
    LeaveServer,
    /// Выбор микрофона; `None` — системное устройство по умолчанию.
    SelectMicrophone(Option<String>),
    /// Выбор устройства вывода; `None` — системное устройство по умолчанию.
    SelectOutput(Option<String>),
    /// Действие строки пользователя сайдбара: поповер и «Выйти» (Р14).
    User(UserLineAction),
}

/// Состояние лобби. `present` уже отсортирован `api::room_participants`, `members`
/// приходят с ответом на открытие сервера. Строка пользователя сайдбара рисуется
/// по учётной записи окна: её передаёт `show` каждый кадр (Р14), в `Lobby` её нет.
pub struct Lobby {
    pub server_name: String,
    pub room: RoomInfo,
    /// Постоянный состав сервера (Р11): полный список приходит с открытием, основная
    /// область рисует его с пометками «в комнате» (У5 5.3); `present` дополняет его
    /// «сейчас в комнате».
    pub members: Vec<Member>,
    /// Кто сейчас в комнате — из опроса (8.5): сайдбар и счётчики.
    pub present: Vec<RoomMember>,
    pub poll: Poll,
    /// Идёт вход в комнату: «Присоединиться» недоступна, рядом спиннер (решение 7).
    pub joining: bool,
    /// Отказ входа под кнопкой (8.6); `None` — его нет.
    pub join_error: Option<JoinError>,
    /// `None` только в тестах: живое лобби всегда держит тракт.
    pub audio: Option<LobbyAudio>,
    /// Состояние сайдбара между кадрами — меню сервера и поповер пользователя
    /// (`shell::Chrome`).
    pub chrome: shell::Chrome,
    /// Сообщение после конца встречи (8: «Запись не закрылась при выходе»); `None` — его нет.
    pub exit_notice: Option<String>,
}

impl Lobby {
    /// Живое лобби строит машина состояний: `Lobby::new(server_name, room, members, audio)`.
    #[must_use]
    pub fn new(server_name: String, room: RoomInfo, members: Vec<Member>, audio: LobbyAudio) -> Self {
        Self {
            server_name,
            room,
            members,
            present: Vec::new(),
            poll: Poll::start(Instant::now()),
            joining: false,
            join_error: None,
            audio: Some(audio),
            chrome: shell::Chrome::default(),
            exit_notice: None,
        }
    }
}

/// Тексты экрана (спека интерфейса 5.2, P1).
const JOIN: &str = "Присоединиться";
const NO_ONE: &str = "В комнате пока никого нет";
/// Пустой поповер селекта — не пустой прямоугольник: списки ещё собираются фоновым
/// запросом (`devices_pending`) или устройств не нашлось вовсе.
const DEVICES_PENDING: &str = "Список устройств обновляется…";
const DEVICES_MISSING: &str = "Устройства не найдены";
/// Устройство вывода не переключилось: строка под селектами, в значении — причина.
const OUTPUT_SWITCH_FAILED: &str = "Устройство вывода не переключилось";
/// Состав сервера (У5 5.3, тексты дословно): заголовок с числом и пометка присутствия.
const ROSTER: &str = "Состав";
const IN_ROOM_MARK: &str = "в комнате";
/// Ширина списка состава (прототип У5 5.3: `min(440px, 100%)`).
const ROSTER_WIDTH: f32 = 440.0;
/// Строка состава 44 px, аватар 40 px, промежуток строк 2 px (прототип).
const ROSTER_ROW: f32 = 44.0;
const ROSTER_AVATAR: f32 = 40.0;
const ROSTER_GAP: f32 = 2.0;
/// Приглушение офлайн-строки (прототип У5 5.3: `.mem.dim { opacity: .45 }`).
const OFFLINE_OPACITY: f32 = 0.45;

/// Рисует лобби: сайдбар (`shell.rs`), шапку над основной областью и саму основную
/// область. Сайдбар рисует строку пользователя по учётной записи окна (Р14).
pub fn show(ui: &mut egui::Ui, ctx: &egui::Context, state: &mut Lobby, account: &Account) -> Vec<LobbyAction> {
    // Контекст сайдбару больше не нужен — поповеры сами читают его из откликов;
    // параметр остаётся, чтобы машина состояний звала экран одинаково.
    let _ = ctx;
    let mut actions = Vec::new();

    // Сайдбар (shell.rs): поля состояния расходятся на отдельные ссылки, ничего не копируется;
    // из них сайдбар меняет только `chrome`.
    {
        let Lobby {
            server_name,
            room,
            present,
            chrome,
            ..
        } = state;
        let occupants: Vec<shell::Occupant<'_>> = present.iter().map(shell::Occupant::from).collect();
        // Индикатор показа на строке комнаты в лобби даёт опрос комнаты (как в шаге 2).
        let flags = shell::RoomFlags {
            active: false,
            screen_on: present.iter().any(|member| member.screen_on),
            recording: false,
        };
        egui::Panel::left(shell::SIDEBAR_ID)
            .resizable(false)
            .exact_size(shell::SIDEBAR_WIDTH)
            .frame(
                egui::Frame::new()
                    .fill(crate::ui::theme::SIDEBAR)
                    .inner_margin(egui::Margin::same(8)),
            )
            .show(ui, |ui| {
                let shown = shell::show_sidebar(
                    ui,
                    shell::Server {
                        name: server_name.as_str(),
                        room: &*room,
                    },
                    &occupants,
                    flags,
                    // Строка статуса (У5 5.4): в лобби пользователь не в комнате.
                    shell::StatusLine::NotInRoom,
                    account,
                    chrome,
                );
                // Действия сайдбара — действия лобби; клик по строке комнаты и здесь входит в комнату.
                actions.extend(shown.into_iter().map(|action| match action {
                    shell::ShellAction::ToServers => LobbyAction::ToServers,
                    shell::ShellAction::LeaveServer => LobbyAction::LeaveServer,
                    shell::ShellAction::RoomRow => LobbyAction::RoomRow,
                    shell::ShellAction::User(user) => LobbyAction::User(user),
                }));
            });
    }

    egui::Panel::top(shell::HEADER_ID)
        .resizable(false)
        .exact_size(shell::HEADER_HEIGHT)
        .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(16, 0)))
        .show(ui, |ui| {
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let count = state.present.len();
                let caption = format!(
                    "{} · {} {} в комнате",
                    state.room.name,
                    count,
                    crate::ui::widgets::plural(count, "человек", "человека", "человек"),
                );
                ui.label(
                    egui::RichText::new(caption)
                        .small()
                        .color(crate::ui::theme::TEXT_SECONDARY),
                );
            });
        });

    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(crate::ui::theme::MAIN)
                .inner_margin(egui::Margin::same(24)),
        )
        .show(ui, |ui| main_area(ui, state, &mut actions));

    actions
}

/// Оценка высоты столбца лобби для первого кадра, когда ещё нечего брать из прошлого.
const COLUMN_HEIGHT_GUESS: f32 = 240.0;

/// Основная область по центру (7.3): аватары, имя комнаты, кто в ней, «Присоединиться»
/// и ряд устройств.
///
/// Столбец центрируется по вертикали отступом сверху: расклад egui по вертикали не
/// центрует (курсор уходит в бесконечность), поэтому высота столбца берётся из прошлого
/// кадра — первый кадр рисует оценку, дальше выравнивание точное.
fn main_area(ui: &mut egui::Ui, state: &mut Lobby, actions: &mut Vec<LobbyAction>) {
    let height_id = egui::Id::unique("lobby-column-height");
    let previous_height = ui
        .ctx()
        .data(|d| d.get_temp::<f32>(height_id))
        .unwrap_or(COLUMN_HEIGHT_GUESS);
    let available = ui.available_rect_before_wrap();
    let top_offset = ((available.height() - previous_height) * 0.5).max(0.0);
    let mut column = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(egui::Rect::from_min_size(
                egui::pos2(available.left(), available.top() + top_offset),
                egui::vec2(available.width(), available.height() - top_offset),
            ))
            .layout(egui::Layout::top_down(egui::Align::Center)),
    );
    column_content(&mut column, state, actions);
    // Фактическая высота столбца — следующему кадру.
    let actual_height = column.min_rect().height();
    ui.ctx().data_mut(|d| d.insert_temp(height_id, actual_height));
}

/// Столбец лобби: имя комнаты, кто в ней, «Присоединиться», ряд устройств и постоянный
/// состав сервера.
fn column_content(ui: &mut egui::Ui, state: &mut Lobby, actions: &mut Vec<LobbyAction>) {
    ui.heading(&state.room.name);
    people_line(ui, state);
    ui.add_space(16.0);

    // «Присоединиться»: во время входа недоступна, рядом спиннер (решение 7).
    let join = ui.horizontal(|ui| {
        let response = crate::ui::widgets::primary_button_on(ui, JOIN, !state.joining);
        if state.joining {
            ui.spinner();
        }
        response
    });
    if join.inner.clicked() {
        actions.push(LobbyAction::Join);
    }

    // Отказ входа под кнопкой (8.6); у повторяемых отказов рядом «Повторить».
    if let Some(error) = &state.join_error {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(error.text()).small().color(crate::ui::theme::RED));
            if error.retryable() && crate::ui::widgets::link_button(ui, "Повторить").clicked() {
                actions.push(LobbyAction::Join);
            }
        });
    }

    // Сообщение после конца встречи (8: «Запись не закрылась при выходе») — в лобби под кнопкой.
    if let Some(notice) = &state.exit_notice {
        ui.label(
            egui::RichText::new(notice.as_str())
                .small()
                .color(crate::ui::theme::RED),
        );
    }

    ui.add_space(16.0);
    device_row(ui, state, actions);
    roster(ui, state);
}

/// Состав сервера (У5 5.3): постоянный список под рядом устройств — заголовок
/// «Состав · N человек» (число — весь состав, не только присутствующие) и строки
/// по алфавиту отображаемых имён (Р15): у находящихся в комнате зелёная пометка
/// «в комнате», офлайн-строки приглушены; «(вы)» в составе не ставится — эталон,
/// кто где, это сайдбар и стенд.
fn roster(ui: &mut egui::Ui, state: &Lobby) {
    ui.add_space(10.0);
    let count = state.members.len();
    // Столбец лобби центрирует детей по горизонтали, а кнопка и устройства прижаты
    // к его левой линии; состав — с ними на одной кромке (прототип У5 5.3).
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), 0.0),
        egui::Layout::top_down(egui::Align::LEFT),
        |ui| {
            ui.label(
                egui::RichText::new(format!(
                    "{ROSTER} · {count} {}",
                    crate::ui::widgets::plural(count, "человек", "человека", "человек")
                ))
                .small()
                .color(crate::ui::theme::TEXT_SECONDARY),
            );
            // Список фиксированной ширины прототипа (`min(440px, 100%)`): строки
            // прижаты к его левому краю, пометка присутствия — к правому.
            let width = ROSTER_WIDTH.min(ui.available_width());
            ui.allocate_ui_with_layout(
                egui::vec2(width, 0.0),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    ui.spacing_mut().item_spacing.y = ROSTER_GAP;
                    for member in roster_order(&state.members) {
                        let in_room = state.present.iter().any(|row| row.identity == member.id);
                        member_row(ui, member, in_room);
                    }
                },
            );
        },
    );
}

/// Состав в порядке отображаемых имён без учёта регистра (Р15): пометка «в комнате»
/// порядок не меняет.
fn roster_order(members: &[Member]) -> Vec<&Member> {
    let mut rows: Vec<&Member> = members.iter().collect();
    rows.sort_by_key(|member| member.display_name.to_lowercase());
    rows
}

/// Строка состава: аватар 40 px с цветом по `Member.id` (Р18), имя 15 px; у находящегося
/// в комнате — зелёная пометка справа (12 px), офлайн-строка приглушена целиком
/// (прототип У5 5.3: `.mem.dim { opacity: .45 }`).
fn member_row(ui: &mut egui::Ui, member: &Member, in_room: bool) {
    ui.horizontal(|ui| {
        if !in_room {
            ui.set_opacity(OFFLINE_OPACITY);
        }
        ui.set_min_height(ROSTER_ROW);
        crate::ui::widgets::avatar(ui, &member.display_name, &member.id, ROSTER_AVATAR);
        // Промежуток аватар—имя 12 px с межвиджетными 8 (прототип: `gap: 12px`).
        ui.add_space(4.0);
        ui.label(egui::RichText::new(&member.display_name).size(15.0));
        if in_room {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Пометка не упирается в край списка — как содержимое строк прототипа
                // (`padding: 0 10px`).
                ui.add_space(crate::ui::widgets::ROW_INSET);
                ui.label(
                    egui::RichText::new(IN_ROOM_MARK)
                        .size(12.0)
                        .color(crate::ui::theme::GREEN),
                );
            });
        }
    });
}

/// Строка под именем комнаты: сколько людей и кто показывает экран (7.1) — или P1.
fn people_line(ui: &mut egui::Ui, state: &Lobby) {
    let count = state.present.len();
    ui.horizontal(|ui| {
        // Части строки рисуются вплотную: запятая и показ экрана продолжают счёт.
        ui.spacing_mut().item_spacing.x = 0.0;
        let secondary = egui::RichText::new(count_line(count))
            .small()
            .color(crate::ui::theme::TEXT_SECONDARY);
        match state.present.iter().find(|member| member.screen_on) {
            Some(sharer) => {
                ui.label(secondary);
                ui.label(
                    egui::RichText::new(", ")
                        .small()
                        .color(crate::ui::theme::TEXT_SECONDARY),
                );
                ui.label(
                    egui::RichText::new(format!("{} показывает экран", sharer.name))
                        .small()
                        .color(crate::ui::theme::BLUE),
                );
            }
            None => {
                ui.label(secondary);
            }
        }
    });
}

/// Счёт людей в комнате; комната без людей — «В комнате пока никого нет» (P1).
fn count_line(count: usize) -> String {
    if count == 0 {
        NO_ONE.to_string()
    } else {
        format!(
            "В комнате {} {}",
            count,
            crate::ui::widgets::plural(count, "человек", "человека", "человек")
        )
    }
}

/// Ряд устройств под кнопкой (7.3): микрофон (решение 6), «Выход» и индикатор уровня.
fn device_row(ui: &mut egui::Ui, state: &mut Lobby, actions: &mut Vec<LobbyAction>) {
    // Устройства — из кэша `LobbyAudio` (фоновый запрос, не UI-поток: инцидент
    // 2026-11-27); уровень живёт только с трактом, в тестах (`audio: None`) его нет.
    if let Some(audio) = state.audio.as_mut() {
        audio.poll_devices();
        audio.request_devices();
    }
    let (microphones, outputs) = state
        .audio
        .as_ref()
        .map_or_else(|| (Vec::new(), Vec::new()), |audio| audio.devices().clone());
    let devices_pending = state.audio.as_ref().is_some_and(LobbyAudio::devices_pending);
    let output_error = state
        .audio
        .as_ref()
        .and_then(|audio| audio.output_error().map(str::to_string));
    let level = state.audio.as_mut().map_or(0.0, LobbyAudio::poll_level);
    let microphone_on = state.audio.as_ref().is_some_and(LobbyAudio::microphone_on);
    // Отметка в селектах: явный выбор, а где его нет — системное устройство по умолчанию,
    // с которым де-факто работает звук.
    let choice = state.audio.as_ref().map_or((None, None), LobbyAudio::effective_choice);

    ui.horizontal(|ui| {
        // Микрофон сохранён выключенным (решение 6): вместо селекта — строка-признак.
        if microphone_on {
            device_select(
                ui,
                "Микрофон",
                &microphones,
                choice.0.as_deref(),
                devices_pending,
                &mut |id| LobbyAction::SelectMicrophone(Some(id.to_owned())),
                actions,
            );
        } else {
            ui.label(
                egui::RichText::new(super::MICROPHONE_OFF)
                    .small()
                    .color(crate::ui::theme::TEXT_TERTIARY),
            );
        }
        device_select(
            ui,
            "Выход",
            &outputs,
            choice.1.as_deref(),
            devices_pending,
            &mut |id| LobbyAction::SelectOutput(Some(id.to_owned())),
            actions,
        );
        // Ширина шкалы по прототипу: узкая полоска рядом с селектами. Без живого микрофона
        // шкалы нет: пустая полоска читается как элемент вёрстки, а не индикатор.
        if microphone_on {
            ui.scope(|ui| {
                ui.set_max_width(140.0);
                crate::ui::widgets::level_bar(ui, level, microphone_on);
            });
        }
    });
    // Не переключившееся устройство вывода — строкой под селектами, пока не сменилось.
    if let Some(error) = output_error {
        ui.label(
            egui::RichText::new(format!("{OUTPUT_SWITCH_FAILED}: {error}"))
                .small()
                .color(crate::ui::theme::TEXT_TERTIARY),
        );
    }
}

/// Селект устройства — поповер со списком и галочкой у выбранного (спека 10: не `ComboBox`).
/// Пустой список — не пустой прямоугольник: показывается причина (`devices_pending` —
/// списки ещё собираются фоновым запросом).
fn device_select(
    ui: &mut egui::Ui,
    caption: &str,
    devices: &[crate::session::Device],
    chosen: Option<&str>,
    devices_pending: bool,
    action: &mut dyn FnMut(&str) -> LobbyAction,
    actions: &mut Vec<LobbyAction>,
) {
    let button = crate::ui::widgets::button(ui, caption);
    egui::Popup::from_toggle_button_response(&button).show(|ui| {
        ui.set_min_width(200.0);
        if devices.is_empty() {
            ui.label(
                egui::RichText::new(if devices_pending {
                    DEVICES_PENDING
                } else {
                    DEVICES_MISSING
                })
                .small()
                .color(crate::ui::theme::TEXT_TERTIARY),
            );
            return;
        }
        for device in devices {
            ui.horizontal(|ui| {
                let selected = chosen == Some(device.id.as_str());
                let item = ui.selectable_label(selected, &device.name);
                // Галочка у выбранного рисуется фигурами: глиф «✓» не гарантирован в гарнитуре.
                if selected {
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
                    crate::ui::widgets::check_mark(ui.painter(), rect.center(), crate::ui::theme::IVORY);
                }
                if item.clicked() {
                    actions.push(action(&device.id));
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::session::JoinError;

    fn anna() -> RoomMember {
        RoomMember {
            identity: "a".into(),
            name: "Анна".into(),
            microphone_on: true,
            screen_on: true,
        }
    }

    /// Лобби для тестов: без тракта (`audio: None`) — уровень 0, селекты пусты.
    /// Строка пользователя сайдбара рисуется по учётной записи — фикстура Димы
    /// передаётся в `show` вместе с состоянием.
    fn lobby(present: Vec<RoomMember>, microphone_on: bool) -> Lobby {
        let _ = microphone_on; // в тестах тракта нет; живое лобби строит App через LobbyAudio::start
        Lobby {
            server_name: "Штаб".into(),
            room: RoomInfo {
                id: "default".into(),
                name: "Default".into(),
            },
            members: Vec::new(),
            present,
            poll: Poll::start(Instant::now()),
            joining: false,
            join_error: None,
            audio: None,
            chrome: shell::Chrome::default(),
            exit_notice: None,
        }
    }

    /// Учётная запись пользователя: как в тестах окна (`testkit::account`).
    fn account() -> Account {
        Account {
            id: "me-id".into(),
            username: "dima".into(),
            display_name: "Дима".into(),
            is_admin: false,
        }
    }

    /// Нарисованные тексты кадра с их положением.
    type Texts = Vec<(String, egui::Pos2)>;

    /// Рисует окно 1280×800 и возвращает действия и тексты кадра. Первым кадром панели и
    /// поповеры узнают свои размеры; смотрим второй.
    fn show_offscreen(ctx: &egui::Context, state: &mut Lobby) -> (Vec<LobbyAction>, Texts) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))),
            ..Default::default()
        };
        ctx.run_ui(input.clone(), |ui| {
            let _ = show(ui, ctx, state, &account());
        })
        .drop_without_applying_deltas();
        let mut actions = Vec::new();
        let mut output = ctx.run_ui(input, |ui| actions = show(ui, ctx, state, &account()));
        let shapes = std::mem::take(&mut output.shapes);
        output.drop_without_applying_deltas();
        let texts = shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) => Some((text.galley.text().to_string(), text.pos)),
                _ => None,
            })
            .collect();
        (actions, texts)
    }

    #[test]
    fn poll_runs_every_five_seconds_until_stopped() {
        let now = Instant::now();
        let mut poll = Poll::start(now);
        assert!(poll.due(now), "первый опрос — сразу");
        assert!(!poll.due(now + Duration::from_secs(4)), "пауза 5 секунд");
        assert!(poll.due(now + Duration::from_secs(5)));
        poll.stop();
        assert!(!poll.due(now + Duration::from_secs(100)), "после выхода опрос не идёт");
        assert!(poll.stopped());
    }

    #[test]
    fn lobby_names_the_room_and_its_people() {
        let ctx = egui::Context::default();
        let mut state = lobby(vec![anna()], true);
        let (_, texts) = show_offscreen(&ctx, &mut state);
        let text = |s: &str| texts.iter().any(|(t, _)| t == s);
        assert!(text("Default"));
        assert!(text("В комнате 1 человек"));
        assert!(text("Анна показывает экран"));
        assert!(text("Присоединиться"));
    }

    #[test]
    fn empty_lobby_says_no_one_is_there() {
        let ctx = egui::Context::default();
        let mut state = lobby(vec![], true);
        let (_, texts) = show_offscreen(&ctx, &mut state);
        assert!(texts.iter().any(|(t, _)| t == "В комнате пока никого нет"));
    }

    #[test]
    fn plural_counts_are_spec_russian() {
        let ctx = egui::Context::default();
        for (n, line) in [(2, "В комнате 2 человека"), (5, "В комнате 5 человек")] {
            let people: Vec<_> = (0..n)
                .map(|i| RoomMember {
                    identity: format!("i{i}"),
                    name: format!("У{i}"),
                    microphone_on: true,
                    screen_on: false,
                })
                .collect();
            let mut state = lobby(people, true);
            let (_, texts) = show_offscreen(&ctx, &mut state);
            assert!(texts.iter().any(|(t, _)| t == line), "{line} не показано");
        }
    }

    #[test]
    fn saved_off_microphone_is_named_and_the_level_is_dead() {
        let ctx = egui::Context::default();
        let mut state = lobby(vec![anna()], false);
        let (_, texts) = show_offscreen(&ctx, &mut state);
        assert!(texts.iter().any(|(t, _)| t == "Микрофон выключен"));
        assert!(!texts.iter().any(|(t, _)| t == "Микрофон"), "селекта микрофона нет");
    }

    #[test]
    fn join_failure_lands_under_the_button() {
        let ctx = egui::Context::default();
        let mut state = lobby(vec![], true);
        state.join_error = Some(JoinError::Handshake("тик".into()));
        let (_, texts) = show_offscreen(&ctx, &mut state);
        assert!(texts.iter().any(|(t, _)| t == "Не удалось войти в комнату: тик"));
        assert!(texts.iter().any(|(t, _)| t == "Повторить"));
    }

    /// Низ сайдбара лобби — строка пользователя по учётной записи окна (Р14):
    /// «Имя · @логин» и под ней строка статуса (У5 5.4, ревью У6 I5): в лобби
    /// пользователь не в комнате.
    #[test]
    fn user_line_draws_the_account_in_the_sidebar() {
        // Сама строка и поповер проверены в `shell`; здесь — что лобби её рисует.
        let ctx = egui::Context::default();
        let mut state = lobby(vec![], true);
        let (_, texts) = show_offscreen(&ctx, &mut state);
        assert!(
            texts.iter().any(|(t, _)| t == "Дима · @dima"),
            "строка пользователя в сайдбаре — из `Account`"
        );
        assert!(
            texts.iter().any(|(t, _)| t == "Вы не в комнате"),
            "строка статуса под именем (У5 5.4): в лобби пользователь не в комнате"
        );
    }

    #[test]
    fn exit_notice_lands_under_the_button() {
        let ctx = egui::Context::default();
        let mut state = lobby(vec![], true);
        state.exit_notice = Some("Запись остановлена с ошибкой: тик".to_string());
        let (_, texts) = show_offscreen(&ctx, &mut state);
        let button = texts
            .iter()
            .find(|(t, _)| t == "Присоединиться")
            .map(|(_, pos)| *pos)
            .expect("кнопка нарисована");
        let notice = texts
            .iter()
            .find(|(t, _)| t == "Запись остановлена с ошибкой: тик")
            .map(|(_, pos)| *pos)
            .expect("сообщение нарисовано");
        assert!(
            notice.y > button.y,
            "сообщение под кнопкой: {notice:?} против {button:?}"
        );
    }

    #[test]
    fn sidebar_names_the_server_and_the_room() {
        let ctx = egui::Context::default();
        let mut state = lobby(vec![anna()], true);
        let (_, texts) = show_offscreen(&ctx, &mut state);
        let text = |s: &str| texts.iter().any(|(t, _)| t == s);
        assert!(text("Штаб"), "имя сервера в шапке сайдбара");
        assert!(text("Комнаты"));
        assert!(text("Анна"), "кто в комнате — под строкой комнаты");
    }

    /// Клик по кнопке с подписью: кадр поиска прямоугольника, нажатие и отпускание.
    fn click_by_label(ctx: &egui::Context, state: &mut Lobby, label: &str) -> Vec<LobbyAction> {
        for _ in 0..2 {
            let _ = show_offscreen(ctx, state);
        }
        let (_, texts) = show_offscreen(ctx, state);
        let target = texts
            .iter()
            .find(|(t, _)| t == label)
            .map_or_else(|| panic!("«{label}» не нарисован"), |(_, pos)| *pos);
        let press = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        let mut actions = Vec::new();
        for event in [press(target, true), press(target, false)] {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))),
                events: vec![event],
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| actions = show(ui, ctx, state, &account()));
            let shapes = std::mem::take(&mut output.shapes);
            output.drop_without_applying_deltas();
            let _ = shapes;
        }
        actions
    }

    #[test]
    fn empty_output_select_names_the_reason_instead_of_an_empty_rectangle() {
        let ctx = egui::Context::default();
        let mut state = lobby(vec![], true);
        click_by_label(&ctx, &mut state, "Выход");
        let (_, texts) = show_offscreen(&ctx, &mut state);
        // Устройств нет, запрос в тестах не ходит: причина — «не найдены», а не пустой поповер.
        assert!(
            texts.iter().any(|(t, _)| t == DEVICES_MISSING),
            "плейсхолдер пустого списка нарисован"
        );
    }

    // --- состав сервера (Р11, задача 4 плана У6) ---

    /// Член состава сервера: `id` — постоянный идентификатор учётки (Р18), он же
    /// identity присутствующих в опросе.
    fn member(id: &str, name: &str) -> Member {
        Member {
            id: id.into(),
            username: id.into(),
            display_name: name.into(),
            is_admin: false,
        }
    }

    /// Присутствующий в комнате с identity-образцом.
    fn in_room(identity: &str, name: &str) -> RoomMember {
        RoomMember {
            identity: identity.into(),
            name: name.into(),
            microphone_on: true,
            screen_on: false,
        }
    }

    /// Лобби с составом и присутствующими: аудио-тракта нет (см. `lobby`).
    fn roster_lobby(members: Vec<Member>, present: Vec<RoomMember>) -> Lobby {
        let mut state = lobby(present, true);
        state.members = members;
        state
    }

    /// Тексты кадра с цветом первой строки глифов: цвет метки живёт в вершинах галлеи.
    type ColoredTexts = Vec<(String, egui::Pos2, egui::Color32)>;

    /// Залитые круги кадра: заливка и радиус — по ним читаются диски аватаров состава.
    type Disks = Vec<(egui::Color32, f32)>;

    /// Рисует окно 1280×800 и возвращает действия, тексты с цветами и залитые круги.
    fn show_offscreen_detailed(ctx: &egui::Context, state: &mut Lobby) -> (Vec<LobbyAction>, ColoredTexts, Disks) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))),
            ..Default::default()
        };
        ctx.run_ui(input.clone(), |ui| {
            let _ = show(ui, ctx, state, &account());
        })
        .drop_without_applying_deltas();
        let mut actions = Vec::new();
        let mut output = ctx.run_ui(input, |ui| actions = show(ui, ctx, state, &account()));
        let shapes = std::mem::take(&mut output.shapes);
        output.drop_without_applying_deltas();
        let mut texts = ColoredTexts::new();
        let mut disks = Disks::new();
        for clipped in &shapes {
            match &clipped.shape {
                egui::Shape::Text(text) => {
                    // Цвет — своя заливка фигуры, иначе первая вершина глифов строки.
                    let color = text.override_text_color.or_else(|| {
                        text.galley.rows.iter().find_map(|row| {
                            row.visuals
                                .mesh
                                .vertices
                                .get(row.visuals.glyph_vertex_range.clone())
                                .and_then(|glyphs| glyphs.first())
                                .map(|vertex| vertex.color)
                        })
                    });
                    if let Some(color) = color {
                        texts.push((text.galley.text().to_string(), text.pos, color));
                    }
                }
                egui::Shape::Circle(circle) => {
                    // Заливки нет — круг контурный (кольца, точки): тестам состава
                    // нужны только залитые диски аватаров.
                    if circle.fill != egui::Color32::TRANSPARENT {
                        disks.push((circle.fill, circle.radius));
                    }
                }
                _ => {}
            }
        }
        (actions, texts, disks)
    }

    #[test]
    fn roster_lists_all_members_alphabetically() {
        let ctx = egui::Context::default();
        let mut state = roster_lobby(
            vec![member("b", "Борис"), member("a", "анна"), member("v", "Вера")],
            Vec::new(),
        );
        let (_, texts, _) = show_offscreen_detailed(&ctx, &mut state);
        // Порядок по отображаемому имени без учёта регистра (Р15): анна, Борис, Вера —
        // порядок байтов поставил бы «анна» после заглавных.
        let rows: Vec<(&str, f32)> = ["анна", "Борис", "Вера"]
            .into_iter()
            .map(|name| {
                let y = texts
                    .iter()
                    .find(|(text, _, _)| text == name)
                    .map_or_else(|| panic!("«{name}» не нарисован"), |(_, pos, _)| pos.y);
                (name, y)
            })
            .collect();
        assert!(
            rows[0].1 < rows[1].1 && rows[1].1 < rows[2].1,
            "состав по алфавиту без учёта регистра: {rows:?}"
        );
    }

    #[test]
    fn roster_marks_members_in_room() {
        let ctx = egui::Context::default();
        let mut state = roster_lobby(
            vec![member("a", "Анна"), member("b", "Борис")],
            vec![in_room("a", "Анна")],
        );
        let (_, texts, _) = show_offscreen_detailed(&ctx, &mut state);
        let marks: Vec<_> = texts.iter().filter(|(text, _, _)| text == IN_ROOM_MARK).collect();
        assert_eq!(marks.len(), 1, "пометка одна — у Анны, офлайн-строки её не имеют");
        // «Анна» в кадре дважды: сайдбар (кто в комнате) и состав; ищем строку состава —
        // правее сайдбара.
        let roster_y = texts
            .iter()
            .filter(|(text, pos, _)| text == "Анна" && pos.x > shell::SIDEBAR_WIDTH)
            .map(|(_, pos, _)| pos.y)
            .next()
            .expect("Анна в составе нарисована");
        assert!(
            (marks[0].1.y - roster_y).abs() < ROSTER_ROW,
            "пометка в строке состава Анны: {} против {roster_y}",
            marks[0].1.y
        );
        assert_eq!(marks[0].2, crate::ui::theme::GREEN, "пометка зелёная");
    }

    #[test]
    fn offline_members_are_dimmed() {
        let ctx = egui::Context::default();
        let mut state = roster_lobby(
            vec![member("a", "Анна"), member("b", "Борис")],
            vec![in_room("a", "Анна")],
        );
        let (_, _, disks) = show_offscreen_detailed(&ctx, &mut state);
        // Диски аватаров состава 40 px — радиус 20; других кругов такого радиуса в
        // кадре нет: аватарная полка заменена составом (Р7).
        let roster: Vec<_> = disks
            .into_iter()
            .filter(|(_, radius)| *radius == ROSTER_AVATAR / 2.0)
            .collect();
        assert_eq!(roster.len(), 2, "аватар у каждой строки состава: {roster:?}");
        assert!(
            roster.contains(&(crate::ui::widgets::avatar_color("a"), ROSTER_AVATAR / 2.0)),
            "Анна в комнате — полная насыщенность"
        );
        assert!(
            roster.contains(&(
                crate::ui::widgets::avatar_color("b").gamma_multiply(OFFLINE_OPACITY),
                ROSTER_AVATAR / 2.0,
            )),
            "Борис офлайн — приглушён"
        );
    }

    #[test]
    fn roster_avatar_color_uses_member_id() {
        // Фикстура: по постоянному идентификатору и по имени цвета разные — иначе
        // тест ничего не ловит.
        assert_ne!(
            crate::ui::widgets::avatar_color("me-id"),
            crate::ui::widgets::avatar_color("Дима"),
            "фикстура: цвет по id отличается от цвета по имени"
        );
        let ctx = egui::Context::default();
        // Член состава в комнате: строка с полной насыщенностью — тест про источник
        // цвета диска, приглушение офлайна проверяет `offline_members_are_dimmed`.
        let mut state = roster_lobby(vec![member("me-id", "Дима")], vec![in_room("me-id", "Дима")]);
        let (_, _, disks) = show_offscreen_detailed(&ctx, &mut state);
        assert!(
            disks.contains(&(crate::ui::widgets::avatar_color("me-id"), ROSTER_AVATAR / 2.0)),
            "диск строки состава — по постоянному идентификатору (Р18)"
        );
    }

    #[test]
    fn empty_roster_header_uses_plural() {
        let ctx = egui::Context::default();
        // В комнате никого (Р8): заголовок считает постоянный состав, склонение —
        // существующий помощник.
        for (count, header) in [
            (1usize, "Состав · 1 человек"),
            (2, "Состав · 2 человека"),
            (5, "Состав · 5 человек"),
        ] {
            let members: Vec<Member> = (0..count).map(|i| member(&format!("u{i}"), &format!("У{i}"))).collect();
            let mut state = roster_lobby(members, Vec::new());
            let (_, texts, _) = show_offscreen_detailed(&ctx, &mut state);
            assert!(
                texts.iter().any(|(text, _, _)| text == header),
                "заголовок состава «{header}» не нарисован"
            );
        }
    }
}
