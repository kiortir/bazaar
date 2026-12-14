//! Стенд прямой передачи. Не принимает путь к данным, не входит в комнату.
//! stdout зарезервирован для одноразовой сигнализации, отчёт идёт в stderr.

#![expect(clippy::print_stderr, reason = "отчёт консольной пробы без SDP и адресов")]
mod signals;

use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use kiotalk_core::recording::{Recording, manifest::Status, seal};
use livekit::webrtc::{
    data_channel::{DataChannel, DataChannelInit, DataChannelState},
    peer_connection::{PeerConnection, PeerConnectionState},
    peer_connection_factory::{ContinualGatheringPolicy, IceServer, PeerConnectionFactory, RtcConfiguration},
    session_description::SdpType,
};
use sha2::{Digest, Sha256};
use tokio::{
    sync::mpsc,
    time::{sleep, timeout},
};

use kiotalk_client::transfer::route::{self, Route};
use signals::Signal;

const FRAME: usize = 16 * 1024;
const WAIT: &str = "waiting_direct — нет проверенного прямого соединения";
const READY: &[u8] = b"direct-v1";

/// Нельзя заменить на чтение произвольного файла. У пробы всегда один и тот же WAV.
fn fixture() -> Result<Vec<u8>> {
    let dir = tempfile::tempdir()?;
    let mut recording = Recording::start(dir.path(), "probe", "probe", SystemTime::now())?;
    recording.participant_joined("a", "test", Duration::ZERO)?;
    let folder = recording.folder().to_path_buf();
    recording.write("a", &[16384], Duration::ZERO)?;
    recording.finish(Duration::from_secs(12), Status::Complete, None)?;
    let manifest = seal::open(&folder)?;
    Ok(std::fs::read(folder.join(&manifest.participants[0].file))?)
}

struct Peer {
    pc: PeerConnection,
    dc: DataChannel,
    inbox: mpsc::Receiver<Vec<u8>>,
    lost: Arc<AtomicBool>,
    route: Option<Route>,
    sent: usize,
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.dc.close();
        self.pc.close();
    }
}

impl Peer {
    fn new(factory: &PeerConnectionFactory, stun: Option<SocketAddr>) -> Result<Self> {
        // Не наследуем ICE-серверы комнаты. Единственная допустимая настройка — числовой адрес STUN.
        let mut config = RtcConfiguration::default();
        config.continual_gathering_policy = ContinualGatheringPolicy::GatherOnce;
        config.ice_servers = stun
            .into_iter()
            .map(|addr| IceServer {
                urls: vec![format!("stun:{addr}")],
                username: String::new(),
                password: String::new(),
            })
            .collect();
        let pc = factory.create_peer_connection(config)?;
        let dc = pc.create_data_channel(
            "probe",
            DataChannelInit {
                negotiated: true,
                id: 0,
                ..DataChannelInit::default()
            },
        )?;
        let lost = Arc::new(AtomicBool::new(false));
        let disconnected = Arc::clone(&lost);
        pc.on_connection_state_change(Some(Box::new(move |state| {
            if matches!(
                state,
                PeerConnectionState::Closed | PeerConnectionState::Disconnected | PeerConnectionState::Failed
            ) {
                disconnected.store(true, Ordering::Release);
            }
        })));
        let (tx, inbox) = mpsc::channel(2);
        let invalid = Arc::clone(&lost);
        dc.on_message(Some(Box::new(move |data| {
            if !data.binary || data.data.len() > FRAME || tx.try_send(data.data.to_vec()).is_err() {
                invalid.store(true, Ordering::Release);
            }
        })));
        Ok(Self {
            pc,
            dc,
            inbox,
            lost,
            route: None,
            sent: 0,
        })
    }

    async fn verify(&mut self) -> Result<()> {
        let stats = self.pc.get_stats().await.map_err(|_| anyhow!(WAIT))?;
        let current = route::selected(&stats).context(WAIT)?;
        ensure!(
            !self.lost.load(Ordering::Acquire)
                && self.pc.connection_state() == PeerConnectionState::Connected
                && self.dc.state() == DataChannelState::Open,
            WAIT
        );
        if let Some(initial) = &self.route {
            ensure!(*initial == current, "{WAIT}, пара изменилась");
        } else {
            eprintln!("Пара {:?} / {:?}", current.local, current.remote);
            self.route = Some(current);
        }
        Ok(())
    }

    async fn open(&mut self) -> Result<()> {
        while self.dc.state() != DataChannelState::Open {
            ensure!(!self.lost.load(Ordering::Acquire), WAIT);
            sleep(Duration::from_millis(20)).await;
        }
        self.verify().await
    }

    async fn send(&mut self, data: &[u8]) -> Result<()> {
        ensure!(data.len() <= FRAME, "кадр слишком велик");
        self.verify().await?;
        self.dc.send(data, true)?;
        self.sent += data.len();
        Ok(())
    }

    async fn receive(&mut self) -> Result<Vec<u8>> {
        let data = timeout(Duration::from_secs(5), self.inbox.recv())
            .await
            .context(WAIT)?
            .context(WAIT)?;
        self.verify().await?;
        Ok(data)
    }

    async fn upload(&mut self, wav: &[u8], interrupt: bool) -> Result<()> {
        self.open().await?;
        ensure!(self.receive().await? == READY, WAIT);
        // Один неподтверждённый кадр ограничивает буфер и даёт обратную связь о паре получателя.
        for (index, frame) in wav.chunks(FRAME).enumerate() {
            if interrupt && index == 1 {
                self.pc.close();
                bail!("проба обрыва — подтверждён один кадр ({FRAME} байт)");
            }
            self.send(frame).await?;
            ensure!(
                self.receive().await? == Sha256::digest(frame)[..],
                "ошибка подтверждения кадра"
            );
        }
        ensure!(self.receive().await? == Sha256::digest(wav)[..], "не совпал хеш файла");
        self.send(b"ok").await?;
        // Получатель закроет канал после квитанции. Ранний Drop уничтожает
        // соединение, пока квитанция ещё в очереди SCTP.
        while self.dc.state() == DataChannelState::Open && !self.lost.load(Ordering::Acquire) {
            sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    }

    async fn download(&mut self, expected: &[u8]) -> Result<()> {
        self.open().await?;
        self.send(READY).await?;
        let mut hash = Sha256::new();
        for chunk in expected.chunks(FRAME) {
            let data = self.receive().await?;
            ensure!(data.len() == chunk.len(), "ошибка длины кадра");
            hash.update(&data);
            self.send(&Sha256::digest(&data)).await?;
        }
        let digest = hash.finalize();
        ensure!(digest == Sha256::digest(expected), "ошибка целостности");
        self.send(&digest).await?;
        ensure!(self.receive().await? == b"ok", WAIT);
        self.dc.close();
        Ok(())
    }
}

async fn probe(mode: &str, stun: Option<SocketAddr>, wav: &[u8]) -> Result<()> {
    let factory = PeerConnectionFactory::default();
    let mut a = Peer::new(&factory, stun)?;
    match mode {
        "send" => {
            Signal::gather(&a.pc, true).await?.send()?;
            Signal::receive().await?.apply(&a.pc, SdpType::Answer, false).await?;
            a.upload(wav, false).await
        }
        "receive" => {
            Signal::receive().await?.apply(&a.pc, SdpType::Offer, false).await?;
            Signal::gather(&a.pc, false).await?.send()?;
            a.download(wav).await
        }
        "local" | "blocked" | "interrupt" => {
            let mut b = Peer::new(&factory, stun)?;
            let blocked = mode == "blocked";
            Signal::gather(&a.pc, true)
                .await?
                .apply(&b.pc, SdpType::Offer, blocked)
                .await?;
            Signal::gather(&b.pc, false)
                .await?
                .apply(&a.pc, SdpType::Answer, blocked)
                .await?;
            if blocked {
                let attempted = timeout(Duration::from_secs(3), async {
                    tokio::try_join!(a.upload(wav, false), b.download(wav))
                })
                .await;
                ensure!(
                    !matches!(attempted, Ok(Ok(_))) && a.sent == 0 && b.sent == 0,
                    "неожиданный маршрут"
                );
                eprintln!("{WAIT}, отправлено {} байт", a.sent);
                return Ok(());
            }
            tokio::try_join!(a.upload(wav, mode == "interrupt"), b.download(wav))?;
            Ok(())
        }
        _ => bail!("режимы: local | blocked | interrupt | send | receive [STUN_IP:PORT]"),
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_else(|| "local".into());
    let stun = args.next().map(|addr| addr.parse()).transpose()?;
    let wav = tokio::task::spawn_blocking(fixture).await??;
    let start = Instant::now();
    tokio::select! {
        result=timeout(Duration::from_secs(60),probe(&mode,stun,&wav)) => result.context(WAIT)??,
        _=tokio::signal::ctrl_c()=>bail!("проба отменена"),
    }
    if mode != "blocked" {
        eprintln!(
            "Сверено {} байт за {:?}, SHA-256 {:x}",
            wav.len(),
            start.elapsed(),
            Sha256::digest(&wav)
        );
    }
    Ok(())
}
