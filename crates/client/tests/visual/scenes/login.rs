//! Сцены экрана «Вход» (У5 5.1): первый запуск, проверка, отказы с «Повторить».
use crate::scenes::Scene;
use kiotalk_client::ui::screens::login::{self, Login, LoginStatus};

/// Один кадр экрана: тот же вызов `show`, что у машины состояний окна. Состояние
/// вынесено из замыкания: экран без внутреннего состояния между кадрами, но единый
/// стиль с остальными сценами дешевле в сопровождении.
fn draw_screen(ui: &mut egui::Ui, state: &mut Login) {
    let _ = login::show(ui, state);
}

/// «Вход» первого запуска: все поля пусты, адрес пуст (У6 Р7).
fn login_first_run_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut state = Login::default();
    Box::new(move |ui| draw_screen(ui, &mut state))
}

/// «Подключаемся…»: проверка идёт, «Войти» недоступна (У5 5.1).
fn login_checking_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut state = Login {
        service_url: "talk.example.com".into(),
        username: "dima".into(),
        password: "пароль".into(),
        status: LoginStatus::Checking,
        error: None,
    };
    Box::new(move |ui| draw_screen(ui, &mut state))
}

/// «Неверный логин или пароль»: строка состояния без «Повторить», поля на месте.
fn login_bad_credentials_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut state = Login {
        service_url: "talk.example.com".into(),
        username: "dima".into(),
        password: "пароль".into(),
        status: LoginStatus::Idle,
        error: Some(login::BAD_CREDENTIALS),
    };
    Box::new(move |ui| draw_screen(ui, &mut state))
}

/// «Сервер недоступен» с «Повторить»: единственный отказ с повтором (У5 5.1).
fn login_no_server_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut state = Login {
        service_url: "talk.example.com".into(),
        username: "dima".into(),
        password: "пароль".into(),
        status: LoginStatus::Idle,
        error: Some(login::NO_SERVER),
    };
    Box::new(move |ui| draw_screen(ui, &mut state))
}

pub fn inventory() -> Vec<Scene> {
    vec![
        Scene {
            name: "login_first_run",
            ui: login_first_run_ui,
            settle: crate::scenes::Settle::Run,
            allowed_overlaps: &[],
        },
        // Строка «Подключаемся…» рисуется со спиннером: он просит перерисовку каждый
        // кадр, поэтому кадр для снапшота — фиксированным числом шагов.
        Scene {
            name: "login_checking",
            ui: login_checking_ui,
            settle: crate::scenes::Settle::Steps(12),
            allowed_overlaps: &[],
        },
        Scene {
            name: "login_bad_credentials",
            ui: login_bad_credentials_ui,
            settle: crate::scenes::Settle::Run,
            allowed_overlaps: &[],
        },
        Scene {
            name: "login_no_server",
            ui: login_no_server_ui,
            settle: crate::scenes::Settle::Run,
            allowed_overlaps: &[],
        },
    ]
}
