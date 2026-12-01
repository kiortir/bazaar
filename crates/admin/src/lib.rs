//! Административная командная строка `kiotalk-admin` (спека У3, раздел 5):
//! локальные команды у базы и команды по API под учёткой администратора.

#![cfg_attr(
    test,
    expect(
        clippy::unwrap_used,
        reason = "в тестах падение — и есть проверка; разрешение крейтовым заголовком, как в link-service"
    )
)]

pub mod api;
pub mod cli;
pub mod error;
pub mod local;
pub mod transport;

#[cfg(test)]
pub(crate) mod testing;

use clap::Parser;

use crate::error::AdminError;

/// Точка входа инструмента: разобрать аргументы, выполнить команду,
/// вернуть код выхода (0 — успех, 1 — операция не принята,
/// 2 — ошибка использования).
#[must_use = "код выхода нужно передать процессу через std::process::exit"]
#[expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "назначение инструмента — печатать в терминал и возвращать код выхода"
)]
pub fn run(arguments: &[String]) -> i32 {
    // Первый элемент для try_parse_from — имя бинаря; аргументы идут без него.
    let arguments = std::iter::once("kiotalk-admin".to_string()).chain(arguments.iter().cloned());
    let cli = match cli::Cli::try_parse_from(arguments) {
        Ok(cli) => cli,
        // --help/--version просятся в stdout и дают ноль.
        Err(error) if !error.use_stderr() => {
            println!("{}", error.render());
            return 0;
        }
        Err(error) => {
            eprintln!("{}", error.render());
            return 2;
        }
    };
    // Боевой транспорт — сеть; тесты подставляют роутер сервиса.
    finish(cli::dispatch(&cli, &|url| {
        Box::new(transport::UreqTransport::new(url)) as Box<dyn transport::Transport>
    }))
}

/// Код выхода из результата команды: строка — в stdout, ошибка — в stderr.
#[expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "назначение инструмента — печать в терминал"
)]
pub(crate) fn finish(outcome: Result<Option<String>, AdminError>) -> i32 {
    match outcome {
        Ok(Some(text)) => {
            println!("{text}");
            0
        }
        Ok(None) => 0,
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}
