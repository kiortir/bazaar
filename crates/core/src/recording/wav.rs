//! Файл дорожки: WAV-заголовок, писатель `WavFile` за интерфейсом `Sink`
//! и дорожка одного появления участника `Track`.

use std::{
    fs::File,
    io::{self, BufWriter, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use super::{RecordingError, SAMPLE_RATE};

/// Настолько дорожка может отстать от времени, прежде чем писатель дополнит её тишиной.
pub const MAX_LAG: Duration = Duration::from_millis(100);
pub(crate) const WAV_HEADER_BYTES: u64 = 44;
/// Тишина дописывается кусками по 100 мс.
const SILENCE: [u8; SAMPLE_RATE as usize * 2 / 10] = [0; SAMPLE_RATE as usize * 2 / 10];

/// Куда пишется дорожка: обычный файл или, в тестах, писатель, который отказывает.
pub(crate) trait Sink: Write + Seek {
    /// Оставляет только первые `len` байт.
    fn truncate_to(&mut self, len: u64) -> io::Result<()>;
}

impl Sink for File {
    fn truncate_to(&mut self, len: u64) -> io::Result<()> {
        self.set_len(len)
    }
}

/// Открытый файл дорожки: заголовок уже записан, данные добавляются в конец.
#[derive(Debug)]
pub(crate) struct WavFile<S: Sink = File> {
    pub(crate) file: BufWriter<S>,
    /// Сколько отсчётов записано, не считая заголовка.
    pub(crate) samples: u64,
}

impl WavFile<File> {
    pub(crate) fn create(path: &Path) -> io::Result<Self> {
        Self::open(File::create_new(path)?)
    }
}

impl<S: Sink> WavFile<S> {
    pub(crate) fn open(sink: S) -> io::Result<Self> {
        let mut file = BufWriter::new(sink);
        file.write_all(&wav_header(SAMPLE_RATE, 0))?;
        // Заголовок сразу уходит на диск: файл остаётся читаемым, даже если запись оборвётся тут же.
        file.flush()?;
        Ok(Self { file, samples: 0 })
    }

    pub(crate) fn append(&mut self, samples: &[i16]) -> io::Result<()> {
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        self.file.write_all(&bytes)?;
        self.samples += samples.len() as u64;
        Ok(())
    }

    /// Дописывает тишину, пока в файле меньше `samples` отсчётов.
    pub(crate) fn pad_to(&mut self, samples: u64) -> io::Result<()> {
        while self.samples < samples {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "объём тишины в байтах: усечение не влияет на результат — ниже кусок \
                          режется до размера `SILENCE`, и цикл допишет остальное"
            )]
            let missing = ((samples - self.samples) * 2) as usize;
            let chunk = missing.min(SILENCE.len());
            self.file.write_all(&SILENCE[..chunk])?;
            self.samples += (chunk / 2) as u64;
        }
        Ok(())
    }

    /// Обрезает файл до `samples` отсчётов, если он длиннее.
    pub(crate) fn truncate(&mut self, samples: u64) -> io::Result<()> {
        if self.samples <= samples {
            return Ok(());
        }
        self.file.flush()?;
        self.file.get_mut().truncate_to(WAV_HEADER_BYTES + samples * 2)?;
        self.samples = samples;
        Ok(())
    }

    /// Записывает в заголовок размеры, соответствующие записанным данным.
    pub(crate) fn update_header(&mut self) -> io::Result<()> {
        match self.file.flush() {
            Ok(()) => self.patch_header(),
            // Данные не удалось дописать — например, диск полон. В заголовке должно остаться
            // то, что действительно на диске: иначе файл читается только до прошлой правки.
            Err(error) => {
                let written = self.file.get_mut().stream_position()?;
                self.samples = written.saturating_sub(WAV_HEADER_BYTES) / 2;
                self.patch_header()?;
                Err(error)
            }
        }
    }

    fn patch_header(&mut self) -> io::Result<()> {
        // Поле размера 32-битное. Дорожка занимает 346 МБ за час, запаса хватает на 12 часов.
        let data_bytes = u32::try_from(self.samples * 2)
            .ok()
            .filter(|n| *n <= u32::MAX - 36)
            .ok_or_else(|| io::Error::other("превышен размер WAV"))?;
        let file = self.file.get_mut();
        file.seek(SeekFrom::Start(4))?;
        file.write_all(&data_bytes.saturating_add(36).to_le_bytes())?;
        file.seek(SeekFrom::Start(40))?;
        file.write_all(&data_bytes.to_le_bytes())?;
        file.seek(SeekFrom::Start(WAV_HEADER_BYTES + self.samples * 2))?;
        Ok(())
    }
}

/// Заголовок WAV: RIFF, PCM 16 бит, моно, 44 байта.
pub(crate) fn wav_header(sample_rate: u32, data_bytes: u32) -> [u8; 44] {
    let mut header = [0u8; 44];
    header[0..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&data_bytes.saturating_add(36).to_le_bytes());
    header[8..12].copy_from_slice(b"WAVE");
    header[12..16].copy_from_slice(b"fmt ");
    header[16..20].copy_from_slice(&16u32.to_le_bytes());
    header[20..22].copy_from_slice(&1u16.to_le_bytes());
    header[22..24].copy_from_slice(&1u16.to_le_bytes());
    header[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    header[28..32].copy_from_slice(&(sample_rate * 2).to_le_bytes());
    header[32..34].copy_from_slice(&2u16.to_le_bytes());
    header[34..36].copy_from_slice(&16u16.to_le_bytes());
    header[36..40].copy_from_slice(b"data");
    header[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    header
}

/// Позиция на шкале записи в отсчётах.
pub(super) fn samples_in(duration: Duration) -> u64 {
    let frames = duration.as_nanos() * u128::from(SAMPLE_RATE) / 1_000_000_000;
    u64::try_from(frames).unwrap_or(u64::MAX)
}

/// Файл одного появления участника в записи.
#[derive(Debug)]
pub(crate) struct Track {
    pub(crate) path: PathBuf,
    pub(crate) identity: String,
    /// Момент появления на шкале записи.
    pub(crate) joined: Duration,
    /// `None` после выхода участника.
    pub(crate) wav: Option<WavFile>,
}

impl Track {
    pub(crate) fn fail(&self, error: io::Error) -> RecordingError {
        RecordingError::File(self.path.clone(), error)
    }

    /// Где заканчивается файл на общей шкале записи.
    pub(crate) fn position(&self) -> u64 {
        samples_in(self.joined) + self.wav.as_ref().map_or(0, |wav| wav.samples)
    }

    /// Дополняет файл тишиной до момента `now`, если он отстал больше чем на `MAX_LAG`.
    pub(crate) fn catch_up(&mut self, now: Duration) -> Result<(), RecordingError> {
        let end = samples_in(now);
        if end.saturating_sub(self.position()) <= samples_in(MAX_LAG) {
            return Ok(());
        }
        let Some(wav) = &mut self.wav else {
            return Ok(());
        };
        let padded = wav.pad_to(end - samples_in(self.joined));
        padded.map_err(|error| self.fail(error))
    }

    /// Заканчивает файл моментом `now`: дополняет тишиной до него и обновляет заголовок.
    /// С `cut_tail` записанное после `now` обрезается — так кончается файл вышедшего участника.
    pub(crate) fn close(&mut self, now: Duration, cut_tail: bool) -> Result<u64, RecordingError> {
        let end = samples_in(now).saturating_sub(samples_in(self.joined));
        let Some(mut wav) = self.wav.take() else {
            return Ok(0);
        };
        // Заголовок обновляется и тогда, когда тишину дописать не удалось: например, диск полон.
        let padded = wav.pad_to(end);
        let cut = if cut_tail { wav.truncate(end) } else { Ok(()) };
        let header = wav.update_header();
        padded
            .and(cut)
            .and(header)
            .and_then(|()| wav.file.get_ref().sync_all())
            .map_err(|error| self.fail(error))?;
        Ok(wav.samples)
    }

    /// Закрывает файл без тишины в конце: на переполненном диске её дописать не выйдет.
    pub(crate) fn close_short(&mut self) -> Result<u64, RecordingError> {
        let Some(mut wav) = self.wav.take() else {
            return Ok(0);
        };
        wav.update_header().map_err(|error| self.fail(error))?;
        Ok(wav.samples)
    }
}
