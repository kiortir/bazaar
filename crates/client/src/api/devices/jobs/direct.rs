//! Через службу передаём только типизированные параметры соединения.
//! При несовпадении назначения, ответе об отзыве и выходе закрываем канал.
use super::{Command, Control, Error, Path, connect, decode, keys, valid_segment};
use crate::transfer::direct::{Channel, Failure, Pending, Permission};
use kiotalk_publication::transfer::{Binding, Operation, Reply, Request, Signal};
use livekit::webrtc::peer_connection_factory::PeerConnectionFactory;
use sha2::{Digest, Sha256};
use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    task::JoinHandle,
    time::{sleep, timeout},
};
use zeroize::Zeroizing;

/// Один экземпляр на назначение и устройство. Секретов в сообщениях канала нет.
pub struct Endpoint {
    root: PathBuf,
    base: String,
    account: String,
    token: Zeroizing<String>,
    control: Control,
    pair: Request,
}

pub struct Link {
    channel: Channel,
    renew: JoinHandle<()>,
    permission: Permission,
    endpoint: Arc<Endpoint>,
    id: String,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.renew.abort();
        self.permission.disconnect();
        self.endpoint.control.close();
    }
}

impl Link {
    pub(crate) fn permission(&self) -> &Permission {
        &self.permission
    }

    pub(crate) fn root(&self) -> &Path {
        &self.endpoint.root
    }

    pub(crate) async fn sign_inventory(&self, bytes: &[u8]) -> Result<[u8; 64], Failure> {
        self.permission.check()?;
        self.permission
            .binding()
            .sign_inventory(&self.endpoint.local_keys().await?, bytes)
            .map_err(|_| Failure::Denied)
    }

    pub(crate) async fn check_target(&self) -> Result<(), Failure> {
        let local = self.endpoint.local_keys().await?;
        if self.permission.binding().target.keys != local.public() {
            return Err(Failure::Denied);
        }
        self.permission.check()
    }

    /// # Errors
    /// Нет действующего разрешения, превышен размер кадра или изменился маршрут.
    pub async fn send(&mut self, bytes: &[u8]) -> Result<(), Failure> {
        self.channel.send(bytes).await
    }
    /// # Errors
    /// Соединение прервано или срок действия разрешения истёк.
    pub async fn receive(&mut self) -> Result<Vec<u8>, Failure> {
        self.channel.receive().await
    }
    /// Локальное закрытие происходит до запроса. Если служба недоступна, оставшиеся сигналы
    /// будут удалены по таймеру.
    pub async fn close(self) {
        self.renew.abort();
        self.permission.disconnect();
        let _ = self
            .endpoint
            .call(
                Operation::Close {
                    transfer_id: self.id.clone(),
                },
                Vec::new(),
            )
            .await;
    }
}

impl Endpoint {
    #[must_use]
    pub fn new(root: &Path, base: &str, account: &str, token: &str, pair: Request) -> Self {
        Self {
            root: root.into(),
            base: base.trim_end_matches('/').into(),
            account: account.into(),
            token: Zeroizing::new(token.into()),
            control: Control::default(),
            pair,
        }
    }

    fn request(&self, operation: Operation, body: &[u8]) -> Result<Reply, Error> {
        let dir = self.root.join("meeting-keys");
        let session = connect(&self.root, &dir, &self.base, &self.token, &self.account, &self.control)?;
        let req = session.signed(Command::Transfer {
            request: Box::new(self.pair.clone()),
            operation,
        })?;
        let reply: Reply = decode(if body.is_empty() {
            req.call()
        } else {
            req.set("Content-Type", "application/json").send_bytes(body)
        })?;
        session.client.check()?;
        let b = &reply.binding;
        if b.service != self.base
            || b.purpose != self.pair.purpose
            || b.job_id != self.pair.job_id
            || b.meeting_id != self.pair.meeting_id
            || b.fence != self.pair.fence
            || b.revision != self.pair.revision
            || b.input_hash != self.pair.input_hash
            || b.source.keys.device_id() != self.pair.source_device_id
            || b.target.keys.device_id() != self.pair.target_device_id
            || !valid_segment(&b.transfer_id)
            || b.validate().is_err()
            || ![&b.source, &b.target]
                .iter()
                .any(|p| p.account_id == self.account && p.keys.device_id() == session.device)
        {
            return Err(Error::Conflict);
        }
        Ok(reply)
    }

    async fn call(self: &Arc<Self>, op: Operation, body: Vec<u8>) -> Result<Reply, Failure> {
        let api = self.clone();
        tokio::task::spawn_blocking(move || api.request(op, &body))
            .await
            .map_err(|_| Failure::Closed)?
            .map_err(|e| match e {
                Error::Api(super::ApiError::Unavailable) => Failure::WaitingDirect,
                _ => Failure::Denied,
            })
    }

    async fn wait_signal(self: &Arc<Self>, b: &Binding, seq: u8) -> Result<Signal, Failure> {
        loop {
            let reply = self
                .call(
                    Operation::Read {
                        transfer_id: b.transfer_id.clone(),
                        after_seq: 0,
                    },
                    Vec::new(),
                )
                .await?;
            if reply.binding != *b {
                return Err(Failure::Denied);
            }
            if let Some(remote) = reply.signal {
                if reply.sequence != seq {
                    return Err(Failure::Invalid);
                }
                return Ok(remote);
            }
            sleep(Duration::from_millis(500)).await;
        }
    }

    async fn renew(self: Arc<Self>, permission: Permission) {
        loop {
            sleep(Duration::from_secs(15)).await;
            if permission.check().is_err() {
                return;
            }
            let start = Instant::now();
            match self.call(Operation::Open, Vec::new()).await {
                Ok(reply) if permission.renew(&reply.binding, start, reply.remaining_ms).is_ok() => continue,
                Err(Failure::WaitingDirect) => continue,
                _ => permission.revoke(),
            }
            return;
        }
    }

    async fn handshake(
        self: &Arc<Self>,
        factory: &PeerConnectionFactory,
        stun: Option<SocketAddr>,
        binding: &Binding,
        permission: Permission,
    ) -> Result<Channel, Failure> {
        let source =
            binding.source.account_id == self.account && binding.source.keys == self.local_keys().await?.public();
        let remote = if source {
            None
        } else {
            Some(self.wait_signal(binding, 1).await?)
        };
        let (pending, signal) =
            Pending::start(factory, stun, permission, &self.local_keys().await?, remote.as_ref()).await?;
        let body = serde_json::to_vec(&signal).map_err(|_| Failure::Invalid)?;
        let sent = self
            .call(
                Operation::Send {
                    transfer_id: binding.transfer_id.clone(),
                    body_sha256: format!("{:x}", Sha256::digest(&body)),
                },
                body,
            )
            .await?;
        if sent.binding != *binding {
            return Err(Failure::Denied);
        }
        let answer = if source {
            Some(self.wait_signal(binding, 2).await?)
        } else {
            None
        };
        pending.finish(answer.as_ref()).await
    }

    async fn local_keys(self: &Arc<Self>) -> Result<kiotalk_publication::registration::Keys, Failure> {
        let api = self.clone();
        tokio::task::spawn_blocking(move || keys::open(&api.root.join("meeting-keys"), &api.base, &api.account, false))
            .await
            .map_err(|_| Failure::Closed)?
            .map_err(|_| Failure::Denied)
    }

    /// # Errors
    /// Отказ в назначении, чужой ключ, истечение сессии или отсутствие прямого пути.
    pub async fn establish(self, factory: &PeerConnectionFactory, stun: Option<SocketAddr>) -> Result<Link, Failure> {
        if !valid_segment(&self.pair.meeting_id) {
            return Err(Failure::Invalid);
        }
        let api = Arc::new(self);
        let start = Instant::now();
        let grant = api.call(Operation::Open, Vec::new()).await?;
        let binding = grant.binding;
        let permission = Permission::new(binding.clone(), start, grant.remaining_ms)?;
        let result = timeout(
            Duration::from_secs(40),
            api.handshake(factory, stun, &binding, permission.clone()),
        )
        .await
        .unwrap_or(Err(Failure::WaitingDirect));
        let channel = match result {
            Ok(channel) => channel,
            Err(error) => {
                permission.revoke();
                let _ = api
                    .call(
                        Operation::Close {
                            transfer_id: binding.transfer_id,
                        },
                        Vec::new(),
                    )
                    .await;
                return Err(error);
            }
        };
        let renew = tokio::spawn(api.clone().renew(permission.clone()));
        Ok(Link {
            channel,
            permission,
            renew,
            endpoint: api,
            id: binding.transfer_id,
        })
    }
}
