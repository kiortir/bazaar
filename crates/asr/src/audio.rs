//! Проверяем формат и число отсчётов до передачи в нативный код.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};

use claxon::FlacReader;
use kiotalk_asr::protocol::Code;

#[cfg(windows)]
pub fn open(input: &str) -> Result<std::fs::File, Code> {
    use std::{fs::File, os::windows::io::FromRawHandle, ptr};
    use windows_sys::Win32::{
        Foundation::{DuplicateHandle, GENERIC_READ, HANDLE},
        Storage::FileSystem::{FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType},
        System::Threading::GetCurrentProcess,
    };
    let (kind, number) = input.split_once(':').ok_or(Code::BadInput)?;
    let expected = match kind {
        "handle" => FILE_TYPE_DISK,
        "pipe" => FILE_TYPE_PIPE,
        _ => return Err(Code::BadInput),
    };
    let handle = Some(number)
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|h| *h > 0 && i32::try_from(*h).is_ok())
        .ok_or(Code::BadInput)? as HANDLE;
    let mut own = ptr::null_mut();
    // SAFETY: Win32 проверяет тип и доступность исходного дескриптора.
    // Его владельцем остаётся клиент, у процесса только собственный дубликат.
    unsafe {
        let process = GetCurrentProcess();
        if GetFileType(handle) != expected
            || DuplicateHandle(process, handle, process, &raw mut own, GENERIC_READ, 0, 0) == 0
        {
            return Err(Code::BadInput);
        }
        Ok(File::from_raw_handle(own))
    }
}

#[cfg(not(windows))]
pub fn open(_: &str) -> Result<std::fs::File, Code> {
    Err(Code::UnsupportedDevice)
}

pub fn decode(input: impl Read, cancel: &AtomicBool) -> Result<Vec<f32>, Code> {
    let mut reader = FlacReader::new(input).map_err(|_| Code::BadInput)?;
    let info = reader.streaminfo();
    let count = info
        .samples
        .filter(|n| (1..=16_000 * 60 * 60 * 2).contains(n))
        .and_then(|n| usize::try_from(n).ok())
        .ok_or(Code::BadInput)?;
    if (info.sample_rate, info.channels, info.bits_per_sample) != (16_000, 1, 16) {
        return Err(Code::BadInput);
    }
    let mut audio = Vec::new();
    audio.try_reserve_exact(count).map_err(|_| Code::OutOfMemory)?;
    for item in reader.samples() {
        if audio.len() >= count {
            return Err(Code::BadInput);
        }
        if audio.len() % 4096 == 0 && cancel.load(Ordering::Relaxed) {
            return Err(Code::Cancelled);
        }
        let sample = i16::try_from(item.map_err(|_| Code::BadInput)?).map_err(|_| Code::BadInput)?;
        audio.push(f32::from(sample) / 32768.0);
    }
    if audio.len() != count {
        return Err(Code::BadInput);
    }
    Ok(audio)
}
