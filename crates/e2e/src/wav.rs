//! Разбор WAV из записи приёмки и проверки содержимого: не пусто, уровень, частота.
//! Писатель — `kiotalk_core::recording::wav` (классический заголовок 44 байта, PCM16).

use std::time::Duration;

/// Оцифрованная дорожка: PCM16 моно.
#[derive(Debug)]
pub struct Sound {
    /// Частота дискретизации, Гц.
    pub rate: u32,
    pub samples: Vec<i16>,
}

/// Разбирает WAV: RIFF-контейнер, формат PCM (1), моно. Размеры чанков уважаются,
/// порядок не важен: `fmt` и `data` ищутся по меткам.
///
/// # Errors
///
/// Возвращает текст, если это не WAV, формат не PCM16 или дорожка не моно.
///
/// # Panics
///
/// Нарезки `fmt` не паникуют на честном заголовке: минимальный размер охранён длиной
/// чанка — разворачивания ниже охраняют инвариант.
pub fn parse(bytes: &[u8]) -> Result<Sound, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("это не WAV-файл".to_string());
    }
    let mut format: Option<u16> = None;
    let mut channels: Option<u16> = None;
    let mut rate: Option<u32> = None;
    let mut data: Option<&[u8]> = None;
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().expect("четыре байта есть")) as usize;
        let body = bytes.get(at + 8..at + 8 + size).ok_or("чанк WAV обрезан")?;
        match id {
            b"fmt " => {
                format = Some(u16::from_le_bytes(body[0..2].try_into().expect("два байта есть")));
                channels = Some(u16::from_le_bytes(body[2..4].try_into().expect("два байта есть")));
                rate = Some(u32::from_le_bytes(body[4..8].try_into().expect("четыре байта есть")));
            }
            b"data" => data = Some(body),
            _ => {}
        }
        at += 8 + size + (size % 2); // нечётные чанки выравниваются байтом
    }
    let format = format.ok_or("в WAV нет чанка fmt")?;
    let channels = channels.ok_or("в WAV нет чанка fmt")?;
    let rate = rate.ok_or("в WAV нет чанка fmt")?;
    let data = data.ok_or("в WAV нет чанка data")?;
    if format != 1 {
        return Err(format!("WAV не PCM: формат {format}"));
    }
    if channels != 1 {
        return Err(format!("WAV не моно: каналов {channels}"));
    }
    let samples: Vec<i16> = data
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes(pair.try_into().expect("два байта есть")))
        .collect();
    Ok(Sound { rate, samples })
}

/// Читает все WAV папки записи; нечитаемые файлы пропускаются: content-check смотрит
/// на то, что разобралось.
#[must_use]
pub fn read_folder(folder: &std::path::Path) -> Vec<(std::path::PathBuf, Sound)> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "wav"))
        .filter_map(|path| {
            let bytes = std::fs::read(&path).ok()?;
            let sound = parse(&bytes).ok()?;
            Some((path, sound))
        })
        .collect()
}

impl Sound {
    /// Длительность дорожки.
    #[must_use]
    pub fn duration(&self) -> Duration {
        #[expect(
            clippy::cast_precision_loss,
            reason = "проверки приёмки: точность f64 заведомо достаточна для длительности"
        )]
        let len = self.samples.len() as f64;
        Duration::from_secs_f64(len / f64::from(self.rate))
    }

    /// Среднеквадратичный уровень, масштаб 16-бит PCM.
    #[must_use]
    pub fn rms(&self) -> f64 {
        if self.samples.is_empty() {
            return 0.0;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "проверки приёмки: точность f64 заведомо достаточна для RMS"
        )]
        let square_sum = self.samples.iter().map(|&sample| i64::from(sample).pow(2)).sum::<i64>() as f64;
        #[expect(
            clippy::cast_precision_loss,
            reason = "проверки приёмки: точность f64 заведомо достаточна для RMS"
        )]
        let len = self.samples.len() as f64;
        (square_sum / len).sqrt()
    }

    /// Частота по переходам через ноль: два перехода на период. Для тона приёмки —
    /// грубая, но робастная оценка.
    #[must_use]
    pub fn frequency_hz(&self) -> f64 {
        if self.samples.len() < 2 {
            return 0.0;
        }
        let crossings = self
            .samples
            .windows(2)
            .filter(|pair| (pair[0] < 0) != (pair[1] < 0))
            .count();
        #[expect(
            clippy::cast_precision_loss,
            reason = "проверки приёмки: точность f64 заведомо достаточна для частоты"
        )]
        let estimate = crossings as f64 * f64::from(self.rate) / (2.0 * self.samples.len() as f64);
        estimate
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Собирает байты классического WAV (заголовок 44) из отсчётов.
    fn wav_bytes(samples: &[i16]) -> Vec<u8> {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "эталонный сборщик WAV в тесте: размеры отсчётов приёмки заведомо в u32"
        )]
        let data_size = (samples.len() * 2) as u32;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36u32.wrapping_add(data_size)).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&1u16.to_le_bytes()); // моно
        bytes.extend_from_slice(&48_000u32.to_le_bytes());
        bytes.extend_from_slice(&(48_000u32 * 2).to_le_bytes()); // байтрейт
        bytes.extend_from_slice(&2u16.to_le_bytes()); // блок
        bytes.extend_from_slice(&16u16.to_le_bytes()); // биты
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_size.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn parses_the_classic_layout() {
        let sound = parse(&wav_bytes(&[0, 1000, -1000, 500])).expect("читается");
        assert_eq!(sound.rate, 48_000);
        assert_eq!(sound.samples, vec![0, 1000, -1000, 500]);
    }

    #[test]
    fn names_what_is_wrong() {
        let Err(error) = parse(b"not a wave at all") else {
            panic!("не WAV должен отказать");
        };
        assert_eq!(error, "это не WAV-файл");
        let mut pcm = wav_bytes(&[0]);
        pcm[20] = 3; // формат 3 — float, не PCM
        let Err(error) = parse(&pcm) else {
            panic!("float-формат должен отказать");
        };
        assert!(error.contains("не PCM"));
    }

    #[test]
    #[expect(clippy::float_cmp, reason = "у тишины уровень и частота равны нулю")]
    fn measures_level_and_frequency() {
        // Тон 440 Гц, амплитуда 4000, полсекунды: как у синтетического микрофона.
        let samples: Vec<i16> = (0..24_000)
            .map(|i| {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "амплитуда 4000: отсчёт заведомо в i16; точность f64 достаточна"
                )]
                let sample = (4000.0 * (std::f64::consts::TAU * 440.0 * f64::from(i) / 48_000.0).sin()) as i16;
                sample
            })
            .collect();
        let sound = Sound { rate: 48_000, samples };
        assert_eq!(sound.duration(), Duration::from_millis(500));
        assert!((2700.0..2900.0).contains(&sound.rms()), "RMS {}", sound.rms());
        assert!(
            (420.0..460.0).contains(&sound.frequency_hz()),
            "частота {}",
            sound.frequency_hz()
        );
        // Тишина: уровень нулевой, частота не считается.
        let silence = Sound {
            rate: 48_000,
            samples: vec![0; 4800],
        };
        assert_eq!(silence.rms(), 0.0);
        assert_eq!(silence.frequency_hz(), 0.0);
    }
}
