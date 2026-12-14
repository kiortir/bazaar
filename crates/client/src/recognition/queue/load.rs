//! Интервальный замер Windows без ввода с клавиатуры и без чтения содержимого окон.
use super::Conditions;
use chrono::{Local, Timelike};
use std::{
    mem::size_of,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::FILETIME,
    System::{
        SystemInformation::{GetTickCount, GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Threading::GetSystemTimes,
    },
    UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
};

#[derive(Default)]
pub(crate) struct Monitor {
    next: Option<Instant>,
    times: Option<(u64, u64)>,
    pressure: u8,
    state: Conditions,
}

fn ticks(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

fn cpu() -> Option<(u64, u64)> {
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: каждый указатель указывает на отдельную структуру FILETIME.
    let ok = unsafe { GetSystemTimes(&raw mut idle, &raw mut kernel, &raw mut user) };
    (ok != 0).then(|| (ticks(idle), ticks(kernel).saturating_add(ticks(user))))
}

fn memory() -> bool {
    let mut info = MEMORYSTATUSEX {
        dwLength: u32::try_from(size_of::<MEMORYSTATUSEX>()).unwrap_or_default(),
        ..Default::default()
    };
    // SAFETY: длина переданной структуры соответствует MEMORYSTATUSEX.
    let ok = unsafe { GlobalMemoryStatusEx(&raw mut info) };
    ok != 0 && (info.dwMemoryLoad >= 90 || info.ullAvailPhys < 512 * 1024 * 1024)
}

fn idle() -> bool {
    let mut info = LASTINPUTINFO {
        cbSize: u32::try_from(size_of::<LASTINPUTINFO>()).unwrap_or_default(),
        dwTime: 0,
    };
    // SAFETY: корректная структура с размером. Оба счётчика циклические в мс.
    unsafe { GetLastInputInfo(&raw mut info) != 0 && GetTickCount().wrapping_sub(info.dwTime) >= 300_000 }
}

impl Monitor {
    fn observe(&mut self, times: Option<(u64, u64)>) {
        let previous = std::mem::replace(&mut self.times, times);
        let (Some((free, total)), Some((last_free, last_total))) = (times, previous) else {
            self.pressure = 0;
            return;
        };
        let elapsed = total.saturating_sub(last_total);
        let idle = free.saturating_sub(last_free);
        if elapsed > 0 && idle.saturating_mul(100) < elapsed.saturating_mul(15) {
            self.pressure = (self.pressure + 1).min(3);
        } else {
            self.pressure = 0;
        }
    }

    pub fn sample(&mut self, call: bool) -> Conditions {
        let now = Instant::now();
        self.state.call = call;
        if self.next.is_none_or(|t| now >= t) {
            self.next = Some(now + Duration::from_secs(2));
            let time = Local::now();
            self.state.minute = u16::try_from(time.hour() * 60 + time.minute()).unwrap_or_default();
            self.state.idle = idle();
            self.observe(cpu());
            self.state.high = memory() || self.pressure == 3;
        }
        self.state
    }
}

#[cfg(test)]
mod tests;
