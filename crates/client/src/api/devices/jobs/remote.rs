//! Ручное назначение. Источник выбирает запись из своего журнала, получатель
//! узнаёт её идентификаторы только после успешного назначения службой.
mod originals;
mod process;
mod publish;
mod sources;

use super::{
    ApiError, Assignment, Author, Bundle, Code, Command, Control, Duration, Error, HashSet, Item, Mode, Ordering, Path,
    Presence, Reason, Reply, Step, Transcript, connect, decode, direct::Endpoint, keys, run, valid_segment,
};
use crate::{
    recognition::{Profile, Progress},
    transfer::payload::{self, Download, Received, Upload},
};
use kiotalk_core::transcript::{self, Engine, Revision, SpeakerTrack, worker::TrackResult};
use kiotalk_publication::{job::Stage, transfer::Request};
use livekit::webrtc::peer_connection_factory::PeerConnectionFactory;
use std::{net::SocketAddr, path::PathBuf, sync::atomic::AtomicBool};
use tokio::runtime::Handle;

pub struct Peer<'a> {
    root: &'a Path,
    dir: PathBuf,
    base: &'a str,
    account: &'a str,
    token: &'a str,
    control: &'a Control,
}

impl<'a> Peer<'a> {
    #[must_use]
    pub fn new(root: &'a Path, base: &'a str, token: &'a str, account: &'a str, control: &'a Control) -> Self {
        Self {
            root,
            dir: root.join("meeting-keys"),
            base: base.trim_end_matches('/'),
            token,
            account,
            control,
        }
    }

    pub(super) fn session(&self) -> Result<Author<'_>, Error> {
        connect(self.root, &self.dir, self.base, self.token, self.account, self.control)
    }

    /// Создаёт копию и повторно передаёт итог только для выбранной общей встречи.
    /// # Errors
    /// Чужая запись, сбой диска, отмена или нет подтверждения от службы.
    pub fn restore_meeting(&self, meeting: &str, recording: &str, parent: &Path) -> Result<PathBuf, Error> {
        use crate::api::devices::sync::{Trigger, deliver};
        if !valid_segment(meeting) || !valid_segment(recording) || !parent.is_absolute() {
            return Err(Error::Local);
        }
        let api = self.session()?;
        let cancel = self.control.cancelled();
        let folder = api
            .journal
            .restore_meeting(self.account, meeting, recording, parent, cancel)
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::Interrupted {
                    Error::Canceled
                } else {
                    Error::Local
                }
            })?;
        deliver(
            self.root,
            self.base,
            self.token,
            self.account,
            cancel,
            &Trigger::Finished(folder.clone()),
        )?
        .ok_or(Error::Conflict)?;
        Ok(folder)
    }

    fn endpoint(&self, pair: Request) -> Endpoint {
        Endpoint::new(self.root, self.base, self.account, self.token, pair)
    }

    pub(super) async fn open(
        &self,
        pair: &Request,
        factory: &PeerConnectionFactory,
        stun: Option<SocketAddr>,
    ) -> Result<super::direct::Link, payload::Error> {
        let stopped = async {
            while !self.control.cancel.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        tokio::select! {
            biased;
            ()=stopped=>Err(payload::Error::Cancelled),
            result=self.endpoint(pair.clone()).establish(factory,stun)=>Ok(result?),
        }
    }

    pub(crate) fn share(&self, server: &str, recording: &str, runtime: &Handle) -> Result<Step, Error> {
        self.control.set(Step::Preparing);
        let result = self
            .prepare(server, recording)
            .and_then(|p| self.wait_and_send(p, runtime));
        // При выходе нельзя подписывать новые команды. Сервер снимет
        // объявление сам через срок присутствия устройства.
        if !self.control.closed.load(Ordering::Acquire) {
            let idle = Control::default();
            if let Ok(api) = connect(self.root, &self.dir, self.base, self.token, self.account, &idle) {
                let pause = Presence {
                    scope: None,
                    server_id: server.into(),
                    device_id: api.device.clone(),
                    mode: Mode::Manual,
                    available: false,
                    direct: false,
                    input_version: 1,
                    self_test_passed: false,
                    source_recording_ids: Vec::new(),
                };
                let _: Result<Reply, _> = api.client.change(api.dir, Command::Presence(pause));
            }
        }
        result
    }

    fn wait_and_send(&self, mut prepared: Prepared<'_>, runtime: &Handle) -> Result<Step, Error> {
        self.control.set(Step::Waiting);
        loop {
            if let Some(mut send) = prepared.poll()? {
                self.control.set(Step::Sending);
                let factory = PeerConnectionFactory::default();
                return match runtime.block_on(send.send(&factory, None)) {
                    Ok(()) => Ok(Step::Sent),
                    Err(payload::Error::Interrupted) => Ok(Step::NoDirect),
                    Err(payload::Error::Cancelled) => Err(Error::Canceled),
                    Err(_) => Err(Error::Conflict),
                };
            }
            let next = std::time::Instant::now() + run::INTERVAL;
            while std::time::Instant::now() < next {
                if self.control.cancel.load(Ordering::Acquire) {
                    return Err(Error::Canceled);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    /// Подготовить выбранную запись до объявления доступности. Тогда
    /// время кодирования не расходует срок подключения получателя.
    /// # Errors
    /// Нет прав, исходника, актуального назначения или закрытых файлов.
    pub fn prepare(&self, server: &str, recording: &str) -> Result<Prepared<'_>, Error> {
        let api = self.session()?;
        let entry = api
            .journal
            .inputs(self.account)
            .map_err(|_| Error::Local)?
            .into_iter()
            .find(|e| e.server() == server && e.id() == recording)
            .ok_or(Error::Local)?;
        let marker = entry.marker.as_ref().ok_or(Error::Local)?;
        let id = marker.job_id.as_ref().ok_or(Error::Local)?;
        let permit = api.confirm(&entry)?;
        let members: HashSet<_> = permit.accounts.into_iter().collect();
        let (manifest, bundle) =
            Bundle::prepare_until(entry.folder(), &members, &self.control.cancel).map_err(|_| {
                if self.control.cancel.load(Ordering::Acquire) {
                    Error::Canceled
                } else {
                    Error::Local
                }
            })?;
        if manifest.recording_id != recording
            || !entry.matches_room(&manifest.room)
            || manifest.duration_ms != permit.duration_ms
            || bundle.input_hash().map_err(|_| Error::Local)? != marker.input.input_hash
        {
            return Err(Error::Conflict);
        }
        Ok(Prepared {
            peer: self,
            origin: Origin::Author {
                server: server.to_owned(),
                recording: recording.to_owned(),
                job: id.clone(),
            },
            meeting: entry.meeting,
            hash: marker.input.input_hash.clone(),
            device: api.device,
            upload: Some(Upload::new(bundle).map_err(|_| Error::Local)?),
        })
    }

    /// # Errors
    /// Служба не подтвердила назначение или вход на выбранном сервере.
    pub fn take(&self, server: &str) -> Result<Option<Task<'_>>, Error> {
        let api = self.session()?;
        api.describe(server, None)?;
        let url = format!("/api/v1/jobs?device_id={}", api.device);
        let list: Vec<Item> = decode(api.client.request("GET", &url)?.call())?;
        let Some(item) = list
            .into_iter()
            .find(|i| i.server_id == server && i.meeting_id.is_empty() && i.recording_id.is_empty())
        else {
            return Ok(None);
        };
        let job = api.assign(&item, true, Mode::Manual)?;
        self.task(api, job).map(Some)
    }

    pub(super) fn task<'b>(&'b self, api: Author<'b>, job: Assignment) -> Result<Task<'b>, Error> {
        let pair = Request {
            purpose: kiotalk_publication::transfer::Purpose::Processing,
            job_id: job.job_id.clone(),
            meeting_id: job.meeting_id.clone(),
            revision: job.revision.into(),
            input_hash: job.input_hash.clone(),
            fence: u64::try_from(job.fence).map_err(|_| Error::Conflict)?,
            source_device_id: job.source_device_ids[0].clone(),
            target_device_id: api.device.clone(),
        };
        Ok(Task {
            peer: self,
            api,
            job,
            pair,
        })
    }
}

impl Author<'_> {
    fn describe(&self, server: &str, source: Option<&str>) -> Result<Vec<Request>, Error> {
        if !valid_segment(server) {
            return Err(Error::Local);
        }
        let p = Presence {
            scope: None,
            server_id: server.into(),
            device_id: self.device.clone(),
            mode: Mode::Manual,
            available: source.is_none(),
            direct: true,
            input_version: 1,
            self_test_passed: self.control.tested,
            source_recording_ids: source.into_iter().map(str::to_owned).collect(),
        };
        match self.client.change(self.dir, Command::Presence(p))? {
            Reply::Presence { transfers, .. } => Ok(transfers),
            _ => Err(Error::Api(ApiError::BadResponse)),
        }
    }
}

enum Origin {
    Author {
        server: String,
        recording: String,
        job: String,
    },
    Copy {
        permit: Box<kiotalk_publication::meeting::AudioPermit>,
        permission: String,
    },
}
pub struct Prepared<'a> {
    peer: &'a Peer<'a>,
    origin: Origin,
    meeting: String,
    hash: String,
    device: String,
    upload: Option<Upload>,
}

impl<'a> Prepared<'a> {
    /// # Errors
    /// Профиль или источник изменился, задание уже передано или недоступно.
    pub fn poll(&mut self) -> Result<Option<Outgoing<'a>>, Error> {
        let api = self.peer.session()?;
        if api.device != self.device || self.upload.is_none() {
            return Err(Error::Conflict);
        }
        let requests = match &self.origin {
            Origin::Author { server, recording, .. } => api.describe(server, Some(recording))?,
            Origin::Copy { permit, permission } => self.peer.change_download(
                permit,
                kiotalk_publication::transfer::Download::OfferSource {
                    permission_id: permission.clone(),
                    input_hash: self.hash.clone(),
                    wav_sha256: permit.original.wav_sha256.clone(),
                },
            )?,
        };
        let Some(pair) = requests.into_iter().find(|r| {
            r.purpose.processing()
                && !matches!(&self.origin,Origin::Author{job,..} if r.job_id!=*job)
                && r.source_device_id == self.device
                && r.input_hash == self.hash
                && r.meeting_id == self.meeting
        }) else {
            return Ok(None);
        };
        Ok(Some(Outgoing {
            peer: self.peer,
            pair,
            upload: self.upload.take().ok_or(Error::Local)?,
        }))
    }
}

pub struct Outgoing<'a> {
    peer: &'a Peer<'a>,
    pair: Request,
    upload: Upload,
}

impl Outgoing<'_> {
    /// # Errors
    /// Истечение разрешения, отмена или невозможность установить прямую связь.
    pub async fn send(
        &mut self,
        factory: &PeerConnectionFactory,
        stun: Option<SocketAddr>,
    ) -> Result<(), payload::Error> {
        let cancel = &self.peer.control.cancel;
        for attempt in 0..2 {
            if cancel.load(Ordering::Acquire) {
                return Err(payload::Error::Cancelled);
            }
            let mut link = self.peer.open(&self.pair, factory, stun).await?;
            let outcome = self.upload.send(&mut link, cancel).await;
            link.close().await;
            if outcome != Err(payload::Error::Interrupted) || attempt > 0 {
                return outcome;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Err(payload::Error::Interrupted)
    }
}

#[must_use = "нужно обработать или вернуть задание"]
pub struct Task<'a> {
    peer: &'a Peer<'a>,
    api: Author<'a>,
    job: Assignment,
    pair: Request,
}

impl Task<'_> {
    pub fn give_back(self) {
        self.api.release(&self.job, Reason::Returned);
    }
}

/// В движок не попадают данные входа в сервис, пути источника и ключи.
pub struct Work<'a> {
    pub(crate) control: &'a Control,
    pub audio: &'a Received,
    pub cancel: &'a AtomicBool,
    progress: &'a tokio::sync::watch::Sender<Progress>,
    job: &'a Assignment,
}

impl Work<'_> {
    /// # Errors
    /// Нарушена целостность пакета, истекло назначение или модуль вернул ошибку.
    pub fn recognize(&self, profile: &Profile) -> Result<Transcript, Code> {
        profile.run_remote(self, self.progress)
    }

    /// # Errors
    /// Истечение попытки, неизвестный говорящий или несовпадение дорожек.
    pub fn assemble(&self, engine: Engine, results: Vec<TrackResult>) -> Result<Transcript, Code> {
        let binding = self.audio.binding().map_err(|_| Code::Cancelled)?;
        let map = self.audio.inventory().map_err(|_| Code::Cancelled)?;
        let revision = Revision {
            server_id: binding.server_id,
            meeting_id: binding.meeting_id,
            revision: binding.revision,
            input_hash: binding.input_hash,
            author_id: self.job.author_id.clone().unwrap_or(binding.source.account_id),
            performer_id: binding.target.account_id,
            engine,
        };
        let tracks = map
            .tracks
            .iter()
            .map(|t| {
                let name = self.job.speakers.get(&t.account_id).ok_or(Code::BadInput)?;
                Ok(SpeakerTrack {
                    track_id: &t.track_id,
                    identity: &t.account_id,
                    name,
                    offset_samples: t.offset_samples,
                    sample_count: t.sample_count,
                })
            })
            .collect::<Result<Vec<_>, Code>>()?;
        transcript::assemble_tracks(&binding.recording_id, binding.duration_ms, tracks, revision, results)
            .map_err(|_| Code::BadInput)
    }
}
