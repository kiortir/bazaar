use super::*;
use crate::Segment;
use anyhow::Result;
use std::sync::atomic::AtomicU64;

fn fake() -> Answer {
    Answer {
        language: "ru".into(),
        segments: vec![Segment {
            start_ms: 350,
            end_ms: 670,
            text: "Да.".into(),
        }],
    }
}

#[test]
fn short_answers_after_long_gaps_keep_their_original_clock_and_progress() -> Result<()> {
    let mut data = vec![0.; 16_000 * 66];
    for second in [2, 64] {
        let offset = 16_000 * second;
        data[offset..offset + 5120].fill(1.0 / 32768.0);
    }
    let processed = AtomicU64::new(0);
    let report = |ms| assert!(processed.swap(ms, Ordering::Relaxed) <= ms);
    let result = recognize(&data, Language::Auto, &false.into(), &report, |samples, notify| {
        assert!(samples.len() < 2 * 16_000);
        assert_eq!(samples.iter().filter(|&&s| s != 0.).count(), 5120);
        notify(0);
        notify(samples.len() as u64 / 16);
        Ok(fake())
    })
    .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    assert_eq!(processed.load(Ordering::Relaxed), 66_000);
    assert_eq!(result.language, "ru");
    assert_eq!(result.segments.len(), 2);
    assert_eq!(result.segments[0].start_ms, 2000);
    assert_eq!(result.segments[1].start_ms, 64_000);
    assert_eq!(result.segments[1].end_ms, 64_320);
    Ok(())
}

#[test]
fn no_cut_in_a_short_pause_and_no_loss_at_either_edge() {
    let mut data = vec![0.; FRAME * GAP + 1];
    data[0] = -0.1;
    data[FRAME * GAP] = 0.1;
    assert_eq!(
        spans(&data, &false.into()),
        Ok(vec![std::ops::Range {
            start: 0,
            end: data.len()
        }])
    );
    data.splice(FRAME..FRAME, [0.; FRAME]);
    let end = data.len();
    assert_eq!(spans(&data, &false.into()), Ok(vec![0..16_000, end - 16_000..end]));
}

#[test]
fn no_model_call_for_silence_and_no_partial_answer_on_cancel_or_error() {
    let mut data = vec![0.; 16_000 * 6];
    let silent = recognize(&data, Language::Auto, &false.into(), &|_| {}, |_, _| {
        Err(Code::Internal)
    });
    assert!(matches!(silent,Ok(a) if a.segments.is_empty() && a.language=="und"));
    data[0] = -0.5;
    data[16_000 * 5] = 0.5;
    let cancel = AtomicBool::new(false);
    let result = recognize(&data, Language::Ru, &cancel, &|_| {}, |_, _| {
        cancel.store(true, Ordering::Relaxed);
        Ok(fake())
    });
    assert!(matches!(result, Err(Code::Cancelled)));
    let mut count = 0;
    let result = recognize(&data, Language::Ru, &false.into(), &|_| {}, |_, _| {
        count += 1;
        if count == 2 { Err(Code::Internal) } else { Ok(fake()) }
    });
    assert!(matches!(result, Err(Code::Internal)));
}
