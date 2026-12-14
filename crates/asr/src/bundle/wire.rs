//! Каноническое описание не содержит путей, имён файлов и дескрипторов.
use super::{BLOCK_BYTES, Bundle, Digest, File, MAX_SAMPLES, Read, Seek, SeekFrom, Sha256, Track, io};
use std::io::ErrorKind::InvalidData;

fn id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
fn hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl<A> Bundle<A> {
    /// # Errors
    /// Описание невозможно представить каноническим JSON.
    pub fn description(&self) -> serde_json::Result<Vec<u8>> {
        serde_json_canonicalizer::to_vec(self)
    }
}

impl Bundle<()> {
    /// Читаем только каноническое описание зарегистрированного комплекта.
    /// # Errors
    /// Недопустимая дорожка, версия, время, порядок, число хешей или размер.
    pub fn from_description(data: &[u8], recording: &str, duration: u64, bytes: u64, count: u32) -> io::Result<Self> {
        let bundle: Self = serde_json::from_slice(data).map_err(|_| InvalidData)?;
        if bundle.format_version != 1
            || bundle.codec != "flac_s16_mono_16000"
            || !id(recording)
            || bundle.recording_id != recording
            || bundle.duration_ms != duration
            || !(1..=(1_u64 << 53) - 1).contains(&duration)
            || count == 0
            || bundle.tracks.len() != count as usize
            || bundle.tracks.windows(2).any(|w| w[0].track_id >= w[1].track_id)
            || bundle.description().map_err(|_| InvalidData)? != data
        {
            return Err(InvalidData.into());
        }
        let mut total = 0_u64;
        for t in &bundle.tracks {
            if !id(&t.track_id)
                || !id(&t.account_id)
                || !hash(&t.sha256)
                || !(1..=MAX_SAMPLES).contains(&t.sample_count)
                || t.offset_samples
                    .checked_add(t.sample_count)
                    .is_none_or(|end| end.div_ceil(48) > duration)
                || !(42..=t.sample_count.div_ceil(3) * 3 + 65536).contains(&t.bytes)
                || t.bytes.div_ceil(BLOCK_BYTES as u64) != t.block_hashes.len() as u64
                || !t.block_hashes.iter().all(|value| hash(value))
            {
                return Err(InvalidData.into());
            }
            total = total.checked_add(t.bytes).ok_or(InvalidData)?;
        }
        if total != bytes {
            return Err(InvalidData.into());
        }
        Ok(bundle)
    }
}

impl<A> Track<A> {
    #[must_use]
    pub fn block_length(&self, index: u32) -> Option<usize> {
        self.block_hashes.get(index as usize)?;
        let offset = u64::from(index) * BLOCK_BYTES as u64;
        usize::try_from(self.bytes.checked_sub(offset)?.min(BLOCK_BYTES as u64))
            .ok()
            .filter(|v| *v > 0)
    }

    #[must_use]
    pub fn valid_block(&self, index: u32, bytes: &[u8]) -> bool {
        self.block_length(index) == Some(bytes.len())
            && self.block_hashes[index as usize] == format!("{:x}", Sha256::digest(bytes))
    }
}

impl Track<File> {
    /// До отправки повторно проверяем именно считанные байты блока.
    /// # Errors
    /// Неверный номер, недоступный файл или изменение аудио.
    pub fn read_block(&mut self, index: u32) -> io::Result<Vec<u8>> {
        let mut data = vec![0; self.block_length(index).ok_or(InvalidData)?];
        self.audio
            .seek(SeekFrom::Start(u64::from(index) * BLOCK_BYTES as u64))?;
        self.audio.read_exact(&mut data)?;
        if !self.valid_block(index, &data) {
            return Err(InvalidData.into());
        }
        Ok(data)
    }
}
