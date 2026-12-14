//! Синтетическая проверка для scripts/asr-probe.ps1. Только явный запуск на стенде.
#[cfg(windows)]
mod probe {
    mod meeting;
    use std::{
        collections::HashSet,
        env, fs,
        io::Write,
        path::Path,
        sync::atomic::{AtomicBool, Ordering},
        time::{Duration, Instant, SystemTime},
    };

    use anyhow::{Result, ensure};
    use kiotalk_asr::{
        bundle::Bundle,
        process::{Error, Worker},
        protocol::{Backend, Code, Language, Model},
    };
    use kiotalk_core::{
        recording::{Recording, manifest::Status},
        transcript::{self, Engine, Revision, Transcript, assemble},
    };
    use kiotalk_publication::{Assignment, Device, Header, Publication, Roster};

    fn deliver(text: &Transcript, count: usize) -> Result<Transcript> {
        let devices: Vec<_> = (0..count)
            .map(|i| Device::generate("local".into(), format!("person-{i}"), format!("pc-{i}")))
            .collect();
        let author = &devices[0];
        let reader = &devices[1];
        let accounts: HashSet<_> = devices.iter().map(|d| d.public().account_id.clone()).collect();
        let roster = Roster {
            server_id: "local".into(),
            meeting_id: "probe".into(),
            version: 1,
            present: accounts.clone(),
            members: accounts,
            active: devices.iter().map(|d| d.public().clone()).collect(),
        };
        let assignment = Assignment {
            author_id: "person-0".into(),
            performer: author.public().clone(),
            header: Header {
                format_version: 1,
                meeting_id: "probe".into(),
                server_id: "local".into(),
                revision: text.revision.revision,
                input_hash: text.revision.input_hash.clone(),
                job_id: "job".into(),
                fence: 1,
                device_id: "pc-0".into(),
                recording_id: text.recording_id.clone(),
                performer_id: "person-0".into(),
                signing_key_id: author.public().signing_key_id(),
                roster_version: 1,
            },
        };
        let start = Instant::now();
        let stored = serde_json::to_vec(&author.publish(&assignment, &roster, text)?)?;
        let publication: Publication = serde_json::from_slice(&stored)?;
        publication.verify(&assignment, &roster)?;
        let sealed = start.elapsed();
        let start = Instant::now();
        let delivery = publication.for_device(&roster, reader.public())?;
        let opened = reader.open(&assignment, &delivery)?;
        writeln!(
            std::io::stdout(),
            "seal_verify={sealed:?} read={:?} publication_bytes={}",
            start.elapsed(),
            stored.len()
        )?;
        ensure!(serde_json::to_vec(text)? == serde_json::to_vec(&opened)?);
        Ok(opened)
    }

    fn phrase(folder: &Path, number: usize) -> Result<Vec<i16>> {
        let data = fs::read(folder.join(format!("fixtures/{number}.wav")))?;
        // System.Speech сохраняет 18-байтный блок fmt с нулевым cbSize.
        ensure!(
            data.len() > 46
                && data[20..24] == [1, 0, 1, 0]
                && data[24..28] == 48_000u32.to_le_bytes()
                && data[34..38] == [16, 0, 0, 0]
                && &data[38..42] == b"data"
        );
        Ok(data[46..]
            .chunks_exact(2)
            .map(|p| i16::from_le_bytes([p[0], p[1]]))
            .collect())
    }

    fn record(parent: &Path, root: &Path) -> Result<(kiotalk_core::recording::manifest::Manifest, Bundle)> {
        let mut recording = Recording::start(parent, "Проверка", "room", SystemTime::now())?;
        let path = recording.folder().to_owned();
        let mut finish = Duration::ZERO;
        let mut accounts = HashSet::new();
        for (i, samples) in [phrase(root, 0)?, phrase(root, 1)?, vec![0; 48_000 * 4]]
            .iter()
            .enumerate()
        {
            let id = format!("person-{i}");
            let start = Duration::from_millis(i as u64 * 1263);
            let end = start + Duration::from_millis((samples.len() as u64).div_ceil(48));
            recording.participant_joined(&id, &id, start)?;
            recording.write(&id, samples, start)?;
            recording.participant_left(&id, end)?;
            accounts.insert(id);
            finish = finish.max(end);
        }
        recording.finish(finish, Status::Complete, None)?;
        Ok(Bundle::prepare(&path, &accounts)?)
    }

    pub fn run() -> Result<()> {
        let root = env::current_dir()?.join("target/asr");
        let mut args = env::args().skip(1);
        let package = args.next().unwrap_or_else(|| "cpu".into());
        let backend: Backend = serde_json::from_value(package.clone().into())?;
        let model_name = args.next().unwrap_or_else(|| "base".into());
        let model = serde_json::from_value::<Model>(model_name.clone().into())?;
        let device = args.next().as_deref().unwrap_or("0").parse()?;
        let repeat: u64 = args.next().as_deref().unwrap_or("1").parse()?;
        let minutes: u64 = args.next().as_deref().unwrap_or("0").parse()?;
        ensure!(minutes <= 60);
        let temp = tempfile::tempdir()?;
        let (manifest, mut bundle) = if minutes == 0 {
            record(temp.path(), &root)?
        } else {
            meeting::prepare(temp.path(), &root, minutes)?
        };
        let input_hash = bundle.input_hash()?;
        let started = Instant::now();
        let exe = root.join(package).join("kiotalk-asr.exe");
        let mut worker = Worker::start(&exe, backend, model, device)?;
        writeln!(
            std::io::stdout(),
            "pid={} device={} model={model_name} startup={:?}",
            worker.pid(),
            worker.hello().device,
            started.elapsed()
        )?;
        for revision in 1..=repeat {
            let began = Instant::now();
            let mut results = Vec::new();
            for track in &mut bundle.tracks {
                let start = Instant::now();
                results.push(worker.recognize(track, Language::Ru, &AtomicBool::new(false), |_| {})?);
                writeln!(
                    std::io::stdout(),
                    "{} {} ms {} bytes {:?}",
                    track.account_id,
                    track.sample_count / 48,
                    track.bytes,
                    start.elapsed()
                )?;
            }
            let engine = Engine {
                model: model_name.clone(),
                build: worker.hello().build.clone(),
                language: transcript::Language::Ru,
                backend: match backend {
                    Backend::Cpu => transcript::Backend::Cpu,
                    Backend::Cuda => transcript::Backend::Cuda,
                    Backend::Vulkan => transcript::Backend::Vulkan,
                },
            };
            let transcript = assemble(
                &manifest,
                Revision {
                    server_id: "local".into(),
                    meeting_id: "probe".into(),
                    author_id: "person-0".into(),
                    performer_id: "person-0".into(),
                    revision,
                    input_hash: input_hash.clone(),
                    engine,
                },
                results,
            )?;
            writeln!(std::io::stdout(), "recognition={:?}", began.elapsed())?;
            let opened = deliver(&transcript, bundle.tracks.len())?;
            if minutes > 0 {
                meeting::score(&root, &opened, minutes)?;
                continue;
            }
            let mut heard = HashSet::new();
            for s in opened.segments {
                writeln!(
                    std::io::stdout(),
                    "{} [{}–{}] {}",
                    s.account_id,
                    s.start_ms,
                    s.end_ms,
                    s.text
                )?;
                heard.insert(s.account_id);
            }
            ensure!(
                heard == HashSet::from(["person-0".to_owned(), "person-1".to_owned()]),
                "Ожидались две дорожки с речью и одна без речи"
            );
        }
        if minutes > 0 {
            return Ok(());
        }
        check_cancel(worker, bundle, &exe, backend, model, device)
    }

    fn check_cancel(
        mut worker: Worker,
        mut bundle: Bundle,
        exe: &Path,
        backend: Backend,
        model: Model,
        device: u16,
    ) -> Result<()> {
        let cancel = AtomicBool::new(false);
        let track = bundle
            .tracks
            .iter_mut()
            .find(|t| t.account_id == "person-0")
            .ok_or_else(|| anyhow::anyhow!("нет дорожки для отмены"))?;
        let result = worker.recognize(track, Language::Ru, &cancel, |_| cancel.store(true, Ordering::Relaxed));
        ensure!(matches!(result, Err(Error::Worker(Code::Cancelled))), "Ошибка отмены");
        drop(worker);
        let limited = Worker::start_limited(
            exe,
            backend,
            model,
            device,
            Some(96 * 1024 * 1024),
            &AtomicBool::new(false),
        );
        ensure!(
            matches!(limited, Err(Error::Worker(Code::OutOfMemory))),
            "Не обнаружена нехватка памяти"
        );
        writeln!(std::io::stdout(), "publication=ok cancel=ok memory_limit=ok")?;
        Ok(())
    }
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    probe::run()
}

#[cfg(not(windows))]
fn main() {}
