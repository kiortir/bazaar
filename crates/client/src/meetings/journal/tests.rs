use std::time::{Duration, SystemTime};

use kiotalk_core::recording::manifest::Status;

use super::*;

fn start(root: &Path, journal: &Journal) -> Recording {
    let mut recording = Recording::start(root, "тест", "room", SystemTime::UNIX_EPOCH).unwrap();
    let entry = journal.entry(&recording, "server", "room", Some("sid".into()), 0);
    journal.remember(&entry).unwrap();
    recording.participant_joined("a", "Анна", Duration::ZERO).unwrap();
    recording
}

#[test]
fn a_restart_recovers_only_known_files_for_the_current_profile() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let profile = || Journal::new(root, "service", "a");
    let journal = profile();
    let recording = start(root, &journal);
    let id = recording.manifest().recording_id.clone();
    assert_eq!(profile().recover().unwrap()[0].verified_duration_ms, None);
    recording
        .finish(Duration::from_secs(2), Status::Complete, None)
        .unwrap();
    drop(journal);
    let recovered = profile().recover().unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].recording_id, id);
    assert_eq!(recovered[0].verified_duration_ms, Some(2000));
    assert_eq!(profile().with_registration(true).read_entries(true).unwrap().len(), 0);
    assert_eq!(profile().recover().unwrap(), recovered);
    assert_eq!(Journal::new(root, "other", "a").recover().unwrap().len(), 0);
    assert_eq!(Journal::new(root, "service", "b").recover().unwrap().len(), 0);
    fs::remove_file(recovered[0].folder.join("sealed.json")).unwrap();
    assert_eq!(profile().recover().unwrap()[0].verified_duration_ms, None);
}

#[test]
#[cfg(windows)]
fn author_can_restore_after_a_crash_before_the_first_receipt_without_rewriting_the_original() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let journal = Journal::new(root, "service", "a").with_registration(true);
    let mut recording = Recording::start(root, "Зал", "server-room", SystemTime::UNIX_EPOCH).unwrap();
    let entry = journal.entry(&recording, "server", "room", Some("sid".into()), 0);
    journal.remember(&entry).unwrap();
    recording.participant_joined("a", "Анна", Duration::ZERO).unwrap();
    recording.write("a", &[1; 480], Duration::ZERO).unwrap();
    recording
        .finish(Duration::from_millis(10), Status::Complete, None)
        .unwrap();
    let id = &entry.recording_id;
    let restore =
        |who: &str, parent: &Path, cancel: bool| journal.restore_meeting(who, "meeting", id, parent, &cancel.into());
    assert!(restore("a", root, false).is_err());
    fs::remove_file(entry.folder.join("sealed.json")).unwrap();
    assert!(restore("b", root, false).is_err());
    assert!(restore("a", &entry.folder, false).is_err());
    assert!(restore("a", root, true).is_err());
    assert_eq!(journal.recover().unwrap()[0].folder, entry.folder);
    let copy = restore("a", root, false).unwrap();
    assert_eq!(restore("a", root, false).unwrap(), copy);
    let reopened = Journal::new(root, "service", "a");
    let pending = reopened.read_entries(true).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].folder, copy);
    assert_eq!(pending[0].restored_for.as_deref(), Some("meeting"));
    assert_eq!(seal::open(&copy).unwrap().recording_id, *id);
    assert!(!entry.folder.join("sealed.json").exists());
}

#[test]
fn crashes_and_substituted_directories_do_not_produce_verified_jobs() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let journal = Journal::new(root, "service", "a");
    let first = start(root, &journal);
    let folder = first.folder().to_path_buf();
    drop(first);
    let second = start(root, &journal);
    let other = second.folder().to_path_buf();
    second.finish(Duration::from_secs(1), Status::Complete, None).unwrap();
    fs::rename(&folder, root.join("incomplete")).unwrap();
    fs::rename(other, folder).unwrap();
    fs::write(journal.directory.join("broken.json"), b"{").unwrap();
    let recovered = journal.recover().unwrap();
    assert_eq!(recovered.len(), 2);
    assert!(recovered.iter().all(|entry| entry.verified_duration_ms.is_none()));
}
