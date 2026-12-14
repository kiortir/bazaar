//! Отдельный выход для реплики. Отмена сбрасывает только собственный
//! дескриптор. Работает в фоновом потоке и не затрагивает звук звонка.
use kiotalk_core::recording::SAMPLE_RATE;
use std::{
    ptr::null_mut,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use windows_sys::Win32::Media::Audio::{
    WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, WAVERR_STILLPLAYING, waveOutClose, waveOutOpen, waveOutPrepareHeader,
    waveOutReset, waveOutUnprepareHeader, waveOutWrite,
};

pub(super) fn play(mut data: Vec<u8>, cancel: &AtomicBool) -> Result<(), ()> {
    let bytes = u32::try_from(data.len()).map_err(|_| ())?;
    if bytes == 0 || bytes % 2 != 0 {
        return Err(());
    }
    let format = WAVEFORMATEX {
        wFormatTag: 1,
        nChannels: 1,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    let mut output = null_mut();
    let mut header = Box::new(WAVEHDR {
        lpData: data.as_mut_ptr(),
        dwBufferLength: bytes,
        ..Default::default()
    });
    let size = u32::try_from(size_of::<WAVEHDR>()).map_err(|_| ())?;
    let ptr = &raw mut *header;
    let deadline = Instant::now() + Duration::from_secs(u64::from(bytes / (SAMPLE_RATE * 2)) + 5);
    // SAFETY: формат PCM совпадает с проверенным WAV. Буфер и заголовок
    // остаются по неизменным адресам до возврата их драйвером. Обратного
    // вызова нет, все операции с дескриптором идут в этом потоке.
    unsafe {
        if waveOutOpen(&raw mut output, WAVE_MAPPER, &raw const format, 0, 0, 0) != 0 {
            return Err(());
        }
        if waveOutPrepareHeader(output, ptr, size) != 0 {
            waveOutClose(output);
            return Err(());
        }
        let written = waveOutWrite(output, ptr, size) == 0;
        let mut stop = None;
        loop {
            let result = waveOutUnprepareHeader(output, ptr, size);
            if result == 0 {
                waveOutClose(output);
                return if written && stop.is_none() { Ok(()) } else { Err(()) };
            }
            let now = Instant::now();
            if stop.is_none() && (cancel.load(Ordering::Acquire) || now >= deadline || result != WAVERR_STILLPLAYING) {
                waveOutReset(output);
                stop = Some(now + Duration::from_secs(2));
            }
            if stop.is_some_and(|limit| now >= limit) {
                // Не освобождаем память, которую зависший драйвер не вернул.
                std::mem::forget(header);
                std::mem::forget(data);
                waveOutClose(output);
                return Err(());
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }
}
