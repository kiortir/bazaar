use super::*;

fn sample() -> Transcript {
    let mut text: Transcript = serde_json::from_slice(include_bytes!(
        "../../../tests/fixtures/transcription/examples/transcript.json"
    ))
    .unwrap();
    text.duration_ms += 3_600_000;
    for s in &mut text.segments {
        s.start_ms += 3_600_000;
        s.end_ms += 3_600_000;
        s.text = "«Да» & \"нет\"\r\n\n[ссылка](javascript:run) --> <script> \\ {x}".into();
        s.name = "А & Б <i>".into();
    }
    text
}

#[test]
fn all_formats_keep_overlaps_and_encode_untrusted_lines() {
    let sample = sample();
    let json = render(&sample, Format::Json).unwrap();
    let roundtrip: Transcript = serde_json::from_str(&json).unwrap();
    assert_eq!(
        serde_json::to_value(&roundtrip).unwrap(),
        serde_json::to_value(&sample).unwrap()
    );
    assert!(!json.contains("<script>"));
    let txt = render(&sample, Format::Text).unwrap();
    assert_eq!(txt.lines().count(), sample.segments.len());
    assert!(txt.starts_with("[01:00:00.900 – 01:00:01.800] А & Б <i> — «Да»"));
    let md = render(&sample, Format::Markdown).unwrap();
    assert!(md.lines().skip(2).all(|s| s.starts_with("    ")));
    for format in [Format::Srt, Format::Vtt] {
        let cues = render(&sample, format).unwrap();
        assert!(!cues.contains("<script>"));
        assert!(cues.contains("А &amp; Б &lt;i&gt;: «Да»"));
        assert_eq!(cues.matches("-->").count(), sample.segments.len());
        if format == Format::Vtt {
            assert!(cues.starts_with("WEBVTT\n\n01:00:00.900 --> 01:00:01.800\n"));
            assert!(cues.contains("\n\n01:00:01.463 --> "));
        } else {
            assert!(cues.starts_with("1\n01:00:00,900 --> 01:00:01,800\n"));
            assert!(cues.contains("\n\n2\n01:00:01,463 --> "));
        }
    }
}

#[test]
fn invalid_input_never_creates_partial_files_and_silence_is_explicit() {
    let mut text = sample();
    text.segments.clear();
    for f in Format::ALL {
        assert!(render(&text, f).is_err());
    }
    text.status = crate::transcript::Status::NoSpeech;
    assert_eq!(render(&text, Format::Vtt).unwrap(), "WEBVTT\n\n");
    assert_eq!(render(&text, Format::Srt).unwrap(), "");
    assert!(render(&text, Format::Text).unwrap().contains("Речь не обнаружена"));
    assert!(render(&text, Format::Json).unwrap().contains("no_speech"));
}
