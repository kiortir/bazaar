//! Настройки локального модуля. Загрузка и первая проба требуют явного действия.
use crate::{
    api::devices::jobs::Step,
    recognition::Progress,
    recognition::catalog::install::{Action, Choice, Failure, Inventory, Monitor},
    ui::{theme, widgets},
};
use kiotalk_asr::protocol::{Backend, Language, Model};
mod direct;
mod history;
pub(crate) mod local;
pub(crate) use direct::{Direct, Job, Source};
#[cfg(test)]
mod tests;
pub(crate) use history::History;
use std::{sync::atomic::Ordering, time::Duration};

const TITLE: &str = "Распознавание речи";
const LOCAL: &str = "Модуль работает на этом компьютере. Установка не включает автоматическую обработку.";
const PROCESS: &str = "Расшифровать следующую запись";
const PROCESS_NOTE: &str =
    "Будет обработана одна ваша запись из очереди. Зашифрованный текст получат участники встречи.";
const EMPTY: &str = "Модуль не установлен";
const LOADING: &str = "Проверяем настройки и каталог…";
const CHECKING: &str = "Проверяем целостность файлов…";
const TESTING: &str = "Проверяем устройство на встроенной фразе…";
const CANCELLING: &str = "Отменяем операцию…";
const TEST: &str = "Проверить";
const BACK: &str = "Назад";
const CANCEL: &str = "Отмена";
const REMOVE: &str = "Удалить";
const REMOVE_NOTE: &str = "Будут удалены текущая и предыдущая версии модуля. Записи и расшифровки сохранятся.";
const REMOVE_DATA: &str = "Удалить также загруженные модели";
const CONFIRM: &str = "Подтвердить удаление";
const ROLLBACK: &str = "Вернуть предыдущую";
const REFRESH: &str = "Проверить обновления";
const FETCH: &str = "Загрузить каталог";
const INSTALL: &str = "Установить и проверить";
const CHANGE: &str = "Обновить и проверить";
const NO_MATCH: &str = "В каталоге нет совместимого комплекта для этого клиента.";
const AUTO: &str = "Определять язык";
const RUSSIAN: &str = "Русский";
const DEVICE: &str = "Номер устройства";
const DEVICE_HINT: &str =
    "Нумерация начинается с 0. После проверки появится имя устройства, которое использовал движок.";
fn model_label(model: Model) -> &'static str {
    match model {
        Model::Base => "Быстрое · base",
        Model::Small => "Сбалансированное · small",
        Model::LargeV3Turbo => "Максимальное · large-v3-turbo",
    }
}
const EXPIRED: &str = "Срок каталога истёк. Для установки загрузите новый каталог.";
const BLOCKED: &str = "Версия отозвана или недоступна. Установите другую версию.";
const RETRY: &str = "Повторить";
const CPU: &str = "Процессор";
const CUDA: &str = "CUDA";
const VULKAN: &str = "Vulkan";
const FREE: &str = "Свободно";
const PACKAGE: &str = "Версии, лицензии и требования";

fn reason(error: Failure) -> &'static str {
    match error {
        Failure::Network => "Связь прервалась. Повторите загрузку, чтобы продолжить.",
        Failure::Unpublished => "Каталог или пакет ещё не опубликован.",
        Failure::Source => "Источник или ответ сервера не прошёл проверку.",
        Failure::Signature => "Не удалось подтвердить подпись издателя.",
        Failure::Expired => EXPIRED,
        Failure::Corrupt => "Повреждены файлы модуля или каталог. Повторите установку.",
        Failure::Changed => "Каталог изменился или устарел. Проверьте обновления.",
        Failure::UnsafePath => "Обнаружен недопустимый путь или файловая ссылка.",
        Failure::Storage => {
            "Не удалось прочитать или сохранить файлы. Нужен локальный диск с поддержкой жёстких ссылок."
        }
        Failure::Busy => "Хранилище занято. Дождитесь завершения другой операции.",
        Failure::Cancelled => "Операция отменена.",
        Failure::Device => "Устройство недоступно. Выберите другой номер, драйвер или процессор.",
        Failure::Timeout => "Модуль не ответил вовремя. Попробуйте другой вариант обработки.",
        Failure::Memory => "Не хватает памяти для модели. Выберите base.",
        Failure::Probe => "Модуль не распознал контрольную фразу. Проверьте драйвер или выберите процессор.",
        Failure::NoSpace => "Не хватает места для безопасной установки с сохранением прежней версии.",
        Failure::Incompatible => "Версия модуля несовместима с клиентом или отозвана.",
        Failure::NotInstalled => EMPTY,
        Failure::InUse => "Модель используется. Дождитесь завершения задачи перед удалением.",
    }
}

fn name(backend: Backend) -> &'static str {
    match backend {
        Backend::Cpu => CPU,
        Backend::Cuda => CUDA,
        Backend::Vulkan => VULKAN,
    }
}

fn size(bytes: u64) -> String {
    if bytes == 0 {
        return "0 МБ".to_owned();
    }
    format!("{} МБ", bytes.div_ceil(1_000_000))
}

pub(crate) enum Command {
    Local(local::Action),
    Queue,
    Browse(Option<kiotalk_publication::Recent>),
    Process(Job),
    Direct,
    Request(Action),
    Cancel,
    Close,
}

pub(crate) struct Panel {
    pub(crate) local: Option<local::State>,
    pub(crate) direct: Option<Direct>,
    pub(crate) servers: Vec<crate::api::ServerBrief>,
    pub(crate) history: History,
    pub(crate) work: Option<Step>,
    pub(crate) enabled: bool,
    view: Option<Inventory>,
    choice: Choice,
    error: Option<Failure>,
    confirm: bool,
    models: bool,
    message: Option<&'static str>,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            local: None,
            direct: None,
            servers: Vec::new(),
            history: History::Off,
            work: None,
            enabled: false,
            view: None,
            choice: Choice {
                backend: Backend::Cpu,
                model: Model::Base,
                language: Language::Ru,
                device: 0,
            },
            error: None,
            confirm: false,
            models: false,
            message: None,
        }
    }
}

impl Panel {
    fn running(&self) -> bool {
        self.local.as_ref().is_some_and(local::State::busy)
            || matches!(
                self.work,
                Some(
                    Step::Searching
                        | Step::Waiting
                        | Step::Sending
                        | Step::Receiving { .. }
                        | Step::Preparing
                        | Step::Running(_)
                        | Step::Publishing
                )
            )
    }

    pub(crate) fn receive(&mut self, result: Result<Inventory, Failure>) {
        self.error = None;
        self.confirm = false;
        self.models = false;
        match result {
            Ok(info) => {
                if let Some((choice, _)) = &info.current {
                    self.choice = *choice;
                } else if let Some(option) = info
                    .choices
                    .iter()
                    .find(|p| p.backend == info.recommended())
                    .or_else(|| info.choices.first())
                {
                    self.choice.backend = option.backend;
                    self.choice.model = option.model;
                    self.choice.device = 0;
                }
                self.view = Some(info);
            }
            Err(e) => {
                self.error = Some(e);
                self.message = None;
            }
        }
    }

    fn confirm_removal(&mut self, ui: &mut egui::Ui) -> Option<Command> {
        ui.label(REMOVE_NOTE);
        ui.checkbox(&mut self.models, REMOVE_DATA);
        ui.horizontal_wrapped(|ui| {
            if widgets::button(ui, CANCEL).clicked() {
                self.confirm = false;
                self.models = false;
            }
            widgets::button(ui, CONFIRM)
                .clicked()
                .then_some(Command::Request(Action::Remove { models: self.models }))
        })
        .inner
    }

    fn content(&mut self, ui: &mut egui::Ui) -> Option<Command> {
        if let Some(error) = self.error {
            ui.colored_label(theme::RED_TEXT, reason(error));
        }
        if let Some(message) = self.message {
            ui.label(message);
        }
        let Some(info) = &self.view else {
            return widgets::button(ui, RETRY)
                .clicked()
                .then_some(Command::Request(Action::Inspect));
        };
        if self.confirm {
            return self.confirm_removal(ui);
        }
        if let Some((choice, device)) = &info.current {
            ui.strong(format!(
                "{} · {} · {}",
                name(choice.backend),
                device,
                model_label(choice.model)
            ));
            if info.blocked {
                ui.colored_label(theme::RED_TEXT, BLOCKED);
            }
        } else {
            ui.strong(EMPTY);
        }
        if let Some(cmd) = ui
            .horizontal_wrapped(|ui| {
                if info.current.is_some() && !info.blocked && widgets::button(ui, TEST).clicked() {
                    return Some(Action::Test);
                }
                if let Some(target) = &info.rollback
                    && widgets::button(ui, ROLLBACK).on_hover_text(target).clicked()
                {
                    return Some(Action::Rollback);
                }
                if (info.current.is_some() || info.cached) && widgets::button(ui, REMOVE).clicked() {
                    self.confirm = true;
                }
                None
            })
            .inner
        {
            return Some(Command::Request(cmd));
        }
        if self.enabled && info.current.is_some() && !info.blocked && process_button(ui, self.work) {
            self.message = None;
            return Some(Command::Process(Job::Local));
        }
        ui.separator();
        if widgets::button(ui, "Открыть папку с записью…").clicked() {
            return Some(Command::Local(local::Action::Pick));
        }
        ui.label(format!("{FREE} · {}", size(info.free)));
        if widgets::button(ui, if info.latest.is_some() { REFRESH } else { FETCH }).clicked() {
            return Some(Command::Request(Action::Refresh));
        }
        let checkpoint = info.latest.as_ref()?;
        if info.expired {
            ui.label(EXPIRED);
            return None;
        }
        if info.choices.is_empty() {
            ui.label(NO_MATCH);
            return None;
        }
        choose(ui, &mut self.choice, info);
        let Some(option) = info
            .choices
            .iter()
            .find(|o| o.backend == self.choice.backend && o.model == self.choice.model)
        else {
            ui.label(NO_MATCH);
            return None;
        };
        ui.label(format!(
            "Загрузить {} · После установки {} · Нужно свободно {}",
            size(option.bytes),
            size(option.installed),
            size(option.required)
        ));
        ui.collapsing(PACKAGE, |ui| {
            ui.label(&option.version);
            ui.label(&option.details);
        });
        let enough = option.required <= info.free;
        if !enough {
            ui.colored_label(theme::RED_TEXT, reason(Failure::NoSpace));
        }
        let label = if info.current.is_some() { CHANGE } else { INSTALL };
        widgets::primary_button_on(ui, label, enough)
            .clicked()
            .then(|| Command::Request(Action::Install(self.choice, checkpoint.clone())))
    }

    pub(crate) fn show(&mut self, ui: &mut egui::Ui, monitor: Option<&Monitor>, queue: bool) -> Option<Command> {
        let modal = egui::Modal::new(egui::Id::unique("recognition-dialog")).show(ui.ctx(), |ui| {
            ui.set_width((ui.ctx().content_rect().width() - 56.0).clamp(240.0, 510.0));
            ui.heading(TITLE);
            ui.label(LOCAL);
            ui.separator();
            if let Some(monitor) = monitor {
                return progress(ui, monitor);
            }
            if let Some(local) = &self.local {
                return local.show(ui);
            }
            if let Some(step) = self.work
                && self.running()
            {
                ui.ctx().request_repaint_after(Duration::from_millis(200));
                ui.label(job_status(step));
                return widgets::button(ui, CANCEL).clicked().then_some(Command::Cancel);
            }
            if self.history.open() {
                return self.history.show(ui);
            }
            if self.direct.is_some() {
                return self.show_direct(ui);
            }
            if queue && !self.confirm && widgets::button(ui, "Автоматическая обработка и очередь").clicked()
            {
                return Some(Command::Queue);
            }
            if self.enabled && !self.confirm && !self.servers.is_empty() && widgets::button(ui, direct::TITLE).clicked()
            {
                return Some(Command::Direct);
            }
            if matches!(self.history, History::Idle) && !self.confirm && widgets::button(ui, history::TITLE).clicked() {
                return Some(Command::Browse(None));
            }
            let result = egui::ScrollArea::vertical()
                .max_height((ui.ctx().content_rect().height() - 220.0).clamp(90.0, 345.0))
                .show(ui, |ui| self.content(ui))
                .inner;
            ui.separator();
            if widgets::button(ui, BACK).clicked() {
                return Some(Command::Close);
            }
            result
        });
        if modal.should_close() {
            return Some(if monitor.is_some() || self.running() {
                Command::Cancel
            } else {
                Command::Close
            });
        }
        if let Some(Command::Request(action)) = &modal.inner {
            self.work = None;
            self.message = match action {
                Action::Test => Some("Контрольная фраза распознана."),
                Action::Install(..) => Some("Модуль проверен и готов к работе."),
                Action::Rollback => Some("Предыдущая версия проверена и восстановлена."),
                Action::Remove { .. } => {
                    Some("Модуль отключён. Файлы выполняющихся задач освободятся после их завершения.")
                }
                _ => None,
            };
        }
        modal.inner
    }
}

fn process_button(ui: &mut egui::Ui, work: Option<Step>) -> bool {
    ui.separator();
    ui.small(PROCESS_NOTE);
    if let Some(step) = work {
        ui.label(job_status(step));
    }
    widgets::button(ui, PROCESS).clicked()
}

pub(crate) fn job_status(step: Step) -> String {
    match step {
        Step::Searching => "Проверяем очередь…",
        Step::Waiting => "Ждём, когда другой компьютер возьмёт запись. Оставьте окно открытым.",
        Step::Sending => "Передаём дорожки напрямую исполнителю…",
        Step::Receiving { saved, total } => {
            return format!("Получаем дорожки с компьютера автора · {saved} из {total} байт");
        }
        Step::Sent => "Исполнитель подтвердил получение записи. Можно закрыть окно.",
        Step::NoDirect => "Прямая связь не установлена. Можно попробовать другой компьютер.",
        Step::Space => "Для получения записи не хватает свободного места.",
        Step::UpdateModule => "Для приёма дорожек обновите модуль распознавания.",
        Step::Preparing => "Проверяем запись и готовим дорожки…",
        Step::Running(Progress::Starting) => "Загружаем модель…",
        Step::Running(Progress::Restarting) => "Повторно запускаем модуль…",
        Step::Running(Progress::Assembling) => "Собираем расшифровку…",
        Step::Running(Progress::Track {
            completed,
            total,
            processed_ms,
        }) => {
            return format!(
                "Дорожка {} из {total} · обработано {} с",
                completed + 1,
                processed_ms / 1000
            );
        }
        Step::Publishing => "Проверяем получателей и отправляем зашифрованный текст…",
        Step::Done => "Расшифровка сохранена. Служба подтвердила получение.",
        Step::Empty => "Готовых записей пока нет. Если запись только закончилась, повторите позже.",
        Step::Failed => "Не удалось обработать запись. Проверьте модуль и доступность исходных файлов.",
        Step::Cancelled => "Обработка остановлена.",
        Step::Unavailable => "Служба недоступна. Повторите после восстановления связи.",
        Step::MissingModule => "Проверьте установку модуля.",
    }
    .into()
}

fn choose(ui: &mut egui::Ui, choice: &mut Choice, info: &Inventory) {
    if !info.adapters.is_empty() {
        ui.label(info.adapters.join(" · "));
    }
    ui.label(format!("Рекомендуем попробовать {}", name(info.recommended())));
    ui.horizontal_wrapped(|ui| {
        for kind in [Backend::Cpu, Backend::Cuda, Backend::Vulkan] {
            if info.choices.iter().any(|p| p.backend == kind)
                && ui.selectable_value(&mut choice.backend, kind, name(kind)).changed()
            {
                choice.device = 0;
            }
        }
    });
    if choice.backend != Backend::Cpu {
        ui.horizontal(|ui| {
            ui.label(DEVICE);
            ui.add(egui::DragValue::new(&mut choice.device).range(0..=63));
        });
        ui.small(DEVICE_HINT);
    }
    ui.horizontal_wrapped(|ui| {
        for model in Model::ALL {
            if info
                .choices
                .iter()
                .any(|p| p.backend == choice.backend && p.model == model)
            {
                ui.selectable_value(&mut choice.model, model, model_label(model));
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(&mut choice.language, Language::Ru, RUSSIAN);
        ui.selectable_value(&mut choice.language, Language::Auto, AUTO);
    });
}

fn progress(ui: &mut egui::Ui, monitor: &Monitor) -> Option<Command> {
    ui.ctx().request_repaint_after(Duration::from_millis(150));
    let (stage, done, total) = monitor.progress();
    ui.spinner();
    if monitor.cancel.load(Ordering::Acquire) {
        ui.label(CANCELLING);
        return None;
    }
    match stage {
        1 => ui.label(format!("Подготовлено {} из {}", size(done), size(total))),
        2 => ui.label(CHECKING),
        3 => ui.label(TESTING),
        _ => ui.label(LOADING),
    };
    widgets::button(ui, CANCEL).clicked().then_some(Command::Cancel)
}
