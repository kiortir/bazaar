//! Передача одного комплекта по проверенному прямому каналу. Метаданные
//! и аудио никогда не отправляются в службу сигнализации.
mod disk;
mod frame;
mod protocol;
mod storage;
#[cfg(test)]
mod tests;
pub(crate) mod wav;

use super::direct::{Failure, Permission};
use crate::api::devices::jobs::direct::Link;
use frame::{Frame, Kind, Position};
use kiotalk_asr::{
    bundle::Bundle,
    process::{self, Worker},
    protocol::{Code, Language},
};
use kiotalk_core::transcript::worker::TrackResult;
use kiotalk_publication::transfer::Binding;
use std::{
    io,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use storage::Partial;
use tokio::time::sleep;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Interrupted,
    Denied,
    Cancelled,
    Frame,
    Inventory,
    Space,
    Corrupt,
    Storage,
    Recognition(Code),
}

type Result<T> = std::result::Result<T, Error>;

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::StorageFull || matches!(e.raw_os_error(), Some(39 | 112)) {
            Self::Space
        } else {
            Self::Storage
        }
    }
}

impl From<Failure> for Error {
    fn from(e: Failure) -> Self {
        match e {
            Failure::WaitingDirect | Failure::Closed => Self::Interrupted,
            Failure::Denied => Self::Denied,
            Failure::Invalid => Self::Frame,
        }
    }
}

pub(crate) fn cleanup(root: &Path) -> io::Result<()> {
    disk::cleanup(root)?;
    wav::cleanup(root)
}

fn parse(binding: &Binding, description: &[u8]) -> Result<Bundle<()>> {
    if !binding.purpose.processing() {
        return Err(Error::Denied);
    }
    Bundle::from_description(
        description,
        &binding.recording_id,
        binding.duration_ms,
        binding.bytes,
        binding.tracks,
    )
    .map_err(|_| Error::Inventory)
}

async fn cancelled(flag: &AtomicBool) {
    while !flag.load(Ordering::Acquire) {
        sleep(Duration::from_millis(50)).await;
    }
}

/// Локально подготовленные дорожки. При переподключении не кодируются повторно.
pub struct Upload {
    audio: Arc<Mutex<Bundle>>,
    description: Vec<u8>,
}

impl Upload {
    /// # Errors
    /// Описание не сериализуется или превышает предел объёма.
    pub fn new(bundle: Bundle) -> Result<Self> {
        let description = bundle.description().map_err(|_| Error::Inventory)?;
        if description.len() > frame::MAX_MAP {
            return Err(Error::Inventory);
        }
        Ok(Self {
            audio: Arc::new(Mutex::new(bundle)),
            description,
        })
    }

    /// # Errors
    /// Несоответствие источника, отмена, отказ получателя или разрыв канала.
    pub async fn send(&mut self, link: &mut Link, cancel: &AtomicBool) -> Result<()> {
        let binding = link.permission().binding().clone();
        let proof = link.sign_inventory(&self.description).await?;
        let map = parse(&binding, &self.description)?;
        tokio::select! {
            biased;
            ()=cancelled(cancel)=>{link.permission().revoke();Err(Error::Cancelled)},
            result=protocol::upload(link,self,&map,&proof,&binding.input_hash)=>result,
        }
    }
}

/// Одна попытка. После обрыва можно подключиться с новым разрешением
/// той же попытки. Все остальные причины отказа снимают временную копию.
#[derive(Default)]
pub struct Download {
    progress: Arc<AtomicU64>,
    partial: Option<Partial>,
}

impl Download {
    pub(crate) fn tracking(progress: Arc<AtomicU64>) -> Self {
        progress.store(0, Ordering::Release);
        Self {
            progress,
            partial: None,
        }
    }

    pub fn cancel(&mut self) {
        if let Some(data) = self.partial.take() {
            data.erase();
        }
    }

    /// Сколько байтов проверено и сохранено на этом ПК.
    #[must_use]
    pub fn saved(&self) -> u64 {
        self.partial.as_ref().map_or(0, Partial::saved)
    }

    /// # Errors
    /// Повреждение, нехватка места, отмена, отказ в доступе либо обрыв.
    pub async fn receive(&mut self, link: &mut Link, cancel: &AtomicBool) -> Result<Received> {
        let root = link.root().to_owned();
        let permission = link.permission().clone();
        if let Err(e) = link.check_target().await {
            self.cancel();
            permission.revoke();
            return Err(e.into());
        }
        self.run(link, &root, &permission, cancel, u64::MAX).await
    }

    async fn run(
        &mut self,
        wire: &mut impl protocol::Wire,
        root: &Path,
        permission: &Permission,
        cancel: &AtomicBool,
        quota: u64,
    ) -> Result<Received> {
        let result = tokio::select! {
            biased;
            ()=cancelled(cancel)=>{permission.revoke();Err(Error::Cancelled)},
            result=protocol::download(wire,self,root,permission,quota)=>result,
        };
        if result.is_err() && !matches!(result, Err(Error::Interrupted)) {
            self.cancel();
            permission.revoke();
        }
        result
    }
}

/// Доступ появляется только после повторного чтения и проверки всех дорожек.
pub struct Received(Partial);

impl Received {
    pub(crate) fn binding(&self) -> Result<Binding> {
        self.0.binding()
    }

    pub(crate) fn renew(&self, until: std::time::Instant) -> Result<()> {
        self.0.renew(until)
    }

    pub(crate) fn erase(&self) {
        self.0.erase();
    }

    /// # Errors
    /// Истёк срок или проверенная копия уже удалена.
    pub fn inventory(&self) -> Result<&Bundle<()>> {
        self.0.check()?;
        Ok(&self.0.map)
    }

    /// Вызывается в фоновом потоке. Модуль получает только одну дорожку.
    /// # Errors
    /// Истечение доступа, отмена, повреждение локальной копии или сбой модуля.
    pub fn recognize(
        &self,
        index: usize,
        worker: &mut Worker,
        language: Language,
        cancel: &AtomicBool,
        report: impl FnMut(u64),
    ) -> Result<TrackResult> {
        let outcome = self.recognize_track(index, worker, language, cancel, report);
        if cancel.load(Ordering::Acquire) {
            self.0.erase();
        }
        outcome
    }

    pub(crate) fn recognize_track(
        &self,
        index: usize,
        worker: &mut Worker,
        language: Language,
        cancel: &AtomicBool,
        report: impl FnMut(u64),
    ) -> Result<TrackResult> {
        let track = self.inventory()?.tracks.get(index).ok_or(Error::Inventory)?;
        let ordinal = u16::try_from(index).map_err(|_| Error::Inventory)?;
        let mut failure = None;
        let result = worker.recognize_stream(
            track,
            |out| {
                self.0.stream(ordinal, out, cancel).map_err(|e| {
                    failure = Some(e);
                    io::ErrorKind::InvalidData.into()
                })
            },
            language,
            || cancel.load(Ordering::Acquire) || self.0.check().is_err(),
            report,
        );
        self.0.check()?;
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        if let Some(e) = failure {
            self.0.erase();
            return Err(e);
        }
        result.map_err(|e| {
            Error::Recognition(match e {
                process::Error::Worker(code) => code,
                _ => Code::Internal,
            })
        })
    }
}
