//! Проверки протокола без установленных весов, аудиоустройств и загрузки DLL.

use std::sync::atomic::AtomicBool;

use super::{Answer, Segment, audio, finish, read_command};
use anyhow::Result;
use flacenc::{bitsink::ByteSink, component::BitRepr, config::Encoder, error::Verify, source::MemSource};
use kiotalk_asr::protocol::{Code, MAX_LINE, read_line};
use kiotalk_core::transcript::worker::TrackResult;

fn sound(rate: usize) -> Result<Vec<u8>> {
    let encoder = Encoder::default()
        .into_verified()
        .map_err(|_| anyhow::anyhow!("encoder"))?;
    let data = MemSource::from_samples(&vec![320; 5000], 1, 16, rate);
    let stream = flacenc::encode_with_fixed_block_size(&encoder, data, encoder.block_size)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut bytes = ByteSink::new();
    stream.write(&mut bytes)?;
    Ok(bytes.into_inner())
}

#[test]
fn wrong_rate_truncation_and_crc_error_cannot_become_silence() -> Result<()> {
    let flag = AtomicBool::new(false);
    let mut data = sound(16_000)?;
    assert_eq!(
        audio::decode(data.as_slice(), &flag)
            .map_err(|_| anyhow::anyhow!("decode"))?
            .len(),
        5000
    );
    assert_eq!(audio::decode(sound(48_000)?.as_slice(), &flag), Err(Code::BadInput));
    assert_eq!(audio::decode(&data[..data.len() - 1], &flag), Err(Code::BadInput));
    let n = data.len();
    data[n - 1] ^= 1;
    assert_eq!(audio::decode(data.as_slice(), &flag), Err(Code::BadInput));
    Ok(())
}

#[test]
fn cancelled_input_does_not_reach_whisper() -> Result<()> {
    assert_eq!(
        audio::decode(sound(16_000)?.as_slice(), &AtomicBool::new(true)),
        Err(Code::Cancelled)
    );
    Ok(())
}

#[test]
fn regular_paths_and_pseudo_handles_are_rejected() {
    for input in [
        "C:/sound.flac",
        "file:///data",
        "handle:-1",
        "handle:0",
        "handle:+32",
        "handle:18446744073709551615",
    ] {
        assert!(audio::open(input).is_err());
    }
}

#[test]
fn split_result_round_trips_through_client_parser_without_partial_success() -> Result<()> {
    let answer = Answer {
        language: "ru".into(),
        segments: (0..33)
            .map(|n| Segment {
                start_ms: n * 10,
                end_ms: n * 10 + 10,
                text: "слово".into(),
            })
            .collect(),
    };
    let mut output = Vec::new();
    finish(&mut output, "req", "track", &answer)?;
    let lines: Vec<_> = output.split(|b| *b == b'\n').filter(|l| !l.is_empty()).collect();
    assert_eq!(lines.len(), 4);
    TrackResult::read("req", "track", lines.iter().copied())?;
    assert!(TrackResult::read("req", "track", lines[..3].iter().copied()).is_err());
    Ok(())
}

#[test]
fn malformed_or_overlong_messages_are_not_processed() {
    assert!(read_line(&mut vec![0; MAX_LINE + 2].as_slice()).is_err());
    assert!(read_line(&mut b"{} ".as_slice()).is_err());
    for line in [
        r#"{"protocol":1,"type":"cancel","request_id":"a","request_id":"b"}"#,
        r#"{"protocol":1,"type":"cancel","request_id":"a","token":"secret"}"#,
        r#"{"protocol":1,"type":"recognize","request_id":"req","input":"handle:1"}"#,
    ] {
        assert!(read_command(&mut format!("{line}\n").as_bytes()).is_err());
    }
}
