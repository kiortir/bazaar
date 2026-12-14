//! Фиксируем шкалу времени и идентичность входа при повторах.

use std::{
    collections::HashSet,
    io::{Cursor, Read, Seek, Write},
    sync::atomic::AtomicBool,
    time::{Duration, SystemTime},
};

use super::{BLOCK_BYTES, Bundle, encode, hashes};
use anyhow::Result;
use claxon::FlacReader;
use kiotalk_core::recording::{Recording, manifest::Status};
use sha2::{Digest, Sha256};

#[test]
fn installation_phrase_is_readable_from_the_first_byte() -> Result<()> {
    let track = super::Track::check_phrase()?;
    let mut input = FlacReader::new(track.audio)?;
    assert_eq!(input.streaminfo().sample_rate, 16_000);
    assert_eq!(input.streaminfo().channels, 1);
    assert_eq!(input.streaminfo().bits_per_sample, 16);
    let decoded = input.samples().collect::<Result<Vec<_>, _>>()?;
    assert_eq!(decoded.len() as u64 * 3, track.sample_count);
    assert!(decoded.iter().any(|value| *value != 0));
    Ok(())
}

fn roundtrip(pcm: &[i16]) -> Result<Vec<i32>> {
    let bytes: Vec<_> = pcm.iter().flat_map(|n| n.to_le_bytes()).collect();
    let mut flac = Cursor::new(Vec::new());
    encode::flac(
        &mut bytes.as_slice(),
        pcm.len() as u64,
        &mut flac,
        &AtomicBool::new(false),
    )?;
    let mut reader = FlacReader::new(flac)?;
    let info = reader.streaminfo();
    assert_eq!((info.channels, info.bits_per_sample, info.sample_rate), (1, 16, 16_000));
    assert_eq!(info.samples, Some((pcm.len() as u64).div_ceil(3)));
    assert_eq!(reader.tags().count(), 0);
    Ok(reader.samples().collect::<Result<Vec<_>, _>>()?)
}

#[test]
fn impulse_on_block_boundary_has_no_delay_and_keeps_both_silences() -> Result<()> {
    let mut input = vec![0; 48_001];
    input[3 * 4096] = i16::MAX;
    let decoded = roundtrip(&input)?;
    assert_eq!(decoded.len(), 16_001);
    assert_eq!(
        decoded.iter().enumerate().max_by_key(|(_, s)| **s).map(|(i, _)| i),
        Some(4096)
    );
    assert!(decoded[..4085].iter().chain(&decoded[4107..]).all(|s| *s == 0));
    for i in 1..=10 {
        assert_eq!(decoded[4096 - i], decoded[4096 + i]);
    }
    Ok(())
}

#[test]
fn filter_keeps_dc_and_rejects_frequencies_above_nyquist() -> Result<()> {
    let steady = roundtrip(&[12000; 3000])?;
    assert!(steady[20..980].iter().all(|v| *v == 12000));
    let high: Vec<_> = [20000, -20000].into_iter().cycle().take(3000).collect();
    assert!(roundtrip(&high)?[20..980].iter().all(|v| v.abs() <= 2));
    Ok(())
}

#[test]
fn incomplete_final_block_does_not_duplicate_last_samples() -> Result<()> {
    for count in [48, 12287, 12288, 12289, 12290, 12319, 24576] {
        let audio = roundtrip(&vec![0; count])?;
        assert_eq!(audio, vec![0; count.div_ceil(3)]);
    }
    assert!(
        encode::flac(
            &mut &[1, 2][..],
            2,
            &mut Cursor::new(Vec::new()),
            &AtomicBool::new(false)
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn blocks_cover_exact_bytes_including_short_tail() -> Result<()> {
    let bytes = vec![13; BLOCK_BYTES + 7];
    let mut file = tempfile::tempfile()?;
    file.write_all(&bytes)?;
    file.rewind()?;
    let (all, blocks) = hashes(&mut file)?;
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[1], format!("{:x}", Sha256::digest([13; 7])));
    assert_eq!(all, format!("{:x}", Sha256::digest(bytes)));
    assert_eq!(file.stream_position()?, 0);
    Ok(())
}

#[test]
fn sealed_bundle_is_reproducible_without_paths_or_names_and_requires_membership() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut r = Recording::start(dir.path(), "Закрытая тема", "room", SystemTime::now())?;
    let path = r.folder().to_owned();
    let accounts = HashSet::from(["alice".into(), "bob".into(), "listener".into()]);
    for (id, ms) in [("alice", 0), ("bob", 300)] {
        let offset = Duration::from_millis(ms);
        r.participant_joined(id, "Имя", offset)?;
        r.write(id, &[200; 480], offset)?;
    }
    assert!(Bundle::prepare(&path, &accounts).is_err());
    r.finish(Duration::from_millis(320), Status::Complete, None)?;
    assert!(Bundle::prepare(&path, &HashSet::from(["alice".into()])).is_err());
    let (manifest, mut first) = Bundle::prepare(&path, &accounts)?;
    let (_, description) = Bundle::describe(&path, &accounts, &AtomicBool::new(false))?;
    assert_eq!(description.input_hash()?, first.input_hash()?);
    assert!(Bundle::describe(&path, &accounts, &AtomicBool::new(true)).is_err());
    assert!(Bundle::describe(&path, &HashSet::new(), &AtomicBool::new(false)).is_err());
    assert!(first.matches(&manifest));
    let (_, second) = Bundle::prepare(&path, &accounts)?;
    assert_eq!(first.tracks.len(), 2);
    assert!(first.tracks[0].track_id < first.tracks[1].track_id);
    assert_eq!(first.input_hash()?, second.input_hash()?);
    check_inventory(&first)?;
    let json = serde_json::to_string(&first)?;
    for value in ["Имя", "Закрытая тема", ".wav", "listener", "audio"] {
        assert!(!json.contains(value));
    }
    for track in &mut first.tracks {
        let mut bytes = Vec::new();
        track.audio.read_to_end(&mut bytes)?;
        assert_eq!(track.sha256, format!("{:x}", Sha256::digest(&bytes)));
        assert_eq!(track.bytes, bytes.len() as u64);
        if track.account_id == "bob" {
            assert_eq!(track.offset_samples, 14_400);
        }
    }
    first.tracks[0].offset_samples += 1;
    assert!(!first.matches(&manifest));
    assert_ne!(first.input_hash()?, second.input_hash()?);
    std::fs::write(path.join("02_track.wav"), b"truncated")?;
    assert!(Bundle::prepare(&path, &accounts).is_err());
    Ok(())
}

fn check_inventory(bundle: &Bundle) -> Result<()> {
    let bytes: u64 = bundle.tracks.iter().map(|t| t.bytes).sum();
    let wire = bundle.description()?;
    let parse = |data: &[u8]| Bundle::<()>::from_description(data, &bundle.recording_id, bundle.duration_ms, bytes, 2);
    let parsed = parse(&wire)?;
    assert_eq!(parsed.input_hash()?, bundle.input_hash()?);
    assert!(Bundle::<()>::from_description(&wire, &bundle.recording_id, bundle.duration_ms, bytes + 1, 2).is_err());
    assert!(Bundle::<()>::from_description(&wire, &bundle.recording_id, bundle.duration_ms, bytes, 1).is_err());
    assert!(parse(&[wire.as_slice(), b" "].concat()).is_err());
    for change in 0..5 {
        let mut item = parse(&wire)?;
        match change {
            0 => item.tracks[0].track_id = "../audio.wav".into(),
            1 => item.tracks.swap(0, 1),
            2 => item.tracks[0].offset_samples = u64::MAX,
            3 => item.tracks[0].block_hashes.clear(),
            _ => item.tracks[0].sha256 = "g".repeat(64),
        }
        assert!(parse(&item.description()?).is_err());
    }
    let mut item = serde_json::to_value(parsed)?;
    item["tracks"][0]["path"] = serde_json::json!("voice.wav");
    assert!(parse(&serde_json_canonicalizer::to_vec(&item)?).is_err());
    Ok(())
}
