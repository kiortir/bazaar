//! Запись встречи на стороне сессии: очерёдность сообщений о записи (`Announcer`),
//! завершение писателя и тексты для окна.

use std::{path::Path, time::Duration};

use kiotalk_core::recording::manifest::InterruptReason;
use livekit::prelude::*;
use tokio::sync::mpsc;

use crate::session::recorder::Recorder;

use super::indicator::{self, Signal};

use super::{RecordingState, UiEvent};

/// Обрыв относится к записи, которая идёт сейчас. Сообщение прежнего писателя, дошедшее
/// после перезапуска записи, устарело: новая запись идёт в другой папке.
pub(crate) fn interruption_is_current(interrupted: &Path, active: Option<&Path>) -> bool {
    active.is_none_or(|folder| folder == interrupted)
}

/// Отправка сообщений о записи: строго по очереди и по одному за раз. Каждое ждёт, пока
/// откроется канал данных: при обрыве связи сообщения копятся, и «запись остановлена»
/// не должно обогнать «запись начата». Цикл сессии при этом ничего не ждёт.
pub(crate) struct Announcer {
    signals: mpsc::UnboundedSender<Signal>,
    task: tokio::task::JoinHandle<()>,
}

impl Announcer {
    pub(crate) fn start(room: &Room) -> Self {
        let (signals, mut queued) = mpsc::unbounded_channel();
        let participant = room.local_participant();
        let task = tokio::spawn(async move {
            while let Some(signal) = queued.recv().await {
                let packet = indicator::message(signal, &participant.name());
                if let Err(error) = participant.publish_data(packet).await {
                    log::warn!("сообщение о записи не ушло: {error}");
                }
            }
        });
        Self { signals, task }
    }

    pub(crate) fn announce(&self, signal: Signal) {
        let _ = self.signals.send(signal);
    }

    /// Отправляет накопленные сообщения и останавливается; дольше `wait` не ждёт.
    pub(crate) async fn finish(self, wait: Duration) {
        drop(self.signals);
        let _ = tokio::time::timeout(wait, self.task).await;
    }
}

/// Заканчивает запись и сообщает окну, где лежат файлы.
pub(crate) async fn stop_recording(recorder: Recorder, tx: &mpsc::UnboundedSender<UiEvent>) {
    let folder = recorder.folder().to_path_buf();
    report_stop(folder, recorder.stop().await, tx);
}

fn report_stop(
    folder: std::path::PathBuf,
    result: Result<(), kiotalk_core::recording::RecordingError>,
    tx: &mpsc::UnboundedSender<UiEvent>,
) {
    match result {
        Ok(()) => {
            let _ = tx.send(UiEvent::Recording(RecordingState::Finished(folder.clone())));
            // Тост с папкой и кнопкой «Перейти» (решение 23).
            let _ = tx.send(UiEvent::NoticeFolder {
                text: recording_stopped_notice(&folder),
                folder,
            });
        }
        Err(error) => {
            log::warn!("запись: {error}");
            let _ = tx.send(UiEvent::Recording(RecordingState::Incomplete(folder)));
            let _ = tx.send(UiEvent::Notice(format!("Запись остановлена с ошибкой: {error}")));
        }
    }
}

/// Сообщение окна о записи, которую прервала ошибка.
pub(crate) fn interruption_notice(reason: InterruptReason, folder: &Path) -> String {
    let reason = match reason {
        InterruptReason::DiskFull => "закончилось место на диске",
        InterruptReason::WriteError => "ошибка записи",
    };
    format!("Запись остановлена: {reason}. Файлы: {}", folder.display())
}

pub(crate) fn recording_stopped_notice(folder: &Path) -> String {
    format!("Запись остановлена. Файлы: {}", folder.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_and_writer_errors_never_signal_a_ready_recording() {
        let folder = std::env::temp_dir().join("unconfirmed");
        for kind in [std::io::ErrorKind::TimedOut, std::io::ErrorKind::WriteZero] {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let error = kiotalk_core::recording::RecordingError::File(folder.clone(), kind.into());
            report_stop(folder.clone(), Err(error), &tx);
            assert!(matches!(rx.try_recv(),Ok(UiEvent::Recording(RecordingState::Incomplete(path))) if path==folder));
            assert!(matches!(rx.try_recv(), Ok(UiEvent::Notice(_))));
            assert!(rx.try_recv().is_err());
        }
    }
}
