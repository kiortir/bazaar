//! Реальный разрыв после подтверждения окна во втором блоке. Полный первый
//! блок остаётся у получателя. Службу выдачи разрешений заменяет тестовая пара.
use super::*;
use crate::transfer::direct::{Channel, Pending};
use kiotalk_core::recording::{Recording, manifest::Status};
use livekit::webrtc::peer_connection_factory::PeerConnectionFactory;
use std::{collections::HashSet, time::SystemTime};

struct Endpoint {
    channel: Option<Channel>,
    disconnect: bool,
    sent: usize,
}

impl protocol::Wire for Endpoint {
    async fn send(&mut self, bytes: &[u8]) -> Result<()> {
        let frame = Frame::parse(bytes)?;
        self.channel.as_mut().ok_or(Error::Interrupted)?.send(bytes).await?;
        if frame.kind == Kind::Data {
            self.sent += frame.payload.len();
        }
        Ok(())
    }

    async fn receive(&mut self) -> Result<Vec<u8>> {
        let bytes = self.channel.as_mut().ok_or(Error::Interrupted)?.receive().await?;
        let frame = Frame::parse(&bytes)?;
        if self.disconnect && frame.kind == Kind::Credit && frame.pos.block == 1 {
            drop(self.channel.take());
            return Err(Error::Interrupted);
        }
        Ok(bytes)
    }
}

async fn connect(
    factory: &PeerConnectionFactory,
    fixture: &Fixture,
    target: &Keys,
    disconnect: bool,
) -> (Endpoint, Endpoint, Permission) {
    let lease = || Permission::new(fixture.binding.clone(), Instant::now(), TTL_MS).unwrap();
    let rx = lease();
    let (sender, offer) = Pending::start(factory, None, lease(), &fixture.key, None)
        .await
        .unwrap();
    let (receiver, answer) = Pending::start(factory, None, rx.clone(), target, Some(&offer))
        .await
        .unwrap();
    let (source, sink) = tokio::try_join!(sender.finish(Some(&answer)), receiver.finish(None)).unwrap();
    let endpoint = |channel, disconnect| Endpoint {
        channel: Some(channel),
        disconnect,
        sent: 0,
    };
    (endpoint(source, disconnect), endpoint(sink, false), rx)
}

fn noise(fixture: &mut Fixture) -> Upload {
    let mut recording = Recording::start(fixture.dir.path(), "Шум", "test", SystemTime::now()).unwrap();
    let folder = recording.folder().to_owned();
    recording.participant_joined("a", "Тест", Duration::ZERO).unwrap();
    let mut seed = 47u32;
    let mut samples = vec![0i16; 48_000];
    for second in 0..60 {
        for sample in &mut samples {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let [_, _, lo, hi] = seed.to_le_bytes();
            *sample = i16::from_le_bytes([lo, hi]);
        }
        recording.write("a", &samples, Duration::from_secs(second)).unwrap();
    }
    recording
        .finish(Duration::from_secs(60), Status::Complete, None)
        .unwrap();
    let (manifest, bundle) = Bundle::prepare(&folder, &HashSet::from(["a".into()])).unwrap();
    let binding = &mut fixture.binding;
    binding.recording_id = manifest.recording_id;
    binding.input_hash = bundle.input_hash().unwrap();
    binding.bytes = bundle.tracks[0].bytes;
    assert!(binding.bytes > (BLOCK_BYTES + PART * frame::WINDOW) as u64);
    Upload::new(bundle).unwrap()
}

#[tokio::test]
#[ignore = "Два локальных узла WebRTC, синтетический FLAC и принудительное закрытие канала"]
async fn webrtc_disconnect_mid_block_resumes_without_resending_the_saved_block() {
    let mut f = Fixture::new(1);
    let target = Keys::generate();
    f.binding.target.keys = target.public();
    let source = noise(&mut f);
    let map = parse(&f.binding, &source.description).unwrap();
    let factory = PeerConnectionFactory::default();
    let mut download = Download::default();
    let cancel = AtomicBool::default();
    for disconnect in [true, false] {
        if !disconnect {
            f.binding.transfer_id = "reconnected".into();
            f.binding.challenge = "1".repeat(64);
        }
        let signature = f.binding.sign_inventory(&f.key, &source.description).unwrap();
        let (mut tx, mut rx, permission) = connect(&factory, &f, &target, disconnect).await;
        let (sent, received) = tokio::join!(
            protocol::upload(&mut tx, &source, &map, &signature, &f.binding.input_hash),
            download.run(&mut rx, f.dir.path(), &permission, &cancel, u64::MAX),
        );
        if disconnect {
            assert!(tx.channel.is_none());
            assert_eq!(sent, Err(Error::Interrupted));
            assert_eq!(received.err(), Some(Error::Interrupted));
            assert_eq!(tx.sent, BLOCK_BYTES + PART * frame::WINDOW);
            assert_eq!(download.saved(), BLOCK_BYTES as u64);
            assert_eq!(f.files(), 1);
        } else {
            sent.unwrap();
            let output = received.unwrap();
            assert_eq!(tx.sent as u64, f.binding.bytes - BLOCK_BYTES as u64);
            let mut bytes = Vec::new();
            output.0.stream(0, &mut bytes, &cancel).unwrap();
            assert_eq!(sha(&bytes), map.tracks[0].sha256);
            drop(output);
            assert_eq!(f.files(), 0);
        }
    }
}
