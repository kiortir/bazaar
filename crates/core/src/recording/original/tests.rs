use super::*;
use crate::recording::{Recording, manifest::Status};
use std::{
    fs,
    path::PathBuf,
    time::{Duration, SystemTime},
};

fn meeting(dir: &Path) -> PathBuf {
    let mut rec = Recording::start(dir, "Встреча", "team-room", SystemTime::UNIX_EPOCH).unwrap();
    rec.participant_joined("anna", "Анна", Duration::ZERO).unwrap();
    let joined = Duration::from_micros(2_000_500);
    rec.participant_joined("boris", "Борис", joined).unwrap();
    let mut pcm = vec![0; 480];
    pcm[24] = 1234;
    rec.write("boris", &pcm, joined).unwrap();
    let folder = rec.folder().to_path_buf();
    rec.finish(Duration::from_millis(2011), Status::Complete, None).unwrap();
    folder
}

#[test]
fn submillisecond_join_maps_an_impulse_back_to_meeting_time() {
    let dir = tempfile::tempdir().unwrap();
    let folder = meeting(dir.path());
    let manifest = seal::open(&folder).unwrap();
    let track = &manifest.participants[1].track_id;
    let clip = excerpt(&folder, &manifest, track, "boris", 2001, 2002).unwrap();
    assert_eq!(clip.len(), 96);
    assert_eq!(clip[..2], 1234i16.to_le_bytes());
    assert!(clip[2..].iter().all(|v| *v == 0));
    assert!(excerpt(&folder, &manifest, track, "anna", 2001, 2002).is_err());
    assert!(excerpt(&folder, &manifest, track, "boris", 0, 2000).is_err());
    assert!(excerpt(&folder, &manifest, track, "boris", 2001, 2012).is_err());
    assert_eq!(
        excerpt(&folder, &manifest, track, "boris", 2000, 2001).unwrap().len(),
        48
    );
}

#[test]
fn wav_identity_includes_pcm_even_when_the_header_and_seal_still_match() {
    let dir = tempfile::tempdir().unwrap();
    let folder = meeting(dir.path());
    let manifest = seal::open(&folder).unwrap();
    let cancel = AtomicBool::default();
    let before = fingerprint(&folder, &manifest.recording_id, &cancel).unwrap();
    assert_eq!(
        before.bytes,
        manifest
            .participants
            .iter()
            .map(|p| WAV_HEADER_BYTES + p.sample_count * 2)
            .sum::<u64>()
    );
    let path = folder.join(&manifest.participants[1].file);
    let mut samples = fs::read(&path).unwrap();
    samples[44] ^= 1;
    fs::write(path, samples).unwrap();
    let after = fingerprint(&folder, &manifest.recording_id, &cancel).unwrap();
    assert_eq!(after.bytes, before.bytes);
    assert_ne!(after.sha256, before.sha256);
    assert!(fingerprint(&folder, "different", &cancel).is_err());
    cancel.store(true, Ordering::Release);
    assert_eq!(
        fingerprint(&folder, &manifest.recording_id, &cancel)
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted
    );
}
