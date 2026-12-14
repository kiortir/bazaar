//! Окно: желаемый вид по экрану, каркас кадра (`eframe::App`), закрытие с вопросом
//! о записи и системные папки.

use std::path::{Path, PathBuf};
use std::time::Instant;

use kiotalk_core::APP_NAME;

use crate::api::Account;
use crate::session::{SessionCommand, UiEvent};
use crate::ui::screens::leave_ask::{self, LeaveAskAction};
use crate::ui::screens::room::RoomAction;
use crate::ui::screens::room::dialogs::{self, ExitQuestion};
use crate::ui::screens::room::pickers;
use crate::ui::{theme, toasts, widgets};
use crate::update::{self, UpdateOffer, UpdateUi};

use super::{App, DesiredWindow, Screen, ServerView};

/// Тексты диалога обновления (§6).
const UPDATE_TITLE: &str = "Обновление";
const UPDATE_NOW: &str = "Обновить";
const UPDATE_LATER: &str = "Позже";
const UPDATING: &str = "Идёт обновление…";
const INSTALLED: &str = "Обновление установлено";
const RESTART_NOW: &str = "Перезапустить сейчас";

impl App {
    /// Пользователь закрыл окно. Возвращает `true`, когда закрытие надо отменить: идёт
    /// запись — окно спрашивает (6.5); после подтверждения — окно ждёт, пока комната закроет
    /// запись и отпустит.
    pub(crate) fn close_requested(&mut self) -> bool {
        if self.exit_by.is_some() {
            return true;
        }
        if self.recording_active() {
            self.question = Some(ExitQuestion::CloseWindow);
            return true;
        }
        // Встрече «Выйти» уходит сразу, не дожидаясь разборки окна: закрытие комнаты и
        // прощание с сервером идут параллельно с закрытием окна, и процесс завершается
        // без заметной паузы на уборке в `Drop`.
        self.send_command(SessionCommand::Leave);
        false
    }

    /// Желаемый вид окна по экрану (P5): вход и «Ваши серверы» — 760×600 и меньше не
    /// бывает, сервер — 1280×800 с минимумом 960×600.
    pub(crate) fn desired_window(&self) -> DesiredWindow {
        match &self.screen {
            Screen::Server(state) => DesiredWindow {
                title: format!("{} — {}", state.name, APP_NAME),
                size: (1280.0, 800.0),
                min: (960.0, 600.0),
            },
            _ => DesiredWindow {
                title: APP_NAME.to_string(),
                size: (760.0, 600.0),
                min: (760.0, 600.0),
            },
        }
    }

    /// Вид окна меняется только при смене экрана: команды каждый кадр не шлются.
    pub(crate) fn apply_window(&mut self, ctx: &egui::Context) {
        let desired = self.desired_window();
        if self.window.as_ref() == Some(&desired) {
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(desired.title.clone()));
        let (width, height) = desired.size;
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(width, height)));
        let (min_width, min_height) = desired.min;
        ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(egui::vec2(min_width, min_height)));
        self.window = Some(desired);
    }

    /// Учётная запись для серверного экрана (Р8): без входа сервер не открыть, поэтому
    /// `None` — нарушенный инвариант машины: в отладке паника, в release — запись в
    /// журнал, и экран просто не рисуется. Ассоциированная функция, а не метод: кадр
    /// держит `&mut self.screen`, и метод занял бы всё `self`. `pub(super)`: проверяет
    /// её тест окна.
    pub(super) fn server_account(account: Option<&Account>) -> Option<&Account> {
        debug_assert!(account.is_some(), "учётная запись не установлена для серверного экрана");
        if account.is_none() {
            log::warn!("учётная запись не установлена для серверного экрана");
        }
        account
    }

    /// «Обновить» (§6): скачивание и установка идут в блокирующем потоке (ureq), диалог
    /// переводится в «Идёт обновление…», исход придёт событием `UiEvent`.
    fn start_update_install(&mut self, offer: UpdateOffer) {
        let api_url = update::UPDATE_API_URL;
        let tx = self.tx.clone();
        self.update = UpdateUi::Installing(offer.clone());
        self.rt().spawn(async move {
            let result = tokio::task::spawn_blocking(move || update::download_and_install(api_url, &offer))
                .await
                .unwrap_or_else(|error| Err(update::UpdateError::Io(error.to_string())));
            match result {
                Ok(()) => {
                    let _ = tx.send(UiEvent::UpdateInstalled);
                }
                Err(error) => {
                    let _ = tx.send(UiEvent::UpdateFailed(format!(
                        "Не удалось установить обновление: {error:?}"
                    )));
                }
            }
        });
    }
}

/// Действие пользователя в диалоге обновления за этот кадр.
enum UpdateAction {
    /// «Обновить»: предложенную версию скачать и установить.
    Install(UpdateOffer),
    /// «Позже»: диалог закрывается.
    Later,
    /// «Перезапустить сейчас».
    Restart,
}

/// Рисует диалог обновления (§6) поверх экрана; `None` — решения в этом кадре нет.
/// Предложение — версия, заметки в прокрутке и кнопки; установка — надпись без кнопок;
/// установлено — предложение перезапуска. Idle здесь не бывает: диалог не рисуется.
#[must_use]
fn show_update_dialog(ctx: &egui::Context, state: &UpdateUi) -> Option<UpdateAction> {
    if matches!(state, UpdateUi::Idle) {
        return None;
    }
    let mut action = None;
    egui::Window::new(egui::RichText::new(UPDATE_TITLE).font(egui::FontId::new(18.0, theme::heavy_family())))
        .id(egui::Id::unique("update-dialog"))
        .resizable(false)
        .collapsible(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .show(ctx, |ui| {
            ui.set_min_width(460.0);
            match state {
                UpdateUi::Idle => {}
                UpdateUi::Offer(offer) => {
                    ui.label(egui::RichText::new(format!("Доступна версия {}", offer.version)));
                    ui.add_space(10.0);
                    if let Some(notes) = &offer.notes {
                        egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                            ui.label(notes);
                        });
                        ui.add_space(10.0);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::button(ui, UPDATE_NOW).clicked() {
                            action = Some(UpdateAction::Install(offer.clone()));
                        }
                        if widgets::button(ui, UPDATE_LATER).clicked() {
                            action = Some(UpdateAction::Later);
                        }
                    });
                }
                UpdateUi::Installing(_) => {
                    ui.label(egui::RichText::new(UPDATING));
                }
                UpdateUi::Installed => {
                    ui.label(egui::RichText::new(INSTALLED));
                    ui.add_space(10.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::button(ui, RESTART_NOW).clicked() {
                            action = Some(UpdateAction::Restart);
                        }
                    });
                }
            }
        });
    action
}

/// Системный выбор папки для записи: записи кладутся в её подпапку. По умолчанию — `Документы\Kiotalk`.
fn pick_recording_folder(frame: &eframe::Frame) -> Option<PathBuf> {
    let dialog = rfd::FileDialog::new().set_title("Куда сохранить запись");
    // Папки по умолчанию может ещё не быть: создаём, чтобы диалог открылся сразу в ней.
    let dialog = match default_recording_folder().filter(|folder| std::fs::create_dir_all(folder).is_ok()) {
        Some(folder) => dialog.set_directory(folder),
        None => dialog,
    };
    dialog.set_parent(frame).pick_folder()
}

/// `Документы\Kiotalk`.
fn default_recording_folder() -> Option<PathBuf> {
    dirs::document_dir().map(|documents| documents.join(kiotalk_core::RECORDINGS_DIR))
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump_events();
        self.poll_lobby();
        self.poll_audio();
        self.apply_window(ctx);
        // Встреча не отпустила за отведённое время: закрываемся, запись к этому моменту цела.
        if self.exit_by.is_some_and(|by| Instant::now() >= by) {
            self.exit_by = None;
            self.closing = true;
        }
        if self.closing {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if ctx.input(|i| i.viewport().close_requested()) && self.close_requested() {
            // Идёт запись: закрытие отменяется, и окно спрашивает пользователя.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        // Один клон контекста на кадр: экранам он нужен рядом с `&mut ui`.
        let ctx = ui.ctx().clone();
        let mut login_actions = Vec::new();
        let mut servers_actions = Vec::new();
        let mut lobby_actions = Vec::new();
        let mut room_actions = Vec::new();
        let mut profile_actions = Vec::new();
        match &mut self.screen {
            Screen::Login(state) => login_actions = crate::ui::screens::login::show(ui, state),
            Screen::Servers(state) => {
                // Строка пользователя внизу — по учётной записи; пока её нет
                // (молчаливая проверка запуска), строки нет (Р8).
                #[cfg(windows)]
                let history = self.devices.can_sync();
                #[cfg(not(windows))]
                let history = false;
                servers_actions =
                    crate::ui::screens::servers::show_with_history(ui, state, self.account.as_ref(), history);
            }
            Screen::Server(state) => {
                // Учётная запись есть всегда, пока открыт сервер: без входа сервер не
                // открыть (Р8); состояние без неё — ошибка машины, а не «нечего
                // рисовать» (`server_account`).
                if let Some(account) = Self::server_account(self.account.as_ref()) {
                    match &mut state.view {
                        ServerView::Lobby(lobby) => {
                            lobby_actions = crate::ui::screens::lobby::show(ui, &ctx, lobby, account);
                        }
                        ServerView::Room(view) => {
                            room_actions = crate::ui::screens::room::show(ui, &ctx, view, account);
                            // «Что показать» рисуется поверх комнаты; «Показывать» отдаёт источник.
                            if let Some(target) = pickers::show_what_to_show(&ctx, &mut view.picker) {
                                room_actions.push(RoomAction::StartScreenShare(target));
                            }
                        }
                    }
                }
            }
        }
        for action in login_actions {
            self.handle_login_action(action);
        }
        for action in servers_actions {
            self.handle_servers_action(action);
        }
        for action in lobby_actions {
            self.handle_lobby_action(action);
        }
        for action in room_actions {
            if let RoomAction::StartRecording = action {
                if let Some(parent) = pick_recording_folder(frame) {
                    #[cfg(windows)]
                    self.devices.freeze_policy();
                    self.send_command(SessionCommand::StartRecording { parent });
                }
            } else {
                self.handle_room_action(action);
            }
        }
        // Вопрос о выходе во время записи — поверх экрана (6.5).
        if let Some(question) = self.question
            && let Some(confirmed) = dialogs::show_exit_question(&ctx, question)
        {
            self.answer_exit(confirmed);
        }
        // «Покинуть сервер?» — поверх экрана сервера (У5 5.6), как вопрос о выходе.
        let mut leave_actions = Vec::new();
        if let Some(ask) = &self.leave_ask {
            leave_actions = leave_ask::show(ui, ask);
        }
        for action in leave_actions {
            self.answer_pending(matches!(action, LeaveAskAction::Confirm));
        }
        // Диалог «Профиль» — поверх любого экрана (Р15), как вопрос о выходе.
        #[cfg(windows)]
        let devices_open = self.show_meetings(ui, frame) || self.show_recognition(ui) || self.show_devices(ui);
        #[cfg(not(windows))]
        let devices_open = false;
        if !devices_open {
            if let Some(profile) = self.profile.as_mut() {
                profile_actions = crate::ui::screens::profile::show(ui, profile);
            }
        }
        for action in profile_actions {
            self.handle_profile_action(action);
        }
        // Диалог обновления (§6) — поверх экрана, под тостами; «Обновить» уходит
        // в блокирующий поток, «Перезапустить сейчас» заменяет процесс.
        match show_update_dialog(&ctx, &self.update) {
            Some(UpdateAction::Install(offer)) => self.start_update_install(offer),
            Some(UpdateAction::Later) => self.update = UpdateUi::Idle,
            Some(UpdateAction::Restart) => update::restart(),
            None => {}
        }
        // Тосты — последними: поверх всего нарисованного; в комнате — над панелью управления (6.4).
        let bottom = if self.in_room() {
            toasts::ABOVE_DOCK
        } else {
            toasts::MARGIN
        };
        for folder in self.toasts.show_at(ui, &ctx, bottom) {
            open_folder(&folder);
        }
    }
}

/// Открывает папку записи в Проводнике — кнопка «Перейти» у тоста (решение 23).
fn open_folder(folder: &Path) {
    let opened = if cfg!(windows) {
        std::process::Command::new("explorer").arg(folder).spawn()
    } else {
        std::process::Command::new("xdg-open").arg(folder).spawn()
    };
    if let Err(error) = opened {
        log::warn!("папка записи не открылась: {error}");
    }
}
