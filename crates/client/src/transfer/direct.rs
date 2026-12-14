//! Отдельное подключение с надёжным упорядоченным каналом. Создавать только
//! после независимой проверки назначения службой на обеих сторонах.
//! Нет настроек TURN, входа в комнату, передачи SDP в журнал или запасного пути.
mod handshake;
mod lease;
#[cfg(test)]
mod tests;

use super::route::{Route, selected};
use kiotalk_publication::{
    registration::Keys,
    transfer::{Side, Signal},
};
pub use lease::Permission;
use livekit::webrtc::{
    data_channel::{DataChannel, DataChannelInit, DataChannelState},
    peer_connection::{PeerConnection, PeerConnectionState},
    peer_connection_factory::{ContinualGatheringPolicy, IceServer, PeerConnectionFactory, RtcConfiguration},
};
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::mpsc,
    time::{sleep, timeout},
};

pub const FRAME: usize = 16 * 1024;
const READY: &[u8] = b"kiotalk/direct/v1";
const WAIT: Duration = Duration::from_secs(15);

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Denied,
    Invalid,
    WaitingDirect,
    Closed,
}

pub struct Pending {
    channel: Channel,
    offer: Option<Signal>,
}

pub struct Channel {
    pc: PeerConnection,
    dc: DataChannel,
    inbox: mpsc::Receiver<Vec<u8>>,
    failed: Arc<AtomicBool>,
    route: Option<Route>,
    permission: Permission,
}

impl Drop for Channel {
    fn drop(&mut self) {
        self.permission.disconnect();
    }
}

impl Channel {
    fn new(factory: &PeerConnectionFactory, stun: Option<SocketAddr>, permission: Permission) -> Result<Self, Failure> {
        permission.check()?;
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
        let pc = factory
            .create_peer_connection(config)
            .map_err(|_| Failure::WaitingDirect)?;
        let dc = pc
            .create_data_channel(
                "kiotalk-input-v1",
                DataChannelInit {
                    negotiated: true,
                    ordered: true,
                    id: 0,
                    ..DataChannelInit::default()
                },
            )
            .map_err(|_| Failure::WaitingDirect)?;
        permission.attach(&pc, &dc)?;
        let failed = Arc::new(AtomicBool::new(false));
        let lost = failed.clone();
        pc.on_connection_state_change(Some(Box::new(move |state| {
            if matches!(
                state,
                PeerConnectionState::Closed | PeerConnectionState::Disconnected | PeerConnectionState::Failed
            ) {
                lost.store(true, Ordering::Release);
            }
        })));
        let (tx, inbox) = mpsc::channel(64);
        let invalid = failed.clone();
        dc.on_message(Some(Box::new(move |data| {
            if !data.binary
                || data.data.is_empty()
                || data.data.len() > FRAME
                || tx.try_send(data.data.to_vec()).is_err()
            {
                invalid.store(true, Ordering::Release);
            }
        })));
        Ok(Self {
            pc,
            dc,
            inbox,
            failed,
            permission,
            route: None,
        })
    }

    async fn verify(&mut self) -> Result<(), Failure> {
        self.permission.check()?;
        let stats = timeout(Duration::from_secs(3), self.pc.get_stats())
            .await
            .map_err(|_| Failure::WaitingDirect)?
            .map_err(|_| Failure::WaitingDirect)?;
        let Some(route) = selected(&stats) else {
            self.permission.disconnect();
            return Err(Failure::WaitingDirect);
        };
        if self.failed.load(Ordering::Acquire)
            || self.pc.connection_state() != PeerConnectionState::Connected
            || self.dc.state() != DataChannelState::Open
            || self.route.as_ref().is_some_and(|r| *r != route)
        {
            self.permission.disconnect();
            return Err(Failure::WaitingDirect);
        }
        self.route = Some(route);
        self.permission.check()
    }

    /// # Errors
    /// Нет подтверждённой прямой пары, права, места в буфере или кадр слишком велик.
    pub async fn send(&mut self, data: &[u8]) -> Result<(), Failure> {
        if data.is_empty() || data.len() > FRAME {
            return Err(Failure::Invalid);
        }
        timeout(WAIT, async {
            while self.dc.buffered_amount() > 256 * 1024 {
                self.permission.check()?;
                sleep(Duration::from_millis(10)).await;
            }
            self.verify().await?;
            self.permission.send(data)
        })
        .await
        .map_err(|_| Failure::WaitingDirect)?
    }

    /// # Errors
    /// Нет кадра, истёк срок, канал сменился или получены неверные данные.
    pub async fn receive(&mut self) -> Result<Vec<u8>, Failure> {
        self.permission.check()?;
        let data = timeout(WAIT, self.inbox.recv())
            .await
            .map_err(|_| Failure::WaitingDirect)?
            .ok_or(Failure::Closed)?;
        self.verify().await?;
        Ok(data)
    }
}

impl Pending {
    /// # Errors
    /// Локальный ключ не соответствует стороне, разрешение истекло или
    /// получено недопустимое предложение. Принимающая сторона передаёт offer.
    pub async fn start(
        factory: &PeerConnectionFactory,
        stun: Option<SocketAddr>,
        permission: Permission,
        keys: &Keys,
        offer: Option<&Signal>,
    ) -> Result<(Self, Signal), Failure> {
        let side = if offer.is_some() { Side::Target } else { Side::Source };
        let binding = permission.binding();
        let expected = if side == Side::Source {
            &binding.source
        } else {
            &binding.target
        };
        if expected.keys != keys.public() {
            return Err(Failure::Denied);
        }
        if let Some(remote) = offer {
            binding
                .verify(Side::Source, remote, None)
                .map_err(|_| Failure::Denied)?;
        }
        let channel = Channel::new(factory, stun, permission.clone())?;
        let description = timeout(WAIT, async {
            if let Some(remote) = offer {
                handshake::apply(&channel.pc, remote).await?;
            }
            handshake::gather(&channel.pc, side).await
        })
        .await
        .map_err(|_| Failure::WaitingDirect)??;
        permission.check()?;
        let local = binding
            .sign(keys, side, description, offer)
            .map_err(|_| Failure::Invalid)?;
        Ok((
            Self {
                channel,
                offer: offer.is_none().then(|| local.clone()),
            },
            local,
        ))
    }

    /// Проверяем подпись ответа и дожидаемся подтверждения по самому каналу.
    /// # Errors
    /// Нет подписанного ответа или подтверждённого прямого соединения.
    pub async fn finish(mut self, answer: Option<&Signal>) -> Result<Channel, Failure> {
        timeout(WAIT, async {
            self.channel.permission.check()?;
            match (self.offer.as_ref(), answer) {
                (Some(offer), Some(a)) => {
                    self.channel
                        .permission
                        .binding()
                        .verify(Side::Target, a, Some(offer))
                        .map_err(|_| Failure::Denied)?;
                    handshake::apply(&self.channel.pc, a).await?;
                }
                (None, None) => (),
                _ => return Err(Failure::Invalid),
            }
            while self.channel.dc.state() != DataChannelState::Open {
                self.channel.permission.check()?;
                if self.channel.failed.load(Ordering::Acquire) {
                    return Err(Failure::WaitingDirect);
                }
                sleep(Duration::from_millis(20)).await;
            }
            self.channel.send(READY).await?;
            if self.channel.receive().await? != READY {
                return Err(Failure::Invalid);
            }
            Ok(self.channel)
        })
        .await
        .map_err(|_| Failure::WaitingDirect)?
    }
}
