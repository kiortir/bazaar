//! Отправитель курсора у показывающего: позиция и видимость системы — в Lossy-канал.
//!
//! Опросник — задача tokio рядом с показом: раз в 16 мс читает `GetCursorInfo`, переводит
//! позицию в доли источника показа и отправляет пакет при изменении; когда мышь стоит —
//! keep-alive раз в 200 мс, чтобы зритель отличал покой от потерь. Источник координат
//! опознаётся один раз при старте показа (HWND окна, HMONITOR монитора).

// Нормализация координат: пиксели COM-источника переводятся в доли 0…1 (f32).
#![expect(
    clippy::cast_precision_loss,
    reason = "координаты COM: пиксели в доли источника, диапазон 0…1"
)]

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use livekit::{DataPacket, prelude::LocalParticipant};

use crate::share::capture::CaptureTarget;
use crate::share::cursor::{TOPIC, encode};

/// Шаг опроса: 60 пакетов в секунду при движении.
const POLL: Duration = Duration::from_millis(16);
/// Покой: keep-alive, чтобы зритель отличал «мышь на месте» от «пакеты потерялись».
const KEEPALIVE: Duration = Duration::from_millis(200);

/// Правило отправки: изменилась позиция или видимость — пакет; покой — не чаще keep-alive.
fn should_send(last: Option<&(Instant, bool, f32, f32)>, at: Instant, visible: bool, x: f32, y: f32) -> bool {
    match last {
        None => true,
        Some(&(sent, last_visible, last_x, last_y)) => {
            (last_visible, last_x, last_y) != (visible, x, y) || at.duration_since(sent) >= KEEPALIVE
        }
    }
}

/// Отправитель курсора показа. Живёт, пока опубликован трек: владелец — `ScreenShare`,
/// при его падении задача завершается не позже следующего тика опроса.
pub(crate) struct CursorSender {
    stop: Arc<AtomicBool>,
}

impl CursorSender {
    /// Стартует задачу отправки. `frame` — размер первого кадра захвата без потолка
    /// 2560: по нему опознаётся источник координат.
    #[cfg(windows)]
    pub(crate) fn start(local: LocalParticipant, target: CaptureTarget, frame: (u32, u32)) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        tokio::spawn(async move {
            imp::ensure_pm2();
            let source = imp::resolve_source(&target, frame);
            if matches!(source, imp::SourceRef::Unknown) {
                log::warn!("курсор: источник показа не опознан, курсор не отправляется");
                return;
            }
            let mut seq: u32 = 0;
            let mut last: Option<(Instant, bool, f32, f32)> = None;
            let mut tick = tokio::time::interval(POLL);
            loop {
                tick.tick().await;
                if flag.load(Ordering::Relaxed) {
                    return;
                }
                let Some(((x, y), visible)) = imp::read_cursor(&source) else {
                    continue;
                };
                if !should_send(last.as_ref(), Instant::now(), visible, x, y) {
                    continue;
                }
                seq = seq.wrapping_add(1);
                let packet = DataPacket {
                    payload: encode(seq, visible, x, y),
                    topic: Some(TOPIC.to_string()),
                    reliable: false,
                    destination_identities: Vec::new(),
                };
                if let Err(error) = local.publish_data(packet).await {
                    // Комната закрылась или связь оборвалась: показывающий и так останавливается.
                    log::warn!("курсор не ушёл, отправитель остановлен: {error}");
                    return;
                }
                last = Some((Instant::now(), visible, x, y));
            }
        });
        Self { stop }
    }

    /// Без Win32 отправлять нечего: задача не запускается.
    #[cfg(not(windows))]
    pub(crate) fn start(_local: LocalParticipant, _target: CaptureTarget, _frame: (u32, u32)) -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl Drop for CursorSender {
    /// Просит задачу остановиться; до конца тика она видит флаг и завершается сама.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Позиция курсора в долях источника показа: деление по физическим пикселям источника.
fn normalize(point: (i32, i32), origin: (i32, i32), size: (u32, u32)) -> (f32, f32) {
    let width = size.0.max(1) as f32;
    let height = size.1.max(1) as f32;
    (
        (point.0 - origin.0) as f32 / width,
        (point.1 - origin.1) as f32 / height,
    )
}

/// Точка внутри прямоугольника (лево, верх, право, низ); правая и нижняя границы — вне.
fn inside(point: (i32, i32), rect: (i32, i32, i32, i32)) -> bool {
    point.0 >= rect.0 && point.0 < rect.2 && point.1 >= rect.1 && point.1 < rect.3
}

/// Видимость над монитором: курсор в границах показанного монитора и не скрыт системой.
fn monitor_visible(point: (i32, i32), rect: (i32, i32, i32, i32)) -> bool {
    inside(point, rect)
}

/// Видимость над окном: внутри границ окна И над самим окном (`WindowFromPoint`):
/// перекрывшее окно прячет курсор честно.
fn window_visible(point: (i32, i32), rect: (i32, i32, i32, i32), over: bool) -> bool {
    inside(point, rect) && over
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_maps_point_into_unit_square() {
        // Монитор 2560×1440 с началом (-2560, 0): второй монитор слева от основного.
        let (x, y) = normalize((-1280, 720), (-2560, 0), (2560, 1440));
        assert_eq!((x, y), (0.5, 0.5));
        let (x, y) = normalize((-2560, 0), (-2560, 0), (2560, 1440));
        assert_eq!((x, y), (0.0, 0.0), "левый верхний угол источника");
        // Пиксель за границей даёт координату вне 0…1: рисование по ней возможно,
        // видимость правит флаг.
        let (x, _) = normalize((-2561, 0), (-2560, 0), (2560, 1440));
        assert!(x < 0.0);
    }

    #[test]
    fn monitor_visibility_requires_the_point_inside() {
        let rect = (0, 0, 1920, 1080);
        assert!(monitor_visible((1919, 1079), rect));
        assert!(
            !monitor_visible((1920, 1079), rect),
            "правая граница — уже другой монитор"
        );
        assert!(!monitor_visible((-1, 500), rect));
    }

    #[test]
    fn window_visibility_requires_the_point_inside_and_over_the_window() {
        let rect = (100, 100, 900, 700);
        assert!(window_visible((500, 400), rect, true));
        assert!(
            !window_visible((500, 400), rect, false),
            "над окном другое окно — курсора нет"
        );
        assert!(!window_visible((500, 700), rect, true), "нижняя граница — вне окна");
        assert!(!window_visible((99, 400), rect, true));
    }

    #[test]
    fn send_rule_changes_and_keepalive() {
        let mut last: Option<(Instant, bool, f32, f32)> = None;
        let at = Instant::now();
        // Первое чтение уходит всегда.
        assert!(should_send(last.as_ref(), at, true, 0.1, 0.2));
        last = Some((at, true, 0.1, 0.2));
        assert!(
            !should_send(last.as_ref(), at, true, 0.1, 0.2),
            "покой, keep-alive не пора"
        );
        assert!(should_send(last.as_ref(), at, true, 0.3, 0.2), "позиция изменилась");
        assert!(should_send(last.as_ref(), at, false, 0.1, 0.2), "видимость изменилась");
        let later = at + KEEPALIVE + Duration::from_millis(1);
        assert!(should_send(last.as_ref(), later, true, 0.1, 0.2), "пора keep-alive");
    }
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT},
        Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO},
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            WindowsAndMessaging::{
                CURSOR_SHOWING, CURSORINFO, EnumWindows, GA_ROOT, GetAncestor, GetCursorInfo, GetWindowRect,
                GetWindowTextW, IsWindow, WindowFromPoint,
            },
        },
    };

    use super::{monitor_visible, normalize, window_visible};
    use crate::share::capture::{CaptureKind, CaptureTarget};

    /// Опознанный источник координат: адрес HMONITOR или HWND (как `isize`), или неизвестен.
    pub(crate) enum SourceRef {
        Monitor(isize),
        Window(isize),
        Unknown,
    }

    /// Per-monitor DPI awareness v2: без неё `GetCursorInfo` вернёт масштабированные
    /// координаты. winit ставит режим сам при старте; повторный вызов безвреден.
    pub(crate) fn ensure_pm2() {
        // SAFETY: аргумент — константа-контекст DPI, не указатель; режим процесса меняется
        // до создания окон и повторный вызов безопасен (функция лишь вернёт отказ).
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    }

    /// Опознаёт источник показа: адрес из списка захватчика — HWND (окно) или HMONITOR
    /// (монитор); не опознался (id другой природы) — поиск по заголовку и размеру кадра.
    /// Не опознали вовсе — `Unknown`: курсор не отправляется, зритель его не ждёт.
    pub(crate) fn resolve_source(target: &CaptureTarget, frame: (u32, u32)) -> SourceRef {
        log::info!(
            "курсор: опознаю источник «{}», id {}, кадр {}×{}",
            target.label,
            target.id,
            frame.0,
            frame.1
        );
        match target.kind {
            CaptureKind::Window => {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_possible_wrap,
                    reason = "id источника SDK — адрес HWND, указатель размером с машинное слово: в isize ложится без потерь"
                )]
                let as_hwnd = target.id as isize;
                // SAFETY: IsWindow безопасна для любого значения дескриптора — невалидный
                // HWND она не разыменовывает, а возвращает 0.
                if unsafe { IsWindow(as_hwnd as HWND) } != 0 {
                    return SourceRef::Window(as_hwnd);
                }
                let label = target.label.clone();
                // SAFETY: перечисление синхронно: контекст замыкания жив в стеке вызывающего
                // до возврата enum_windows.
                match unsafe { enum_windows(&mut |hwnd| window_matches(hwnd, &label, frame)) } {
                    Some(handle) => SourceRef::Window(handle),
                    None => SourceRef::Unknown,
                }
            }
            CaptureKind::Screen => {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_possible_wrap,
                    reason = "id источника SDK — адрес HMONITOR, указатель размером с машинное слово: в isize ложится без потерь"
                )]
                let as_hmon = target.id as isize;
                if monitor_rect(as_hmon).is_some_and(|rect| rect_size(rect) == frame) {
                    return SourceRef::Monitor(as_hmon);
                }
                // SAFETY: перечисление синхронно: контекст замыкания жив в стеке вызывающего
                // до возврата enum_monitors.
                match unsafe {
                    enum_monitors(&mut |hmon| monitor_rect(hmon).is_some_and(|rect| rect_size(rect) == frame))
                } {
                    Some(handle) => SourceRef::Monitor(handle),
                    None => SourceRef::Unknown,
                }
            }
        }
    }

    #[expect(
        clippy::cast_sign_loss,
        reason = "разности сторон RECT после max(0) неотрицательны: размер монитора или окна не бывает отрицательным"
    )]
    fn rect_size(rect: RECT) -> (u32, u32) {
        (
            (rect.right - rect.left).max(0) as u32,
            (rect.bottom - rect.top).max(0) as u32,
        )
    }

    /// Прямоугольник монитора в виртуальном экране; адрес не HMONITOR — `None`.
    fn monitor_rect(handle: isize) -> Option<RECT> {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "cbSize — размер Win32-структуры MONITORINFO: десятки байт, в u32 помещается всегда"
        )]
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            rcMonitor: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            rcWork: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            dwFlags: 0,
        };
        // SAFETY: handle — адрес HMONITOR из перечисления системы (мониторы живут, пока
        // подсоединены) или списка захватчика; info — валидный локальный буфер с заданным
        // cbSize, как требует контракт GetMonitorInfoW.
        (unsafe { GetMonitorInfoW(handle as HMONITOR, &raw mut info) } != 0).then_some(info.rcMonitor)
    }

    fn window_matches(hwnd: isize, label: &str, frame: (u32, u32)) -> bool {
        let mut buf = [0u16; 512];
        #[expect(
            clippy::cast_sign_loss,
            clippy::cast_possible_truncation,
            clippy::cast_possible_wrap,
            reason = "буфер [u16; 512]: длина 512 помещается в i32-аргумент WinAPI, а возвращённое число скопированных символов неотрицательно"
        )]
        // SAFETY: hwnd жив — пришёл из EnumWindows и существует во время обратного вызова;
        // buf — локальный буфер достаточной длины, третий аргумент равен его ёмкости.
        let len = unsafe { GetWindowTextW(hwnd as HWND, buf.as_mut_ptr(), buf.len() as i32) } as usize;
        if len == 0 || len > label.len() || !buf[..len].iter().copied().eq(label.encode_utf16().take(len)) {
            return false;
        }
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: hwnd жив на время перечисления; rect — валидный локальный буфер под RECT.
        if unsafe { GetWindowRect(hwnd as HWND, &raw mut rect) } == 0 {
            return false;
        }
        rect_size(rect) == frame
    }

    /// Контекст перечисления: проверка и первый подходящий адрес.
    struct Probe<'a> {
        check: &'a mut dyn FnMut(isize) -> bool,
        found: Option<isize>,
    }

    /// Перечисление окон верхнего уровня до первого, для которого проверка вернула true.
    unsafe fn enum_windows(check: &mut dyn FnMut(isize) -> bool) -> Option<isize> {
        unsafe extern "system" fn procedure(hwnd: HWND, lparam: LPARAM) -> i32 {
            // SAFETY: lparam — адрес Probe, переданный вызовом EnumWindows ниже; перечисление
            // синхронно, контекст жив в стеке до возврата EnumWindows.
            let probe = unsafe { &mut *(lparam as *mut Probe<'_>) };
            if (probe.check)(hwnd as isize) {
                probe.found = Some(hwnd as isize);
                return 0; // 0 останавливает перечисление
            }
            1
        }
        let mut probe = Probe { check, found: None };
        // SAFETY: probe жив в стеке до возврата EnumWindows (перечисление синхронно), его
        // адрес передаётся в процедуру как контекст; процедура — валидный WNDENUMPROC.
        unsafe { EnumWindows(Some(procedure), &raw mut probe as LPARAM) };
        probe.found
    }

    /// Перечисление мониторов до первого подходящего.
    unsafe fn enum_monitors(check: &mut dyn FnMut(isize) -> bool) -> Option<isize> {
        unsafe extern "system" fn procedure(hmonitor: HMONITOR, _hdc: HDC, _rect: *mut RECT, lparam: LPARAM) -> i32 {
            // SAFETY: lparam — адрес Probe, переданный вызовом EnumDisplayMonitors ниже;
            // перечисление синхронно, контекст жив в стеке до возврата.
            let probe = unsafe { &mut *(lparam as *mut Probe<'_>) };
            if (probe.check)(hmonitor as isize) {
                probe.found = Some(hmonitor as isize);
                return 0;
            }
            1
        }
        let mut probe = Probe { check, found: None };
        // SAFETY: probe жив в стеке до возврата EnumDisplayMonitors (перечисление синхронно);
        // нулевые hdc и прямоугольник отсечения означают перечисление всех мониторов экрана.
        unsafe {
            EnumDisplayMonitors(
                std::ptr::null_mut(),
                std::ptr::null(),
                Some(procedure),
                &raw mut probe as LPARAM,
            )
        };
        probe.found
    }

    /// Позиция курсора в долях источника и видимость: `None` — источник неизвестен или
    /// курсор системы недоступен.
    pub(crate) fn read_cursor(source: &SourceRef) -> Option<((f32, f32), bool)> {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "cbSize — размер Win32-структуры CURSORINFO: десятки байт, в u32 помещается всегда"
        )]
        let mut info = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: info — валидный локальный буфер с заданным cbSize, как требует контракт
        // GetCursorInfo; функция заполняет его и не хранит указатель после возврата.
        if unsafe { GetCursorInfo(&raw mut info) } == 0 {
            return None;
        }
        let point = (info.ptScreenPos.x, info.ptScreenPos.y);
        let showing = (info.flags & CURSOR_SHOWING) != 0;
        match source {
            SourceRef::Monitor(handle) => {
                let rect = monitor_rect(*handle)?;
                let bounds = (rect.left, rect.top, rect.right, rect.bottom);
                Some((
                    normalize(point, (rect.left, rect.top), rect_size(rect)),
                    showing && monitor_visible(point, bounds),
                ))
            }
            SourceRef::Window(handle) => {
                let mut rect = RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                };
                // SAFETY: handle — HWND, опознанный при старте показа; закрытое окно даёт
                // отказ (0), который обработан ниже; rect — валидный локальный буфер.
                if unsafe { GetWindowRect(*handle as HWND, &raw mut rect) } == 0 {
                    return None;
                }
                let bounds = (rect.left, rect.top, rect.right, rect.bottom);
                // SAFETY: POINT передаётся значением; WindowFromPoint и GetAncestor принимают
                // любые координаты и дескрипторы, невалидные дают 0 — сравнение просто ложно.
                let over = unsafe { GetAncestor(WindowFromPoint(POINT { x: point.0, y: point.1 }), GA_ROOT) }
                    == *handle as HWND;
                Some((
                    normalize(point, (rect.left, rect.top), rect_size(rect)),
                    showing && window_visible(point, bounds, over),
                ))
            }
            SourceRef::Unknown => None,
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use crate::share::capture::CaptureTarget;

    pub(crate) enum SourceRef {
        Unknown,
    }

    pub(crate) fn resolve_source(_target: &CaptureTarget, _frame: (u32, u32)) -> SourceRef {
        SourceRef::Unknown
    }

    pub(crate) fn read_cursor(_source: &SourceRef) -> Option<((f32, f32), bool)> {
        None
    }
}
