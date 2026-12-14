//! Выгрузка проверенного текста встречи. Нет доступа к папкам записи, ключам
//! или сессии. Порядок и границы реплик сохраняются даже при пересечении.

use super::{Segment, Transcript, TranscriptError};
use std::fmt::Write as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Text,
    Markdown,
    Json,
    Srt,
    Vtt,
}

impl Format {
    pub const ALL: [Self; 5] = [Self::Text, Self::Markdown, Self::Json, Self::Srt, Self::Vtt];
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Text => "txt",
            Self::Markdown => "md",
            Self::Json => "json",
            Self::Srt => "srt",
            Self::Vtt => "vtt",
        }
    }
}

#[must_use]
pub fn timestamp(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        (ms / 60_000) % 60,
        (ms / 1000) % 60,
        ms % 1000
    )
}

fn single_line(text: &str) -> String {
    text.replace("\r\n", " ")
        .replace(['\r', '\n', '\u{2028}', '\u{2029}'], " ")
        .chars()
        .filter(|c| !c.is_control() || *c == '\t')
        .collect()
}

#[must_use]
pub fn line(s: &Segment) -> String {
    format!(
        "[{} – {}] {} — {}",
        timestamp(s.start_ms),
        timestamp(s.end_ms),
        single_line(&s.name),
        single_line(&s.text)
    )
}

fn subtitle(value: &str) -> String {
    single_line(value)
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('{', "&#123;")
        .replace('}', "&#125;")
}

/// UTF-8. JSON пригоден для обратного чтения. В Markdown пользовательские
/// данные помещены в блок кода с отступом на каждой физической строке.
///
/// # Errors
/// Несогласованные интервалы, состав или версия стенограммы.
pub fn render(text: &Transcript, format: Format) -> Result<String, TranscriptError> {
    text.validate()?;
    let mut output = match format {
        Format::Json => {
            let json = serde_json::to_string_pretty(text).map_err(|_| TranscriptError::InvalidInput)?;
            return Ok(json
                .replace('&', "\\u0026")
                .replace('<', "\\u003c")
                .replace('>', "\\u003e"));
        }
        Format::Vtt => "WEBVTT\n\n".to_owned(),
        Format::Markdown => "# Расшифровка встречи\n\n".to_owned(),
        Format::Text | Format::Srt => String::new(),
    };
    if text.segments.is_empty() && matches!(format, Format::Text | Format::Markdown) {
        output.push_str("Речь не обнаружена.\n");
    }
    for (i, s) in text.segments.iter().enumerate() {
        let result = match format {
            Format::Markdown => writeln!(output, "    {}", line(s)),
            Format::Text => writeln!(output, "{}", line(s)),
            Format::Srt | Format::Vtt => {
                let mut span = format!("{} --> {}", timestamp(s.start_ms), timestamp(s.end_ms));
                if format == Format::Srt {
                    span = span.replace('.', ",");
                    writeln!(output, "{}", i + 1).map_err(|_| TranscriptError::InvalidInput)?;
                }
                writeln!(output, "{span}\n{}: {}\n", subtitle(&s.name), subtitle(&s.text))
            }
            Format::Json => return Err(TranscriptError::InvalidInput),
        };
        result.map_err(|_| TranscriptError::InvalidInput)?;
    }
    Ok(output)
}

#[cfg(test)]
mod tests;
