//! По умолчанию протокол проверяется без сети и реальных устройств.
//! Для отдельной проверки переподключения нужны два локальных узла WebRTC.
mod reconnect;
use super::*;
use frame::{PART, encode};
use kiotalk_asr::bundle::BLOCK_BYTES;
use kiotalk_publication::{
    registration::Keys,
    transfer::{Party, TTL_MS},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{collections::VecDeque, fs, time::Instant};

#[derive(Default)]
pub(super) struct Script {
    pub(super) input: VecDeque<Vec<u8>>,
    pub(super) sent: Vec<(Kind, Position)>,
    pub(super) lose_ack: bool,
}

impl Script {
    fn record(&mut self, data: &[u8]) -> Result<()> {
        let frame = Frame::parse(data)?;
        self.sent.push((frame.kind, frame.pos));
        if self.lose_ack && frame.kind == Kind::Stored {
            return Err(Error::Interrupted);
        }
        Ok(())
    }
}

impl protocol::Wire for Script {
    fn send(&mut self, data: &[u8]) -> impl Future<Output = Result<()>> + Send {
        std::future::ready(self.record(data))
    }

    fn receive(&mut self) -> impl Future<Output = Result<Vec<u8>>> + Send {
        std::future::ready(self.input.pop_front().ok_or(Error::Interrupted))
    }
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

struct Fixture {
    dir: tempfile::TempDir,
    key: Keys,
    binding: Binding,
    data: Vec<u8>,
    description: Vec<u8>,
}

impl Fixture {
    fn new(bytes: usize) -> Self {
        let key = Keys::generate();
        let data = vec![0xab; bytes];
        let hashes = data.chunks(BLOCK_BYTES).map(sha).collect::<Vec<_>>();
        let inventory: Bundle<()> = serde_json::from_value(json!({
            "format_version":1,"recording_id":"r","duration_ms":60000,"codec":"flac_s16_mono_16000",
            "tracks":[{"track_id":"t","account_id":"a","offset_samples":0,"sample_count":2_880_000,
            "bytes":bytes,"sha256":sha(&data),"block_hashes":hashes}]
        }))
        .unwrap();
        let description = inventory.description().unwrap();
        let binding = Binding {
            purpose: kiotalk_publication::transfer::Purpose::Processing,
            service: "https://test".into(),
            server_id: "s".into(),
            meeting_id: "m".into(),
            transfer_id: "x".into(),
            challenge: "0".repeat(64),
            job_id: "job".into(),
            revision: 1,
            fence: 1,
            input_hash: sha(&description),
            recording_id: "r".into(),
            duration_ms: 60000,
            tracks: 1,
            bytes: bytes as u64,
            source: Party {
                account_id: "a".into(),
                keys: key.public(),
            },
            target: Party {
                account_id: "b".into(),
                keys: Keys::generate().public(),
            },
        };
        Self {
            dir: tempfile::tempdir().unwrap(),
            key,
            binding,
            data,
            description,
        }
    }

    fn prepare(&self, skip: usize) -> (Permission, Script) {
        let permission = Permission::new(self.binding.clone(), Instant::now(), TTL_MS).unwrap();
        let proof = self.binding.sign_inventory(&self.key, &self.description).unwrap();
        let mut s = Script::default();
        let start = Position::default();
        s.input.push_back(
            encode(
                Kind::Start,
                start,
                u32::try_from(self.description.len()).unwrap(),
                &proof,
            )
            .unwrap(),
        );
        s.input
            .push_back(encode(Kind::Map, start, 0, &self.description).unwrap());
        for (n, block) in self.data.chunks(BLOCK_BYTES).enumerate().skip(skip) {
            let pos = Position {
                track: 0,
                block: u32::try_from(n).unwrap(),
            };
            for (i, part) in block.chunks(PART).enumerate() {
                s.input
                    .push_back(encode(Kind::Data, pos, u32::try_from(i * PART).unwrap(), part).unwrap());
            }
        }
        (permission, s)
    }

    fn files(&self) -> usize {
        fs::read_dir(self.dir.path().join("transfers")).map_or(0, Iterator::count)
    }
}

#[tokio::test]
async fn lost_ack_resumes_from_receiver_and_unaligned_tail_is_verified() {
    let mut f = Fixture::new(BLOCK_BYTES + 7);
    let progress = Arc::new(AtomicU64::new(0));
    let mut rx = Download::tracking(progress.clone());
    let cancel = AtomicBool::default();
    let (lease, mut s) = f.prepare(0);
    s.lose_ack = true;
    assert!(matches!(
        rx.run(&mut s, f.dir.path(), &lease, &cancel, u64::MAX).await,
        Err(Error::Interrupted)
    ));
    assert_eq!(rx.saved(), BLOCK_BYTES as u64);
    assert_eq!(progress.load(Ordering::Acquire), BLOCK_BYTES as u64);
    cleanup(f.dir.path()).unwrap();
    assert_eq!(f.files(), 1);
    f.binding.transfer_id = "replacement".into();
    f.binding.challenge = "1".repeat(64);
    let (lease, mut s) = f.prepare(1);
    let output = rx.run(&mut s, f.dir.path(), &lease, &cancel, u64::MAX).await.unwrap();
    assert_eq!(s.sent[0], (Kind::Request, Position { track: 0, block: 1 }));
    assert_eq!(s.sent.len(), 3);
    assert_eq!(output.inventory().unwrap().input_hash().unwrap(), f.binding.input_hash);
    let mut audio = Vec::new();
    output.0.stream(0, &mut audio, &cancel).unwrap();
    assert_eq!(audio, f.data);
    drop(output);
    assert_eq!(f.files(), 0);
}

#[tokio::test]
async fn mid_block_disconnect_discards_incomplete_frame_and_no_ack_is_sent() {
    let f = Fixture::new(BLOCK_BYTES + 1);
    let (lease, mut s) = f.prepare(0);
    s.input.truncate(64);
    let mut rx = Download::default();
    let cancel = AtomicBool::default();
    assert!(matches!(
        rx.run(&mut s, f.dir.path(), &lease, &cancel, u64::MAX).await,
        Err(Error::Interrupted)
    ));
    assert!(!s.sent.iter().any(|(kind, _)| *kind == Kind::Stored));
    assert_eq!(rx.saved(), 0);
    let (lease, mut s) = f.prepare(0);
    cancel.store(true, Ordering::Release);
    assert!(matches!(
        rx.run(&mut s, f.dir.path(), &lease, &cancel, u64::MAX).await,
        Err(Error::Cancelled)
    ));
    assert_eq!(f.files(), 0);
}

#[tokio::test]
async fn changing_attempt_cannot_reuse_confirmed_bytes() {
    let mut f = Fixture::new(99);
    let mut rx = Download::default();
    let cancel = AtomicBool::default();
    let (lease, mut s) = f.prepare(0);
    s.lose_ack = true;
    assert!(rx.run(&mut s, f.dir.path(), &lease, &cancel, u64::MAX).await.is_err());
    assert_eq!(rx.saved(), 99);
    f.binding.fence += 1;
    let (lease, mut s) = f.prepare(1);
    assert!(matches!(
        rx.run(&mut s, f.dir.path(), &lease, &cancel, u64::MAX).await,
        Err(Error::Denied)
    ));
    assert_eq!(f.files(), 0);
}

#[tokio::test]
async fn signature_quota_block_and_header_are_checked_before_confirmation() {
    let f = Fixture::new(96);
    for (expected, packet, offset) in [
        (Error::Inventory, 0, 16),
        (Error::Space, 0, 0),
        (Error::Corrupt, 2, 16),
        (Error::Frame, 2, 13),
    ] {
        let (lease, mut s) = f.prepare(0);
        let quota = if expected == Error::Space {
            96
        } else {
            s.input[packet][offset] ^= 1;
            u64::MAX
        };
        let result = Download::default()
            .run(&mut s, f.dir.path(), &lease, &AtomicBool::default(), quota)
            .await;
        assert_eq!(result.err(), Some(expected));
        assert!(!s.sent.iter().any(|(k, _)| *k == Kind::Stored));
        assert_eq!(f.files(), 0);
    }
}

#[test]
fn startup_leaves_other_names_and_subdirectories_untouched() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("transfers");
    fs::create_dir(&path).unwrap();
    let temp = path.join(format!("kt-block-{}.partial", "Z".repeat(24)));
    fs::write(&temp, b"orphan").unwrap();
    fs::write(path.join("saved.wav"), b"keep").unwrap();
    fs::create_dir(path.join(format!("kt-block-{}.partial", "A".repeat(24)))).unwrap();
    cleanup(root.path()).unwrap();
    assert!(!temp.exists());
    assert_eq!(fs::read_dir(path).unwrap().count(), 2);
}

#[tokio::test]
async fn explicit_revocation_or_expiry_removes_an_idle_copy_even_after_renewal() {
    for revoked in [false, true] {
        let f = Fixture::new(100);
        let (lease, mut s) = f.prepare(0);
        let mut rx = Download::default();
        let cancel = AtomicBool::default();
        let result = rx.run(&mut s, f.dir.path(), &lease, &cancel, u64::MAX).await.unwrap();
        assert_eq!(f.files(), 1);
        if revoked {
            lease.revoke();
        } else {
            lease.renew(&f.binding, Instant::now(), 100).unwrap();
            lease.disconnect();
        }
        tokio::time::timeout(Duration::from_secs(3), async {
            while f.files() != 0 {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(result.inventory().err(), Some(Error::Denied));
        let mut bytes = Vec::new();
        assert_eq!(result.0.stream(0, &mut bytes, &cancel), Err(Error::Denied));
        assert_eq!(bytes.len(), 0);
    }
}

#[test]
fn frame_limits_include_the_header_and_length_must_match_exactly() {
    let pos = Position::default();
    assert_eq!(encode(Kind::Data, pos, 0, &vec![0; PART + 1]), Err(Error::Frame));
    let mut packet = encode(Kind::Data, pos, 0, &vec![1; PART]).unwrap();
    assert_eq!(packet.len(), crate::transfer::direct::FRAME);
    assert_eq!(Frame::parse(&packet).unwrap().payload.len(), PART);
    packet.pop();
    assert!(Frame::parse(&packet).is_err());
}

#[test]
fn disk_rejects_modified_ciphertext_and_never_appends_a_duplicate() {
    use std::io::{Read, Seek, Write};
    use zeroize::Zeroizing;
    let f = Fixture::new(128);
    let map = parse(&f.binding, &f.description).unwrap();
    let mut disk = disk::Disk::create(f.dir.path(), &map, u64::MAX).unwrap();
    let pos = Position::default();
    for _ in 0..2 {
        disk.write(pos, Zeroizing::new(f.data.clone())).unwrap();
    }
    assert_eq!(disk.bytes, 128);
    assert_eq!(*disk.read(pos).unwrap(), f.data);
    let file = disk.file_for_test();
    file.rewind().unwrap();
    let mut stored = Vec::new();
    file.read_to_end(&mut stored).unwrap();
    assert_eq!(stored.len(), 128 + 16);
    assert_ne!(stored[..128], f.data);
    file.rewind().unwrap();
    file.write_all(&[stored[0] ^ 1]).unwrap();
    assert_eq!(disk.read(pos).err(), Some(Error::Corrupt));
}
