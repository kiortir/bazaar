//! Локальный путь проходит без входа, службы и каталога общих встреч.
use kiotalk_asr::{
    bundle::Bundle,
    process::Worker,
    protocol::{Backend, Language, Model},
};
use kiotalk_core::{
    recording::{
        Recording,
        local::{Import, Kind},
        manifest::Status,
        seal,
    },
    transcript::{self, Engine, Revision},
};
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

#[test]
#[ignore = "Проверенный модуль распознавания CPU"]
fn old_folder_is_recognized_offline_without_altering_or_registering_it() {
    let Some(exe) = std::env::var_os("KIOTALK_ASR_TEST_EXE") else {
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let mut rec = Recording::start(root.path(), "Архив", "old-room", SystemTime::UNIX_EPOCH).unwrap();
    let late = Duration::from_secs(2);
    rec.participant_joined("a", "Анна", late).unwrap();
    rec.write("a", &vec![0; 48000], late).unwrap();
    let src = rec.folder().to_owned();
    rec.finish(Duration::from_secs(3), Status::Complete, None).unwrap();
    let original = seal::open(&src).unwrap();
    let file = &original.participants[0].file;
    let wav = fs::read(src.join(file)).unwrap();
    let manifest = serde_json::to_vec(&serde_json::json!({
        "format_version":1,"room":"old-room","status":"complete","audio":original.audio,
        "started_at":"2020-02-01T10:00:00Z","ended_at":"2020-02-01T10:00:03Z",
        "participants":[{"file":file,"identity":"a","name":"Анна","joined_at":"2020-02-01T10:00:02Z"}]
    }))
    .unwrap();
    fs::remove_file(src.join("sealed.json")).unwrap();
    fs::write(src.join("manifest.json"), &manifest).unwrap();
    let import = Import::open(&src).unwrap();
    assert_eq!(import.kind(), Kind::Legacy);
    let cancel = false.into();
    let (m, mut input) = Bundle::prepare_local(import, &cancel).unwrap();
    assert!(input.matches(&m));
    assert_eq!(input.tracks[0].offset_samples, 96000);
    let mut worker = Worker::start(Path::new(&exe), Backend::Cpu, Model::Base, 0).unwrap();
    let track = worker
        .recognize(&mut input.tracks[0], Language::Ru, &cancel, |_| {})
        .unwrap();
    let revision = Revision {
        meeting_id: m.recording_id.clone(),
        server_id: "local".into(),
        revision: 1,
        author_id: "local".into(),
        performer_id: "local".into(),
        input_hash: input.input_hash().unwrap(),
        engine: Engine {
            build: worker.hello().build.clone(),
            model: "base".into(),
            backend: transcript::Backend::Cpu,
            language: transcript::Language::Ru,
        },
    };
    let text = transcript::assemble(&m, revision, vec![track]).unwrap();
    text.validate().unwrap();
    assert!(text.segments.iter().all(|s| s.start_ms >= 2000));
    assert_eq!(fs::read(src.join("manifest.json")).unwrap(), manifest);
    assert_eq!(fs::read(src.join(file)).unwrap(), wav);
    assert!(!src.join("sealed.json").exists());
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}
