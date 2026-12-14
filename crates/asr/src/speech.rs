//! Whisper иногда продолжает законченную реплику в длинной пустой паузе.
//! Отдельно распознаём интервалы между цифровыми нулями. Шкалу файла
//! и сам FLAC не меняем. Слабый сигнал любой амплитуды остаётся входом.
use super::{Answer, AtomicBool, Code, Language, Ordering};

const FRAME: usize = 160; // 10 мс при 16 кГц
const GAP: usize = 200; // две секунды нулей
const PAD: usize = 35; // оставляем 350 мс по краям реплики

fn spans(audio: &[f32], cancel: &AtomicBool) -> Result<Vec<std::ops::Range<usize>>, Code> {
    let mut spans = Vec::new();
    let mut first = None;
    let mut end = 0;
    for (index, frame) in audio.chunks(FRAME).enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(Code::Cancelled);
        }
        if frame.iter().any(|&s| s != 0.0) {
            if let Some(start) = first
                && index - end >= GAP
            {
                spans.push(start..end);
                first = None;
            }
            first.get_or_insert(index);
            end = index + 1;
        }
    }
    if let Some(start) = first {
        spans.push(start..end);
    }
    for span in &mut spans {
        // Совсем короткому ответу оставляем не менее секунды реальной
        // дорожки, если она есть. Соседние интервалы при этом не пересекаются.
        let start = span.start.saturating_sub(PAD) * FRAME;
        let end = ((span.end + PAD) * FRAME).max(start + 16_000).min(audio.len());
        *span = start.min(end.saturating_sub(16_000))..end;
    }
    Ok(spans)
}

pub(super) fn recognize(
    audio: &[f32],
    language: Language,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64) + Sync),
    mut run: impl FnMut(&[f32], &(dyn Fn(u64) + Sync)) -> Result<Answer, Code>,
) -> Result<Answer, Code> {
    let mut answer = Answer {
        language: match language {
            Language::Ru => "ru",
            Language::Auto => "und",
        }
        .into(),
        segments: Vec::new(),
    };
    let mut longest = 0;
    for span in spans(audio, cancel)? {
        if cancel.load(Ordering::Relaxed) {
            return Err(Code::Cancelled);
        }
        let offset = span.start as u64 / 16;
        let part = &audio[span];
        let result = run(part, &|ms| progress(offset + ms))?;
        if !result.segments.is_empty() && part.len() > longest {
            longest = part.len();
            answer.language = result.language;
        }
        for mut segment in result.segments {
            segment.start_ms += offset;
            segment.end_ms += offset;
            answer.segments.push(segment);
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(Code::Cancelled);
    }
    progress((audio.len() as u64).div_ceil(16));
    Ok(answer)
}

#[cfg(test)]
mod tests;
