use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::Context;
use futures_util::StreamExt;
use kiotalk_core::invite::{parse, service_base};
use livekit::prelude::*;
use livekit::e2ee::{
    E2eeOptions, EncryptionType,
    key_provider::{KeyProvider, KeyProviderOptions},
};
use livekit::webrtc::audio_stream::native::NativeAudioStream;
use tokio::sync::mpsc;

pub struct JoinParams {
    pub url: String,
    pub token: String,
    pub key: Vec<u8>,
}

#[derive(Debug)]
pub enum UiEvent {
    Connected { room: String },
    ConnectionChanged(String),
    ParticipantJoined { identity: String, name: String },
    ParticipantLeft { identity: String },
    Frames { identity: String, count: u64 },
    Failed(String),
}

type Counters = Arc<Mutex<HashMap<String, Arc<AtomicU64>>>>;

/// Разбирает ссылку, получает токен у сервиса и подключается. Всё в одной tokio-задаче.
pub fn spawn_by_link(
    link: String,
    name: String,
    tx: mpsc::UnboundedSender<UiEvent>,
    rt: &tokio::runtime::Handle,
) -> tokio::task::JoinHandle<()> {
    rt.spawn(async move {
        let failed = |tx: &mpsc::UnboundedSender<UiEvent>, text: String| {
            let _ = tx.send(UiEvent::Failed(text));
        };

        let invite = match parse(&link) {
            Ok(invite) => invite,
            Err(error) => return failed(&tx, format!("Некорректная ссылка: {error}")),
        };
        let Some(service_base) = service_base(link.trim()) else {
            return failed(&tx, "Некорректная ссылка: это не адрес сервиса".to_string());
        };
        let key = match invite.key() {
            Ok(key) => key,
            Err(error) => return failed(&tx, format!("Некорректная ссылка: {error}")),
        };

        let name_for_request = name;
        let invite_for_request = invite.clone();
        let base = service_base.clone();
        let fetched = tokio::task::spawn_blocking(move || {
            crate::api::fetch_token(&base, &invite_for_request, &name_for_request)
        })
        .await;

        let fetched = match fetched {
            Ok(Ok(fetched)) => fetched,
            Ok(Err(error)) => return failed(&tx, error.text()),
            Err(error) => return failed(&tx, format!("не удалось обратиться к сервису ссылок: {error}")),
        };

        let params = JoinParams { url: fetched.url, token: fetched.token, key: key.to_vec() };
        if let Err(error) = run(params, tx.clone()).await {
            failed(&tx, format!("{error:#}"));
        }
    })
}

pub(crate) async fn run(params: JoinParams, tx: mpsc::UnboundedSender<UiEvent>) -> anyhow::Result<()> {
    let key_provider = KeyProvider::with_shared_key(KeyProviderOptions::default(), params.key);
    let mut options = RoomOptions::default();
    options.encryption = Some(E2eeOptions { encryption_type: EncryptionType::Gcm, key_provider });
    let (room, mut events) = Room::connect(&params.url, &params.token, options)
        .await
        .context("не удалось подключиться к серверу")?;
    room.e2ee_manager().set_enabled(true);

    // PlatformAudio держим до конца сессии: при уничтожении отключается аудиоподсистема.
    let audio = PlatformAudio::new()
        .map_err(|error| anyhow::anyhow!("аудиоустройства недоступны: {error}"))?;
    let microphone = LocalAudioTrack::create_audio_track("microphone", audio.rtc_source());
    room.local_participant()
        .publish_track(
            LocalTrack::Audio(microphone),
            TrackPublishOptions { source: TrackSource::Microphone, ..Default::default() },
        )
        .await
        .context("не удалось включить микрофон")?;

    let _ = tx.send(UiEvent::Connected { room: room.name() });

    let counters: Counters = Arc::new(Mutex::new(HashMap::new()));
    spawn_counter_ticker(Arc::clone(&counters), tx.clone());

    while let Some(event) = events.recv().await {
        match event {
            RoomEvent::Connected { participants_with_tracks } => {
                for (participant, _) in participants_with_tracks {
                    let _ = tx.send(UiEvent::ParticipantJoined {
                        identity: participant.identity().to_string(),
                        name: participant.name(),
                    });
                }
            }
            RoomEvent::ConnectionStateChanged(state) => {
                let _ = tx.send(UiEvent::ConnectionChanged(connection_state_text(state).to_string()));
            }
            RoomEvent::ParticipantConnected(participant) => {
                let _ = tx.send(UiEvent::ParticipantJoined {
                    identity: participant.identity().to_string(),
                    name: participant.name(),
                });
            }
            RoomEvent::ParticipantDisconnected(participant) => {
                let _ = tx.send(UiEvent::ParticipantLeft {
                    identity: participant.identity().to_string(),
                });
            }
            RoomEvent::TrackSubscribed { track, participant, .. } => {
                if let RemoteTrack::Audio(audio_track) = track {
                    let counter = Arc::new(AtomicU64::new(0));
                    counters
                        .lock()
                        .unwrap()
                        .insert(participant.identity().to_string(), Arc::clone(&counter));
                    let mut stream = NativeAudioStream::new(audio_track.rtc_track(), 48_000, 1);
                    tokio::spawn(async move {
                        while let Some(_frame) = stream.next().await {
                            counter.fetch_add(1, Ordering::Relaxed);
                        }
                    });
                }
            }
            RoomEvent::Disconnected { .. } => {
                let _ =
                    tx.send(UiEvent::ConnectionChanged(connection_state_text(ConnectionState::Disconnected).to_string()));
                break;
            }
            _ => {}
        }
    }

    drop(audio);
    Ok(())
}

/// Состояние соединения, которое окно показывает сразу после входа.
pub(crate) const CONNECTION_CONNECTED: &str = "Подключено";

/// Название состояния соединения для окна.
fn connection_state_text(state: ConnectionState) -> &'static str {
    match state {
        ConnectionState::Connected => CONNECTION_CONNECTED,
        ConnectionState::Reconnecting => "Переподключение…",
        ConnectionState::Disconnected => "Отключено",
    }
}

/// Раз в полсекунды сообщает окну число кадров, принятых по каждой дорожке.
fn spawn_counter_ticker(counters: Counters, tx: mpsc::UnboundedSender<UiEvent>) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_millis(500));
        loop {
            ticker.tick().await;
            let snapshot: Vec<(String, u64)> = counters
                .lock()
                .unwrap()
                .iter()
                .map(|(identity, counter)| (identity.clone(), counter.load(Ordering::Relaxed)))
                .collect();
            for (identity, count) in snapshot {
                let _ = tx.send(UiEvent::Frames { identity, count });
            }
        }
    });
}
