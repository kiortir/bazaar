//! Многочасовой объём звука без ожидания по часам. Пять говорящих и
//! один молчащий участник. В журнал попадают только численные результаты.
use super::{
    Bundle, Duration, HashSet, Instant, Path, Recording, Result, Status, SystemTime, Transcript, Write, ensure, fs,
    phrase,
};
use kiotalk_core::recording::manifest::Manifest;
use sha2::Digest;

const STARTS: [u64; 5] = [1, 5, 22, 34, 46];

fn reference(root: &Path) -> Result<Vec<String>> {
    let phrases: Vec<String> = serde_json::from_slice(&fs::read(root.join("fixtures/reference.json"))?)?;
    ensure!(!phrases.is_empty() && phrases.len() % STARTS.len() == 0);
    Ok(phrases)
}

fn lines<T>(phrases: &[T], minute: u64) -> &[T] {
    let groups = phrases.len() / STARTS.len();
    let first = usize::try_from(minute).unwrap_or_default() % groups * STARTS.len();
    &phrases[first..first + STARTS.len()]
}

pub(super) fn prepare(parent: &Path, root: &Path, minutes: u64) -> Result<(Manifest, Bundle)> {
    let began = Instant::now();
    let mut recording = Recording::start(parent, "Проверка", "room", SystemTime::now())?;
    let path = recording.folder().to_owned();
    let mut accounts = HashSet::new();
    let mut phrases = Vec::new();
    for i in 0..6 {
        let id = format!("person-{i}");
        recording.participant_joined(&id, &id, Duration::ZERO)?;
        accounts.insert(id);
    }
    let mut hash = sha2::Sha256::new();
    for (i, line) in reference(root)?.iter().enumerate() {
        let mut samples = phrase(root, i)?;
        let speaker = i % STARTS.len();
        ensure!(samples.len() <= usize::try_from(60 - STARTS[speaker])? * 48_000);
        if speaker == 4 {
            // Воспроизводимый тихий шум на одной из дорожек с речью.
            let mut seed = 5381u32;
            for sample in &mut samples {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *sample = sample.saturating_add(i16::try_from(seed >> 24)? - 128);
            }
        }
        hash.update(line.as_bytes());
        hash.update([0]);
        hash.update(samples.len().to_le_bytes());
        for sample in &samples {
            hash.update(sample.to_le_bytes());
        }
        phrases.push(samples);
    }
    writeln!(
        std::io::stdout(),
        "phrases={} corpus_sha256={:x}",
        phrases.len(),
        hash.finalize()
    )?;
    let mut frame = vec![0i16; 48_000];
    for second in 0..minutes * 60 {
        for (i, start) in STARTS.iter().copied().chain([60]).enumerate() {
            frame.fill(0);
            if let Some(samples) = lines(&phrases, second / 60).get(i)
                && let Some(offset) = (second % 60).checked_sub(start)
                && let Some(chunk) = samples.get(usize::try_from(offset)? * 48_000..)
            {
                let length = frame.len().min(chunk.len());
                frame[..length].copy_from_slice(&chunk[..length]);
            }
            recording.write(&format!("person-{i}"), &frame, Duration::from_secs(second))?;
        }
    }
    recording.finish(Duration::from_secs(minutes * 60), Status::Complete, None)?;
    let bytes: u64 = fs::read_dir(&path)?
        .map(|entry| {
            let item = entry?;
            if item.path().extension().is_some_and(|ext| ext == "wav") {
                return Ok(item.metadata()?.len());
            }
            Ok(0)
        })
        .sum::<std::io::Result<u64>>()?;
    writeln!(
        std::io::stdout(),
        "minutes={minutes} wav_bytes={bytes} generate={:?}",
        began.elapsed()
    )?;
    let start = Instant::now();
    let (manifest, bundle) = Bundle::prepare(&path, &accounts)?;
    ensure!(bundle.tracks.len() == 6 && bundle.tracks.iter().all(|t| t.sample_count == minutes * 60 * 48_000));
    let flac: u64 = bundle.tracks.iter().map(|t| t.bytes).sum();
    writeln!(std::io::stdout(), "flac_bytes={flac} prepare={:?}", start.elapsed())?;
    Ok((manifest, bundle))
}

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .replace('ё', "е")
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(|s| {
            match s {
                "10" => "десять",
                other => other,
            }
            .to_owned()
        })
        .collect()
}

fn errors(reference: &[String], recognized: &[String]) -> usize {
    let mut row: Vec<usize> = (0..=recognized.len()).collect();
    for (i, word) in reference.iter().enumerate() {
        let mut diag = row[0];
        row[0] = i + 1;
        for (j, got) in recognized.iter().enumerate() {
            let next = (diag + usize::from(word != got)).min(row[j].min(row[j + 1]) + 1);
            diag = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[recognized.len()]
}

pub(super) fn score(root: &Path, text: &Transcript, minutes: u64) -> Result<()> {
    let reference = reference(root)?;
    let mut total = 0;
    let mut edits = 0;
    for (i, start) in STARTS.iter().copied().map(Some).chain([None]).enumerate() {
        let id = format!("person-{i}");
        let mut actual = Vec::new();
        let mut first_in_minute = vec![None; usize::try_from(minutes)?];
        let mut segments = 0;
        for segment in text.segments.iter().filter(|s| s.account_id == id) {
            segments += 1;
            if let Some(slot) = first_in_minute.get_mut(usize::try_from(segment.start_ms / 60_000)?) {
                slot.get_or_insert(segment.start_ms % 60_000);
            }
            actual.extend(words(&segment.text));
        }
        let expected: Vec<_> = (0..minutes)
            .filter_map(|minute| lines(&reference, minute).get(i))
            .flat_map(|s| words(s))
            .collect();
        let count = errors(&expected, &actual);
        total += expected.len();
        edits += count;
        if let Some(second) = start {
            let mut deviations = first_in_minute
                .into_iter()
                .flatten()
                .map(|t| t.abs_diff(second * 1000))
                .collect::<Vec<_>>();
            deviations.sort_unstable();
            writeln!(
                std::io::stdout(),
                "{id} minutes_with_text={} median_start_error_ms={:?}",
                deviations.len(),
                deviations.get(deviations.len() / 2)
            )?;
        }
        writeln!(
            std::io::stdout(),
            "{id} expected={} heard={} edits={count} segments={segments}",
            expected.len(),
            actual.len()
        )?;
    }
    let short = text
        .segments
        .iter()
        .filter(|s| {
            let minute = s.start_ms / 60_000;
            s.account_id == "person-3" && minute < minutes && words(&s.text) == words(&lines(&reference, minute)[3])
        })
        .map(|s| s.start_ms / 60_000)
        .collect::<HashSet<_>>();
    writeln!(
        std::io::stdout(),
        "edits={edits} reference_words={total} short_answer_minutes={} of {minutes}",
        short.len()
    )?;
    Ok(())
}

#[test]
fn scoring_repeats_only_after_a_full_cycle_and_keeps_the_silent_track_empty() {
    let phrases = ["a", "b", "c", "Да.", "e", "f", "g", "h", "Нет.", "j"];
    assert_eq!(lines(&phrases, 0)[3], "Да.");
    assert_eq!(lines(&phrases, 1)[3], "Нет.");
    assert_eq!(lines(&phrases, 2), lines(&phrases, 0));
    assert!(lines(&phrases, 0).get(5).is_none());
    assert_eq!(errors(&words("Да. Нет."), &words("Да, да!")), 1);
}
