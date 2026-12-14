//! Прослушивание одной реплики из записи автора или сохранённого оригинала.
mod output;
#[cfg(test)]
mod tests;

use crate::api::devices::{Error, jobs::originals::Local};
use kiotalk_core::{recording::original, transcript::Transcript};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
};

pub(super) struct Clip {
    meeting: String,
    local: Local,
    revision: u64,
    track: String,
    speaker: String,
    start: u64,
    end: u64,
}

const NO_COPY: &str = "Не нашли исходную запись на этом компьютере. Откройте встречу на компьютере автора.";
const CHANGED: &str = "Файлы записи изменились. Проверьте оригинал перед прослушиванием.";
const AUDIO: &str = "Не удалось воспроизвести звук. Проверьте устройство вывода.";

impl Clip {
    pub(super) fn selected(text: &Transcript, index: usize, account: &str, has_copy: bool) -> Option<Self> {
        let s = text.segments.get(index)?;
        let v = &text.revision;
        if (v.author_id != account && !has_copy) || s.end_ms <= s.start_ms || s.end_ms > text.duration_ms {
            return None;
        }
        Some(Self {
            meeting: v.meeting_id.clone(),
            local: Local::from_text(text),
            revision: v.revision,
            track: s.track_id.clone(),
            speaker: s.account_id.clone(),
            start: s.start_ms,
            end: s.end_ms,
        })
    }

    fn play(self, root: &Path, base: &str, account: &str, cancel: &AtomicBool) -> Result<(), &'static str> {
        let (folder, manifest) = self
            .local
            .open(root, base, account)
            .map_err(|e| if matches!(e, Error::Conflict) { CHANGED } else { NO_COPY })?;
        let mut pos = self.start;
        while pos < self.end && !cancel.load(Ordering::Acquire) {
            let end = pos.saturating_add(120_000).min(self.end);
            let pcm =
                original::excerpt(&folder, &manifest, &self.track, &self.speaker, pos, end).map_err(|_| CHANGED)?;
            if cancel.load(Ordering::Acquire) {
                break;
            }
            output::play(pcm, cancel).map_err(|()| AUDIO)?;
            pos = end;
        }
        Ok(())
    }
}

pub(super) struct Player {
    meeting: String,
    revision: u64,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Result<(), &'static str>>,
}

impl Drop for Player {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Player {
    pub(super) fn start(
        clip: Clip,
        base: String,
        account: String,
        ctx: egui::Context,
        rt: &tokio::runtime::Handle,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let result = Self {
            meeting: clip.meeting.clone(),
            revision: clip.revision,
            cancel: cancel.clone(),
            rx,
        };
        rt.spawn_blocking(move || {
            let play = dirs::data_local_dir()
                .ok_or(NO_COPY)
                .and_then(|dir| clip.play(&dir.join(kiotalk_core::APP_NAME), &base, &account, &cancel));
            if tx.send(play).is_ok() {
                ctx.request_repaint();
            }
        });
        result
    }

    pub(super) fn poll(&self, text: Option<&Transcript>) -> Option<Result<(), &'static str>> {
        if !text.is_some_and(|t| self.meeting == t.revision.meeting_id && self.revision == t.revision.revision) {
            return Some(Ok(()));
        }
        match self.rx.try_recv() {
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(AUDIO)),
            Ok(result) => Some(result),
        }
    }
}
