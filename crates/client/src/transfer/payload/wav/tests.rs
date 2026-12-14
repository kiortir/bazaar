use super::super::tests::Script;
use super::*;
use kiotalk_core::recording::{Recording, manifest::Status};
use kiotalk_publication::{
    registration::Keys,
    transfer::{Party, Purpose, TTL_MS},
};
use std::{
    fs,
    time::{Duration, Instant, SystemTime},
};

struct Sample {
    root: tempfile::TempDir,
    source: Source,
    binding: Binding,
    key: Keys,
}
impl Sample {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut rec = Recording::start(root.path(), "Встреча", "team-room", SystemTime::UNIX_EPOCH).unwrap();
        rec.participant_joined("a", "Анна", Duration::ZERO).unwrap();
        rec.write("a", &[1234; 480], Duration::ZERO).unwrap();
        let path = rec.folder().to_owned();
        rec.finish(Duration::from_millis(10), Status::Complete, None).unwrap();
        let m = seal::open(&path).unwrap();
        let cancel = AtomicBool::default();
        let fp = original::fingerprint(&path, &m.recording_id, &cancel).unwrap();
        let source = Source::inspect(&path, &m.recording_id, &fp.sha256, &cancel).unwrap();
        let key = Keys::generate();
        let binding = Binding {
            purpose: Purpose::Original {
                grant_id: "a".repeat(64),
                download_id: "b".repeat(64),
            },
            service: "https://test".into(),
            server_id: "s".into(),
            meeting_id: "m".into(),
            transfer_id: "x".into(),
            challenge: "0".repeat(64),
            job_id: String::new(),
            revision: 0,
            fence: 0,
            input_hash: fp.sha256,
            recording_id: m.recording_id,
            duration_ms: m.duration_ms,
            tracks: 1,
            bytes: fp.bytes,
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
            root,
            source,
            binding,
            key,
        }
    }

    fn dest(&self) -> PathBuf {
        location(self.root.path(), "https://test", "b", "m")
    }

    fn script(&self) -> (Permission, Script) {
        let permission = Permission::new(self.binding.clone(), Instant::now(), TTL_MS).unwrap();
        let map = &self.source.description;
        let proof = self.binding.sign_inventory(&self.key, map).unwrap();
        let mut script = Script::default();
        let data = fs::read(&self.source.paths[0]).unwrap();
        script.input.extend([
            encode(Kind::Start, ROOT, number(map.len()).unwrap(), &proof).unwrap(),
            encode(Kind::Map, ROOT, 0, map).unwrap(),
            encode(Kind::Data, Position::default(), 0, &data).unwrap(),
        ]);
        (permission, script)
    }

    async fn receive(&self) -> (Permission, Inventory, Disk) {
        let (p, mut s) = self.script();
        let progress = AtomicU64::default();
        let (map, disk) = receive(&mut s, &p, self.root.path(), u64::MAX, &progress, &mut None)
            .await
            .unwrap();
        assert_eq!(progress.load(Ordering::Acquire), self.binding.bytes);
        assert_eq!(s.sent.last(), Some(&(Kind::Stored, Position::default())));
        (p, map, disk)
    }
}

#[tokio::test]
async fn corrupted_interrupted_or_oversized_data_is_never_acknowledged() {
    let f = Sample::new();
    for error in [Error::Space, Error::Corrupt, Error::Interrupted] {
        let (p, mut s) = f.script();
        let quota = match error {
            Error::Space => 1,
            Error::Corrupt => {
                *s.input.back_mut().unwrap().last_mut().unwrap() ^= 1;
                u64::MAX
            }
            _ => {
                s.input.pop_back();
                u64::MAX
            }
        };
        let progress = AtomicU64::default();
        let result = receive(&mut s, &p, f.root.path(), quota, &progress, &mut None).await;
        assert_eq!(result.err(), Some(error));
        assert!(s.sent.iter().all(|(k, _)| *k != Kind::Stored));
        assert_eq!(progress.load(Ordering::Acquire), 0);
        assert!(!f.dest().exists());
        assert_eq!(
            fs::read_dir(f.root.path().join("transfers")).map_or(0, Iterator::count),
            0
        );
    }
}

#[test]
fn recipient_rejects_paths_from_sender_and_processing_permissions() {
    let mut f = Sample::new();
    f.source.map.validate(&f.binding).unwrap();
    let mut job = f.binding.clone();
    job.purpose = Purpose::Processing;
    assert_eq!(f.source.map.validate(&job), Err(Error::Inventory));
    f.source.map.manifest.participants[0].file = "../outside.wav".into();
    assert_eq!(f.source.map.validate(&f.binding), Err(Error::Inventory));
}

#[tokio::test]
async fn cancelled_revoked_or_substituted_original_is_not_published() {
    let mut f = Sample::new();
    for error in [Error::Cancelled, Error::Denied, Error::Corrupt] {
        if error == Error::Corrupt {
            f.binding.input_hash = "e".repeat(64);
        }
        let (p, map, disk) = f.receive().await;
        if error == Error::Denied {
            p.revoke();
        }
        let result = copy::assemble(&f.dest(), &p, &map, disk, &AtomicBool::new(error == Error::Cancelled));
        assert_eq!(result.err(), Some(error));
        assert!(!f.dest().exists());
        assert_eq!(fs::read_dir(f.root.path().join("originals")).unwrap().count(), 0);
    }
}

#[tokio::test]
async fn cleanup_preserves_active_and_saved_copies_and_never_replaces_a_finished_recording() {
    let f = Sample::new();
    let root = f.root.path();
    let dest = f.dest();
    assert_ne!(dest, location(root, "https://test", "a", "m"));
    assert_ne!(dest, location(root, "https://other", "b", "m"));
    let cancel = AtomicBool::default();
    let (p, map, disk) = f.receive().await;
    let staged = copy::assemble(&dest, &p, &map, disk, &cancel).unwrap();
    let dead = root
        .join("originals")
        .join(format!("kt-wav-{}.partial", "a".repeat(24)));
    fs::create_dir(&dead).unwrap();
    fs::write(dead.join(".writing"), []).unwrap();
    fs::write(dead.join("track-0000.wav"), [1]).unwrap();
    cleanup(root).unwrap();
    assert!(!dead.exists());
    assert!(!dest.exists());
    let pending = staged.checkpoint(&"a".repeat(64), &"b".repeat(64)).unwrap();
    assert!(!dest.exists());
    assert!(Pending::open(&dest).is_err());
    drop(pending);
    cleanup(root).unwrap();
    let recovered = Pending::open(&dest).unwrap();
    assert_eq!(recovered.grant, "a".repeat(64));
    assert_eq!(recovered.download, "b".repeat(64));
    recovered.publish().unwrap();
    cleanup(root).unwrap();
    let (p, map, disk) = f.receive().await;
    assert_eq!(
        copy::assemble(&dest, &p, &map, disk, &cancel).err(),
        Some(Error::Storage)
    );
    assert_eq!(
        original::fingerprint(&dest, &f.binding.recording_id, &cancel)
            .unwrap()
            .sha256,
        f.binding.input_hash
    );
}

#[tokio::test]
async fn lost_block_receipt_allows_resume_only_for_same_authorization() {
    for switched in [false, true] {
        let mut f = Sample::new();
        let (lease, mut s) = f.script();
        s.lose_ack = true;
        let progress = AtomicU64::default();
        let mut partial = None;
        let first = receive(&mut s, &lease, f.root.path(), u64::MAX, &progress, &mut partial).await;
        assert_eq!(first.err(), Some(Error::Interrupted));
        assert_eq!(progress.load(Ordering::Acquire), f.binding.bytes);
        lease.disconnect();
        f.binding.challenge = "2".repeat(64);
        f.binding.transfer_id = "another".into();
        if switched {
            f.binding.purpose = Purpose::Original {
                grant_id: "a".repeat(64),
                download_id: "c".repeat(64),
            };
        }
        let (next, mut s) = f.script();
        s.input.pop_back();
        let result = receive(&mut s, &next, f.root.path(), u64::MAX, &progress, &mut partial).await;
        if switched {
            assert_eq!(result.err(), Some(Error::Denied));
        } else {
            let (map, disk) = result.unwrap();
            assert!(s.sent.iter().all(|(kind, _)| *kind != Kind::Request));
            copy::assemble(&f.dest(), &next, &map, disk, &AtomicBool::default())
                .unwrap()
                .checkpoint(&"a".repeat(64), &"b".repeat(64))
                .unwrap()
                .publish()
                .unwrap();
        }
        assert!(partial.is_none());
    }
}
