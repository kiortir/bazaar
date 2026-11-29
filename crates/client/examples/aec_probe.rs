//! Зонд эхоподавления (спайк A8, `OPEN_WORK` OW-8): колонки играют речеподобную дорожку,
//! WASAPI loopback даёт референс AEC3, микрофон пишет через `Capture` — зонд меряет
//! подавление эха в дБ при нескольких задержках и оставляет WAV «до/после» для
//! прослушки. Запуск: `cargo run -p kiotalk-client --example aec_probe -- [секунды на
//! задержку] [задержки через запятую, мс]` — во время прогона слышен звук (~минута).
//! `KIOTALK_AEC_BYPASS=1` — абляция: тот же прогон с выключенным эхоподавителем
//! (WAV пишутся с пометкой `_ablation`), подавление должно схлопнуться в ноль.

// Отладочный инструмент: печатает в терминал и разворачивает ошибки настройки.
#![expect(
    clippy::print_stdout,
    clippy::expect_used,
    reason = "зонд живого звука: вывод в терминал и разворачивание ошибок настройки — его назначение"
)]
#![expect(
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "метрики зонда и COM-вызовы: энергии в f64, задержки в i32, стороны буферов в u32/i32 — значения заведомо в диапазоне; приёмы из audio/capture.rs"
)]
#![expect(
    clippy::borrow_as_ptr,
    reason = "COM-функции принимают сырые указатели на локальные переменные"
)]
#![expect(
    clippy::cast_ptr_alignment,
    reason = "буферы WASAPI выравниваются на границу выборки: u8-буфер читается как i16-стерео, как в аудио-тракте приложения"
)]

use std::{
    collections::VecDeque,
    ffi::c_void,
    ptr,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use kiotalk_client::audio::capture::Capture;
use livekit::webrtc::native::apm::AudioProcessingModule;
use windows_sys::{
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        Media::Audio::{
            AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX, eCapture, eConsole, eRender,
        },
        System::{
            Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree},
            Threading::{CreateEventW, WaitForSingleObject},
        },
    },
    core::{GUID, HRESULT, PCWSTR, PWSTR},
};

const RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
/// Кадр APM: 10 мс моно — столько ждут `process_reverse_stream` и `process_stream`.
const FRAME: usize = 480;
/// Буфер устройств: 200 мс в единицах по 100 нс.
const BUFFER_100NS: i64 = 2_000_000;
/// Столько нить ждёт событие устройства, прежде чем проверить флаг остановки.
const WAIT_MS: u32 = 200;
/// Дефолтный прогон: секунды на одну задержку и список задержек (мс).
const DEFAULT_SECONDS: u64 = 4;
const DEFAULT_DELAYS_MS: &[u32] = &[0, 20, 40, 60, 80, 100, 140, 180, 240];
/// Первая секунда каждой задержки — адаптация AEC3, из замера выбрасывается.
const SETTLE: Duration = Duration::from_secs(1);
/// Порог активности референса: RMS отсчётов выше этого — фаза «эхо звучит».
const ACTIVE_RMS: f64 = 500.0;
/// Дорожки «до/после» — в temp, прослушку делает человек после прогона.
const WAV_DIR: &str = "kiotalk-aec";

// COM-интерфейсы объявлены вручную: windows-sys 0.61 интерфейсов не содержит.
// Слот-раскладка и приёмы — те же, что в `audio/capture.rs`; добавляется
// `IAudioRenderClient` и флаги loopback/autoconvert.

type VtblSlot = usize;

#[repr(C)]
struct IMMDeviceEnumeratorVtbl {
    query_interface: VtblSlot,
    add_ref: VtblSlot,
    release: unsafe extern "system" fn(this: *mut IMMDeviceEnumerator) -> u32,
    enum_audio_endpoints: VtblSlot,
    get_default_audio_endpoint:
        unsafe extern "system" fn(*mut IMMDeviceEnumerator, i32, i32, *mut *mut IMMDevice) -> HRESULT,
    get_device: VtblSlot,
    register_callback: VtblSlot,
    unregister_callback: VtblSlot,
    reset_device: VtblSlot,
}

#[repr(C)]
struct IMMDeviceEnumerator {
    vtable: *const IMMDeviceEnumeratorVtbl,
}

#[repr(C)]
struct IMMDeviceVtbl {
    query_interface: VtblSlot,
    add_ref: VtblSlot,
    release: unsafe extern "system" fn(this: *mut IMMDevice) -> u32,
    activate: unsafe extern "system" fn(*mut IMMDevice, *const GUID, u32, *mut c_void, *mut *mut c_void) -> HRESULT,
    open_property_store: VtblSlot,
    get_id: unsafe extern "system" fn(*mut IMMDevice, *mut PWSTR) -> HRESULT,
    get_state: VtblSlot,
}

#[repr(C)]
struct IMMDevice {
    vtable: *const IMMDeviceVtbl,
}

#[repr(C)]
struct IAudioClientVtbl {
    query_interface: VtblSlot,
    add_ref: VtblSlot,
    release: unsafe extern "system" fn(this: *mut IAudioClient) -> u32,
    initialize:
        unsafe extern "system" fn(*mut IAudioClient, i32, u32, i64, i64, *const WAVEFORMATEX, PCWSTR) -> HRESULT,
    get_buffer_size: VtblSlot,
    get_stream_latency: VtblSlot,
    get_current_padding: unsafe extern "system" fn(*mut IAudioClient, *mut u32) -> HRESULT,
    is_format_supported: VtblSlot,
    get_mix_format: unsafe extern "system" fn(*mut IAudioClient, *mut *mut WAVEFORMATEX) -> HRESULT,
    get_device_period: VtblSlot,
    start: unsafe extern "system" fn(*mut IAudioClient) -> HRESULT,
    stop: unsafe extern "system" fn(*mut IAudioClient) -> HRESULT,
    reset: VtblSlot,
    set_event_handle: unsafe extern "system" fn(*mut IAudioClient, HANDLE) -> HRESULT,
    get_service: unsafe extern "system" fn(*mut IAudioClient, *const GUID, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct IAudioClient {
    vtable: *const IAudioClientVtbl,
}

#[repr(C)]
struct IAudioCaptureClientVtbl {
    query_interface: VtblSlot,
    add_ref: VtblSlot,
    release: unsafe extern "system" fn(this: *mut IAudioCaptureClient) -> u32,
    get_buffer: unsafe extern "system" fn(
        *mut IAudioCaptureClient,
        *mut *mut u8,
        *mut u32,
        *mut u32,
        *mut u64,
        *mut u64,
    ) -> HRESULT,
    release_buffer: unsafe extern "system" fn(*mut IAudioCaptureClient, u32) -> HRESULT,
    get_next_packet_size: unsafe extern "system" fn(*mut IAudioCaptureClient, *mut u32) -> HRESULT,
}

#[repr(C)]
struct IAudioCaptureClient {
    vtable: *const IAudioCaptureClientVtbl,
}

#[repr(C)]
struct IAudioRenderClientVtbl {
    query_interface: VtblSlot,
    add_ref: VtblSlot,
    release: unsafe extern "system" fn(this: *mut IAudioRenderClient) -> u32,
    get_buffer: unsafe extern "system" fn(*mut IAudioRenderClient, u32, *mut *mut u8) -> HRESULT,
    // ReleaseBuffer принимает флаги вторым аргументом: вызов с одним оставлял мусор
    // в регистре флагов — фиксация кадра ломалась, устройство не потребляло данные
    // (прогон 2026-11-29).
    release_buffer: unsafe extern "system" fn(*mut IAudioRenderClient, u32, u32) -> HRESULT,
}

#[repr(C)]
struct IAudioRenderClient {
    vtable: *const IAudioRenderClientVtbl,
}

const CLSID_MM_DEVICE_ENUMERATOR: GUID = GUID {
    data1: 0xBCDE_0395,
    data2: 0xE52F,
    data3: 0x467C,
    data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
};
const IID_MM_DEVICE_ENUMERATOR: GUID = GUID {
    data1: 0xA956_64D2,
    data2: 0x9614,
    data3: 0x4F35,
    data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
};
const IID_IAUDIO_CLIENT: GUID = GUID {
    data1: 0x1CB9_AD4C,
    data2: 0xDBFA,
    data3: 0x4C32,
    data4: [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
};
const IID_IAUDIO_CAPTURE_CLIENT: GUID = GUID {
    data1: 0xC8AD_BD64,
    data2: 0xE71E,
    data3: 0x48A0,
    data4: [0xA4, 0xDE, 0x18, 0x5C, 0x39, 0x5C, 0xD3, 0x17],
};
const IID_IAUDIO_RENDER_CLIENT: GUID = GUID {
    data1: 0xF294_ACFC,
    data2: 0x3146,
    data3: 0x4483,
    data4: [0xA7, 0xBF, 0xAD, 0xDC, 0xA7, 0xC2, 0x60, 0xE2],
};

/// Диагностика спайка: бисекция цепочки — какой запрос формата ломает `GetService`.
/// Все варианты на одной нити, без звука; рабочая цепочка приложения (`Capture::start`)
/// проверяется первой — как эталон в том же процессе.
fn service_experiment() {
    let (mic_tx, _mic_rx) = tokio::sync::mpsc::unbounded_channel();
    let (ended, _ended_rx) = tokio::sync::mpsc::unbounded_channel();
    let capture = Capture::start(None, mic_tx, ended);
    println!("эксп. Capture::start (тракт приложения): {}", capture.is_ok());
    drop(capture);

    for (name, flow) in [("eCapture", eCapture), ("eRender", eRender)] {
        for (kind, label) in [
            (Request::FloatFromMix, "float32 из микса (как в приложении)"),
            (Request::Pcm16, "PCM 16 бит"),
            (Request::RawMix, "сырой указатель микса"),
        ] {
            println!("эксп. {name} + {label}:");
            bisect_client(flow, kind);
        }
    }
}

/// Чем инициализировать клиент в бисекции.
#[derive(Clone, Copy)]
enum Request {
    /// Пересобранный float32 по параметрам микса — ровно то, что делает тракт приложения.
    FloatFromMix,
    /// PCM 16 бит.
    Pcm16,
    /// Владеющий указатель `GetMixFormat` без пересборки.
    RawMix,
}

/// Прогон одного варианта бисекции: активация, микс-формат, `Initialize`, событие,
/// `GetService` типизированного сервиса — каждая ступень с кодом возврата.
fn bisect_client(flow: i32, kind: Request) {
    let Some(client) = activate_default_device_flow(&IID_IAUDIO_CLIENT, flow) else {
        println!("  активация не удалась");
        return;
    };
    // SAFETY: клиент валиден; память формата освобождается по завершении варианта.
    let mix = unsafe { get_mix_info(client) };
    let Some((raw_mix, rate, channels)) = mix else {
        println!("  GetMixFormat не удался");
        return;
    };
    // Запрос по виду бисекции; `RawMix` идёт без пересборки.
    let rebuilt = match kind {
        Request::FloatFromMix => Some(WAVEFORMATEX {
            wFormatTag: 3, // IEEE float
            nChannels: channels as u16,
            nSamplesPerSec: rate,
            wBitsPerSample: 32,
            nBlockAlign: (channels as u16) * 4,
            nAvgBytesPerSec: rate * u32::from(channels as u16) * 4,
            cbSize: 0,
        }),
        Request::Pcm16 => Some(WAVEFORMATEX {
            wFormatTag: 1, // PCM
            nChannels: channels as u16,
            nSamplesPerSec: rate,
            wBitsPerSample: 16,
            nBlockAlign: (channels as u16) * 2,
            nAvgBytesPerSec: rate * u32::from(channels as u16) * 2,
            cbSize: 0,
        }),
        Request::RawMix => None,
    };
    let service_iid = if flow == eCapture {
        &IID_IAUDIO_CAPTURE_CLIENT
    } else {
        &IID_IAUDIO_RENDER_CLIENT
    };
    // SAFETY: клиент валиден; формат — локальная структура или указатель микса, живёт
    // до возврата из Initialize; событие и сервис освобождаются до конца варианта.
    unsafe {
        let format_ptr: *const WAVEFORMATEX = match &rebuilt {
            Some(request) => request,
            None => raw_mix,
        };
        let hr = ((*(*client).vtable).initialize)(
            client,
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            BUFFER_100NS,
            0,
            format_ptr,
            ptr::null(),
        );
        println!("  Initialize: 0x{hr:08X}");
        if hr != 0 {
            CoTaskMemFree(raw_mix.cast::<c_void>());
            ((*(*client).vtable).release)(client);
            return;
        }
        let event = CreateEventW(ptr::null(), 0, 0, ptr::null());
        let hr_event = ((*(*client).vtable).set_event_handle)(client, event);
        println!("  SetEvent: 0x{hr_event:08X}");
        let mut out = ptr::null_mut();
        let hr_service = ((*(*client).vtable).get_service)(client, service_iid, &mut out);
        println!("  GetService: 0x{hr_service:08X}, сервис получен: {}", !out.is_null());
        if !out.is_null() {
            ((*(*out.cast::<IAudioCaptureClient>()).vtable).release)(out.cast::<IAudioCaptureClient>());
        }
        if !event.is_null() {
            ((*(*client).vtable).stop)(client);
            CloseHandle(event);
        }
        ((*(*client).vtable).release)(client);
        CoTaskMemFree(raw_mix.cast::<c_void>());
    }
}

/// `GetMixFormat` с разбором полей: владеющий указатель, темп, каналы.
/// Поля пакед-структуры читаются копированием в локальные.
/// SAFETY: клиент валиден; формат возвращается владеющим (`CoTaskMemFree`).
unsafe fn get_mix_info(client: *mut IAudioClient) -> Option<(*mut WAVEFORMATEX, u32, u32)> {
    // SAFETY: см. док функции.
    unsafe {
        let mut format = ptr::null_mut();
        let hr = ((*(*client).vtable).get_mix_format)(client, &mut format);
        if hr != 0 || format.is_null() {
            println!("  GetMixFormat: 0x{hr:08X}");
            return None;
        }
        let (rate, channels) = {
            let read = format.read_unaligned();
            (read.nSamplesPerSec, u32::from(read.nChannels))
        };
        Some((format, rate, channels))
    }
}

/// Активация на устройстве по заданному потоку данных (render/capture).
fn activate_default_device_flow(iid: &GUID, flow: i32) -> Option<*mut IAudioClient> {
    init_com();
    let enumerator = com_enumerator()?;
    let mut device = ptr::null_mut();
    // SAFETY: энумератор валиден; устройство возвращается владеющим указателем.
    let hr = unsafe { ((*(*enumerator).vtable).get_default_audio_endpoint)(enumerator, flow, eConsole, &mut device) };
    if hr != 0 || device.is_null() {
        println!("GetDefaultAudioEndpoint: 0x{hr:08X}");
        // SAFETY: энумератор валиден.
        unsafe {
            ((*(*enumerator).vtable).release)(enumerator);
        }
        return None;
    }
    let mut out = ptr::null_mut();
    // SAFETY: устройство и энумератор валидны; release — сразу после последнего вызова.
    unsafe {
        ((*(*device).vtable).activate)(device, iid, CLSCTX_INPROC_SERVER, ptr::null_mut(), &mut out);
        ((*(*device).vtable).release)(device);
        ((*(*enumerator).vtable).release)(enumerator);
    }
    if out.is_null() {
        None
    } else {
        Some(out.cast::<IAudioClient>())
    }
}

fn main() {
    env_logger::init();
    // Диагностика среды (матрица устройство×флаги×сервис) — по запросу: значением
    // переменной. В обычном прогоне не нужна: итак видно по отказам открытия.
    if std::env::var_os("KIOTALK_AEC_EXPERIMENT").is_some() {
        service_experiment();
        return;
    }
    let mut args = std::env::args().skip(1);
    let seconds: u64 = args.next().and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_SECONDS);
    let delays: Vec<u32> = match args.next() {
        Some(v) => v.split(',').filter_map(|d| d.trim().parse().ok()).collect(),
        None => DEFAULT_DELAYS_MS.to_vec(),
    };
    println!("прогон: {seconds} с на задержку, задержки {delays:?} — звук играет, можно говорить поверх");
    let bypass = std::env::var_os("KIOTALK_AEC_BYPASS").is_some();
    if bypass {
        println!("абляция: эхоподавитель выключен (KIOTALK_AEC_BYPASS) — подавление должно уйти в ноль");
    }

    let stop = Arc::new(AtomicBool::new(false));
    let playing = Arc::new(AtomicBool::new(false));
    // Дорожка «дальний конец» на весь прогон: всплески шума 2,5 с и паузы 1 с.
    let far_end = Arc::new(Mutex::new(VecDeque::from(far_end_timeline(seconds, delays.len()))));
    // Референс (loopback колонок): APM-цикл вычитывает под объём микрофона.
    let reference = Arc::new(Mutex::new(VecDeque::<i16>::new()));

    let render_thread = {
        let stop = stop.clone();
        let far_end = far_end.clone();
        let playing = playing.clone();
        thread::Builder::new()
            .name("aec-render".into())
            .spawn(move || render_loop(&stop, &far_end, &playing))
            .expect("нить вывода запускается")
    };
    let loopback_thread = {
        let stop = stop.clone();
        let reference = reference.clone();
        thread::Builder::new()
            .name("aec-loopback".into())
            .spawn(move || loopback_loop(&stop, &reference))
            .expect("нить loopback запускается")
    };
    let (mic_tx, mut mic_rx) = tokio::sync::mpsc::unbounded_channel();
    let (ended, mut ended_rx) = tokio::sync::mpsc::unbounded_channel();
    let capture = Capture::start(None, mic_tx, ended).expect("микрофон захвачен");
    let _guard = capture; // живёт до конца прогона
    // Вывод мог не открыться (нет колонок, занято устройство): ждём флаг с тайм-аутом,
    // иначе зонд зависал бы в вечном ожидании.
    let playing_deadline = Instant::now() + Duration::from_secs(5);
    while !playing.load(Ordering::Relaxed) {
        if Instant::now() >= playing_deadline {
            println!("вывод звука не стартовал за 5 с — прогон невозможен");
            stop.store(true, Ordering::Relaxed);
            let _ = render_thread.join();
            let _ = loopback_thread.join();
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }

    let mut summary = Vec::new();
    for &delay_ms in &delays {
        let stats = run_delay(delay_ms, seconds, bypass, &mut mic_rx, &mut ended_rx, &reference);
        println!(
            "задержка {delay_ms:>3} мс: подавление {:>5.1} дБ (эхо {:.1} дБ → остаток {:.1} дБ; корреляция с референсом {:.2} → {:.2})",
            stats.suppression_db, stats.echo_db, stats.residual_db, stats.correlation_raw, stats.correlation_after
        );
        summary.push((delay_ms, stats));
    }
    stop.store(true, Ordering::Relaxed);
    let _ = render_thread.join();
    let _ = loopback_thread.join();

    if let Some((delay, stats)) = summary
        .iter()
        .max_by(|a, b| a.1.suppression_db.total_cmp(&b.1.suppression_db))
    {
        println!(
            "\nитог: лучшее подавление {:.1} дБ на задержке {delay} мс; дорожки до/после — в %TEMP%\\{WAV_DIR}\\ по каждой задержке",
            stats.suppression_db
        );
    }
}

/// Статистика одной задержки.
struct DelayStats {
    suppression_db: f64,
    echo_db: f64,
    residual_db: f64,
    correlation_raw: f64,
    correlation_after: f64,
}

/// Накопитель корреляции Пирсона по парам отсчётов (микрофон, референс): падение
/// корреляции после обработки — прямое свидетельство, что удаляется именно
/// коррелированное с референсом эхо, а не весь сигнал разом.
#[derive(Default)]
struct CorrelationAccum {
    pairs: f64,
    sum_mic: f64,
    sum_ref: f64,
    sum_mic_sq: f64,
    sum_ref_sq: f64,
    sum_product: f64,
}

impl CorrelationAccum {
    fn push(&mut self, mic: &[i16], reference: &[i16]) {
        for (&m, &r) in mic.iter().zip(reference) {
            let (m, r) = (f64::from(m), f64::from(r));
            self.pairs += 1.0;
            self.sum_mic += m;
            self.sum_ref += r;
            self.sum_mic_sq += m * m;
            self.sum_ref_sq += r * r;
            self.sum_product += m * r;
        }
    }

    fn coefficient(&self) -> f64 {
        if self.pairs < 2.0 {
            return 0.0;
        }
        let covariance = self.sum_product - self.sum_mic * self.sum_ref / self.pairs;
        let mic_variance = self.sum_mic_sq - self.sum_mic * self.sum_mic / self.pairs;
        let ref_variance = self.sum_ref_sq - self.sum_ref * self.sum_ref / self.pairs;
        let denominator = (mic_variance * ref_variance).sqrt();
        if denominator <= 0.0 {
            0.0
        } else {
            (covariance / denominator).clamp(-1.0, 1.0)
        }
    }
}

/// Прогон одной задержки: свежий APM (адаптация с нуля), первые `SETTLE` — на адаптацию,
/// дальше суммы по активным фазам референса; WAV «до/после» пишется целиком.
/// `bypass` выключает только эхоподавитель, остальные обработки тракта работают —
/// абляция показывает, откуда берётся подавление.
fn run_delay(
    delay_ms: u32,
    seconds: u64,
    bypass: bool,
    mic_rx: &mut tokio::sync::mpsc::UnboundedReceiver<Vec<i16>>,
    ended_rx: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    reference: &Mutex<VecDeque<i16>>,
) -> DelayStats {
    let mut apm = AudioProcessingModule::new(!bypass, false, true, false);
    let dir = std::env::temp_dir().join(WAV_DIR);
    let _ = std::fs::create_dir_all(&dir);
    // WAV абляции не затирают записи основного прогона — прослушка сравнивает обе.
    let label = if bypass { "_ablation" } else { "" };
    let mut before = WavDump::create(&dir.join(format!("aec_{delay_ms}ms{label}_before.wav")));
    let mut after = WavDump::create(&dir.join(format!("aec_{delay_ms}ms{label}_after.wav")));
    let started = Instant::now();
    let run_for = Duration::from_secs(seconds) + SETTLE;
    let mut mic_assembler = MicAssembler::default();
    let mut raw_energy = 0.0f64;
    let mut processed_energy = 0.0f64;
    let mut active_samples = 0usize;
    let mut correlation_raw = CorrelationAccum::default();
    let mut correlation_after = CorrelationAccum::default();
    while started.elapsed() < run_for {
        // Смерть тракта захвата приходит каналом: печать причины — диагностика спайка.
        if let Ok(reason) = ended_rx.try_recv() {
            println!("  тракт захвата остановился: {reason}");
            return DelayStats {
                suppression_db: 0.0,
                echo_db: 0.0,
                residual_db: 0.0,
                correlation_raw: 0.0,
                correlation_after: 0.0,
            };
        }
        let Ok(chunk) = mic_rx.try_recv() else {
            thread::sleep(Duration::from_millis(5));
            continue;
        };
        mic_assembler.push(&chunk);
        while let Some(mut frame) = mic_assembler.next_frame() {
            let reference_frame = pull_reference(reference, frame.len());
            before.append(&frame);
            // Обратный поток — до прямого, задержка — перед прямым (порядок APM).
            let mut reverse = reference_frame;
            let _ = apm.process_reverse_stream(&mut reverse, RATE as i32, 1);
            let _ = apm.set_stream_delay_ms(delay_ms as i32);
            let raw: f64 = frame.iter().map(|&s| i64::from(s).pow(2)).sum::<i64>() as f64;
            let raw_frame = frame.clone();
            let _ = apm.process_stream(&mut frame, RATE as i32, 1);
            after.append(&frame);
            // Активная фаза: референс слышен — подавление считается только на нём.
            let reference_rms =
                (reverse.iter().map(|&s| i64::from(s).pow(2)).sum::<i64>() as f64 / reverse.len() as f64).sqrt();
            if reference_rms > ACTIVE_RMS && started.elapsed() >= SETTLE {
                raw_energy += raw;
                processed_energy += frame.iter().map(|&s| i64::from(s).pow(2)).sum::<i64>() as f64;
                active_samples += frame.len();
                correlation_raw.push(&raw_frame, &reverse);
                correlation_after.push(&frame, &reverse);
            }
        }
    }
    println!("  (активных отсчётов: {active_samples})");
    let rms = |energy: f64| (energy / (active_samples.max(1) as f64)).sqrt().max(1.0);
    let echo_db = 20.0 * rms(raw_energy).log10();
    let residual_db = 20.0 * rms(processed_energy).log10();
    DelayStats {
        suppression_db: echo_db - residual_db,
        echo_db,
        residual_db,
        correlation_raw: correlation_raw.coefficient(),
        correlation_after: correlation_after.coefficient(),
    }
}

/// Сборщик кадров по 480 из чанков захвата произвольной длины.
#[derive(Default)]
struct MicAssembler {
    leftover: Vec<i16>,
}

impl MicAssembler {
    fn push(&mut self, chunk: &[i16]) {
        self.leftover.extend_from_slice(chunk);
    }

    fn next_frame(&mut self) -> Option<Vec<i16>> {
        if self.leftover.len() < FRAME {
            return None;
        }
        Some(self.leftover.drain(..FRAME).collect())
    }
}

/// Вычитывает из loopback столько же отсчётов, сколько пришло от микрофона; недостача —
/// тишина (старт прогона, рассинхрон каналов — метрика на активных фазах устойчива).
fn pull_reference(reference: &Mutex<VecDeque<i16>>, len: usize) -> Vec<i16> {
    let mut queue = reference.lock().unwrap_or_else(PoisonError::into_inner);
    // Очередь ограничена 2 с: если микрофон отстаёт, старое выбрасывается.
    while queue.len() > RATE as usize * 2 {
        queue.pop_front();
    }
    (0..len).map(|_| queue.pop_front().unwrap_or(0)).collect()
}

/// Дорожка «дальний конец» на весь прогон: моно f32 — `(секунды на задержку + 1) ×
/// число задержек` секунд, блоки шума по 250 мс, каждый пятый — пауза. Широкополосный
/// сигнал, на нём AEC3 адаптируется быстрее всего. Темп дорожки не обязан совпадать
/// с темпом микса: референсом служит сам поток loopback, который ресемплер приводит
/// к 48 кГц — вместе со всеми искажениями воспроизведения. Потребление — отсчёт на
/// кадр (`fill_stereo` дублирует моно в оба канала).
fn far_end_timeline(seconds: u64, delays: usize) -> Vec<f32> {
    // Длина — в отсчётах: весь прогон. Путаница блоков и отсчётов давала дорожку
    // 8,6 с на 45-секундный прогон — после её конца колонки играли тишину
    // (прогон 2026-11-29).
    let total = RATE as usize * (seconds.max(1) as usize + 1) * delays;
    let block = RATE as usize / 4; // блок 250 мс
    let mut samples = Vec::with_capacity(total);
    let mut noise = 0x1234_5678_u64;
    let mut next = || {
        noise ^= noise << 13;
        noise ^= noise >> 7;
        noise ^= noise << 17;
        ((noise & 0xFFFF) as i32 - 0x8000) as f32 / 98_304.0 // /32768/3
    };
    let mut block_index = 0;
    while samples.len() < total {
        // Каждый пятый блок — пауза: у AEC3 есть фазы «речь — тишина».
        let loud = block_index % 5 != 4;
        for _ in 0..block {
            samples.push(if loud { next() } else { 0.0 });
        }
        block_index += 1;
    }
    samples
}

/// Вывод дорожки в колонки: shared-mode, 48 кГц стерео PCM с автопреобразованием,
/// событийный цикл. Дорожка длиной в прогон доигрывает до его конца.
fn render_loop(stop: &AtomicBool, far_end: &Mutex<VecDeque<f32>>, playing: &AtomicBool) {
    // Вывод открывается после loopback: одновременный Initialize двух клиентов
    // одного устройства отвечает DEVICE_IN_USE.
    thread::sleep(Duration::from_millis(500));
    init_com();
    let Some((client, render, event)) = open_render_client() else {
        println!("вывод звука не открылся: зонд требует колонки");
        return;
    };
    playing.store(true, Ordering::Relaxed);
    let started = Instant::now();
    let mut consumed = 0usize;
    let mut drained_reported = false;
    while !stop.load(Ordering::Relaxed) {
        // SAFETY: событие валидно; ожидание с тайм-аутом даёт проверку флага остановки.
        // Событие автосбрасываемое: первое ожидание потребляет сигнал — второй проверки
        // не нужно, с ней буфер заполнялся урывками (прогон 2026-11-29).
        unsafe { WaitForSingleObject(event, WAIT_MS) };
        let mut padding = 0u32;
        // SAFETY: клиент валиден; padding пишется в переданный указатель.
        unsafe { ((*(*client).vtable).get_current_padding)(client, &mut padding) };
        let buffer_frames = (BUFFER_100NS as u32 / 10_000) * RATE / 1000;
        let free = buffer_frames.saturating_sub(padding) / (FRAME as u32) * (FRAME as u32);
        if free == 0 {
            continue;
        }
        // SAFETY: клиент и render-интерфейс валидны; буфер освобождается тем же числом кадров.
        unsafe {
            let mut buffer = ptr::null_mut();
            if ((*(*render).vtable).get_buffer)(render, free, &mut buffer) != 0 || buffer.is_null() {
                continue;
            }
            let out = std::slice::from_raw_parts_mut(buffer.cast::<f32>(), free as usize * CHANNELS as usize);
            let taken = {
                let mut queue = far_end.lock().unwrap_or_else(PoisonError::into_inner);
                fill_stereo(out, &mut queue)
            };
            ((*(*render).vtable).release_buffer)(render, free, 0);
            consumed += free as usize;
            // Дорожка короче прогона — колонки молчат до конца: момент виден сразу,
            // а не по разнице чисел после прогона (затухание на 22,5 с, прогон 2026-11-29).
            if !drained_reported && taken < free as usize {
                drained_reported = true;
                println!(
                    "render: дорожка кончилась на {:.1} с — дальше до конца прогона тишина",
                    started.elapsed().as_secs_f64()
                );
            }
        }
    }
    println!("render: проиграно {consumed} отсчётов");
    // SAFETY: клиент валиден.
    unsafe { ((*(*client).vtable).stop)(client) };
    // SAFETY: хэндл создан этой нитью и закрывается ровно один раз.
    unsafe { CloseHandle(event) };
}

/// Заполняет стерео-буфер из моно-дорожки: один отсчёт на кадр — дублируется в оба
/// канала, после конца дорожки — тишина. Возвращает число взятых отсчётов.
/// Заполнение по слотам (два pop на кадр, отсчёты попеременно L/R) исчерпывало
/// дорожку вдвое быстрее реального времени: на 22,5 с прогона она кончалась, и
/// колонки играли тишину до конца — так выглядело «затухание вывода»
/// (прогон 2026-11-29, разбор OW-8).
fn fill_stereo(out: &mut [f32], queue: &mut VecDeque<f32>) -> usize {
    let mut taken = 0usize;
    for frame in out.chunks_exact_mut(CHANNELS as usize) {
        match queue.pop_front() {
            Some(sample) => {
                taken += 1;
                for slot in frame.iter_mut() {
                    *slot = sample;
                }
            }
            None => {
                for slot in frame.iter_mut() {
                    *slot = 0.0;
                }
            }
        }
    }
    taken
}

/// Loopback колонок: тот же устройство-вывод с флагом `LOOPBACK` — в референс идёт
/// ровно то, что играется из колонок, в моно i16.
fn loopback_loop(stop: &AtomicBool, reference: &Mutex<VecDeque<i16>>) {
    init_com();
    let Some((client, capture, event, mix_rate)) = open_loopback_client() else {
        println!("loopback колонок не открылся: референс недоступен, подавление не измерить");
        return;
    };
    // Ресемплер референса по фактическому темпу микса: референс обязан совпадать
    // по времени с тем сигналом, который микрофон слышит из колонок.
    let mut resampler = LinearUpsample::new(mix_rate, RATE);
    let mut captured = 0usize;
    while !stop.load(Ordering::Relaxed) {
        // SAFETY: событие валидно; ожидание с тайм-аутом даёт проверку флага остановки.
        unsafe { WaitForSingleObject(event, WAIT_MS) };
        loop {
            let mut packet = 0u32;
            // SAFETY: capture-интерфейс валиден.
            unsafe { ((*(*capture).vtable).get_next_packet_size)(capture, &mut packet) };
            if packet == 0 {
                break;
            }
            let mut data = ptr::null_mut();
            let mut frames = 0u32;
            let mut flags = 0u32;
            // SAFETY: capture-интерфейс валиден; буфер освобождается сразу после копии.
            unsafe {
                ((*(*capture).vtable).get_buffer)(
                    capture,
                    &mut data,
                    &mut frames,
                    &mut flags,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if data.is_null() {
                break;
            }
            // SAFETY: data указывает на frames×2 каналов i16 и живёт до ReleaseBuffer ниже.
            let stereo = unsafe { std::slice::from_raw_parts(data.cast::<f32>(), frames as usize * CHANNELS as usize) };
            let silent = flags & (AUDCLNT_BUFFERFLAGS_SILENT as u32) != 0;
            {
                let mut queue = reference.lock().unwrap_or_else(PoisonError::into_inner);
                for pair in stereo.chunks_exact(CHANNELS as usize) {
                    // Float32 микс в моно усреднением каналов.
                    let mono = if silent { 0.0 } else { f32::midpoint(pair[0], pair[1]) };
                    // Ресемплер микса в темп APM (48 кГц) линейной интерполяцией.
                    for converted in resampler.push(mono) {
                        queue.push_back((converted * 32_767.0).clamp(-32_767.0, 32_767.0) as i16);
                        captured += 1;
                    }
                }
            }
            // SAFETY: см. get_buffer выше.
            unsafe { ((*(*capture).vtable).release_buffer)(capture, frames) };
        }
    }
    println!("loopback: захвачено {captured} отсчётов референса");
    // SAFETY: клиент валиден.
    unsafe { ((*(*client).vtable).stop)(client) };
    // SAFETY: хэндл создан этой нитью.
    unsafe { CloseHandle(event) };
}

/// Рендер-клиент (48 кГц стерео PCM, shared + autoconvert) и его `IAudioRenderClient`.
fn open_render_client() -> Option<(*mut IAudioClient, *mut IAudioRenderClient, HANDLE)> {
    println!("открываю вывод");
    let client = activate_default_device(&IID_IAUDIO_CLIENT)?;
    println!("устройство активировано");
    let event = event_handle()?;
    let Some((format, _)) = mix_format(client) else {
        // SAFETY: парное освобождение к CreateEventW.
        unsafe { CloseHandle(event) };
        return None;
    };
    // SAFETY: клиент валиден; формат — владеющий указатель GetMixFormat, живёт до
    // возврата из Initialize и освобождается сразу после него.
    unsafe {
        let mut hr = 0;
        for attempt in 0..5 {
            hr = ((*(*client).vtable).initialize)(
                client,
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                BUFFER_100NS,
                0,
                format,
                ptr::null(),
            );
            if hr != 0x8889_0008_u32 as HRESULT {
                break;
            }
            // AUDCLNT_E_DEVICE_IN_USE: устройство ещё отпускает прежнего владельца.
            thread::sleep(Duration::from_millis(300));
            let _ = attempt;
        }
        CoTaskMemFree(format.cast::<c_void>());
        if hr != 0 {
            println!("Initialize (render): 0x{hr:08X}");
            return None;
        }
    }
    // Порядок — как в работающем тракте приложения (audio/capture.rs):
    // initialize → событие → сервис → старт. Прогон 2026-11-28: сервис, запрошенный
    // после Start, отвечал E_NOINTERFACE на любой IID, включая IUnknown.
    // SAFETY: клиент и событие валидны.
    unsafe {
        if ((*(*client).vtable).set_event_handle)(client, event) != 0 {
            println!("обработчик события не поставлен");
            CloseHandle(event);
            return None;
        }
    }
    let render = service(client, &IID_IAUDIO_RENDER_CLIENT)?.cast::<IAudioRenderClient>();
    // SAFETY: клиент валиден; сервис уже забран — старт не может его отобрать.
    unsafe {
        if ((*(*client).vtable).start)(client) != 0 {
            println!("вывод не стартовал");
            CloseHandle(event);
            return None;
        }
    }
    Some((client, render, event))
}

/// Loopback-клиент: тот же вывод, флаг `LOOPBACK`, тот же формат прогона; сервис —
/// `IAudioCaptureClient`.
fn open_loopback_client() -> Option<(*mut IAudioClient, *mut IAudioCaptureClient, HANDLE, u32)> {
    println!("открываю loopback");
    let client = activate_default_device(&IID_IAUDIO_CLIENT)?;
    println!("loopback устройство активировано");
    let event = event_handle()?;
    let Some((format, rate)) = mix_format(client) else {
        // SAFETY: парное освобождение к CreateEventW.
        unsafe { CloseHandle(event) };
        return None;
    };
    // SAFETY: клиент валиден; формат — владеющий указатель GetMixFormat, живёт до
    // возврата из Initialize; флаг LOOPBACK снимает поток вывода как capture.
    unsafe {
        let mut hr = 0;
        for attempt in 0..5 {
            hr = ((*(*client).vtable).initialize)(
                client,
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                BUFFER_100NS,
                0,
                format,
                ptr::null(),
            );
            if hr != 0x8889_0008_u32 as HRESULT {
                break;
            }
            thread::sleep(Duration::from_millis(300));
            let _ = attempt;
        }
        CoTaskMemFree(format.cast::<c_void>());
        if hr != 0 {
            println!("Initialize (loopback): 0x{hr:08X}");
            CloseHandle(event);
            return None;
        }
        // Порядок — как в open_render_client: сервис до старта (прогон 2026-11-28).
        if ((*(*client).vtable).set_event_handle)(client, event) != 0 {
            println!("обработчик события loopback не поставлен");
            CloseHandle(event);
            return None;
        }
    }
    let capture = service(client, &IID_IAUDIO_CAPTURE_CLIENT)?.cast::<IAudioCaptureClient>();
    // SAFETY: клиент валиден; сервис уже забран.
    unsafe {
        if ((*(*client).vtable).start)(client) != 0 {
            println!("loopback не стартовал");
            CloseHandle(event);
            return None;
        }
    }
    Some((client, capture, event, rate))
}

/// Формат устройства вывода через `GetMixFormat` (как в тракте приложения): зонд
/// играется и пишется в родном формате микса (float32), конверсия в i16 моно
/// 48 кГц — на местах. Возвращает владеющий указатель и темп микса: вызывающий
/// передаёт формат в `Initialize`, освобождает `CoTaskMemFree`, а темпом строит
/// ресемплер референса.
fn mix_format(client: *mut IAudioClient) -> Option<(*mut WAVEFORMATEX, u32)> {
    let mut format = ptr::null_mut();
    // SAFETY: клиент валиден; формат возвращается владеющим (CoTaskMemFree).
    let hr = unsafe { ((*(*client).vtable).get_mix_format)(client, &mut format) };
    if hr != 0 || format.is_null() {
        println!("GetMixFormat: 0x{hr:08X}");
        return None;
    }
    // SAFETY: чтение полей пакед-структуры копированием в локальные.
    let (rate, channels, bits, tag) = unsafe {
        let read = format.read_unaligned();
        (
            read.nSamplesPerSec,
            read.nChannels,
            read.wBitsPerSample,
            read.wFormatTag,
        )
    };
    println!("формат микса: {rate} Гц, {channels} каналов, {bits} бит");
    if tag != 3 && !(tag == 0xFFFE && bits == 32) {
        // 3 = IEEE float: микс Windows практически всегда float32; иначе конверсию не пишем.
        println!("формат микса не float32 (тег {tag}, {bits} бит) — зонд его не конвертирует");
        // SAFETY: парное освобождение к GetMixFormat.
        unsafe { CoTaskMemFree(format.cast::<c_void>()) };
        return None;
    }
    Some((format, rate))
}

/// Активирует `IAudioClient` на устройстве вывода по умолчанию (консольная роль).
fn activate_default_device(iid: &GUID) -> Option<*mut IAudioClient> {
    let enumerator = com_enumerator()?;
    let mut device = ptr::null_mut();
    // SAFETY: энумератор валиден; устройство возвращается владеющим указателем.
    let hr =
        unsafe { ((*(*enumerator).vtable).get_default_audio_endpoint)(enumerator, eRender, eConsole, &mut device) };
    // SAFETY: энумератор валиден; release — сразу после последнего вызова.
    unsafe {
        if hr != 0 || device.is_null() {
            println!("GetDefaultAudioEndpoint: 0x{hr:08X}");
            ((*(*enumerator).vtable).release)(enumerator);
            return None;
        }
    }
    let mut out = ptr::null_mut();
    // SAFETY: устройство валидно; результат — интерфейс с одним счётчиком ссылок.
    let hr = unsafe { ((*(*device).vtable).activate)(device, iid, CLSCTX_INPROC_SERVER, ptr::null_mut(), &mut out) };
    // SAFETY: устройство и энумератор валидны; release — сразу после последнего вызова.
    unsafe {
        ((*(*device).vtable).release)(device);
        ((*(*enumerator).vtable).release)(enumerator);
    }
    if out.is_null() {
        println!("Activate: 0x{hr:08X}");
        None
    } else {
        Some(out.cast::<IAudioClient>())
    }
}

/// Сервис клиента по IID; указатель без типизации — приводится на месте вызова.
fn service(client: *mut IAudioClient, iid: &GUID) -> Option<*mut c_void> {
    let mut out = ptr::null_mut();
    // SAFETY: клиент валиден.
    let hr = unsafe { ((*(*client).vtable).get_service)(client, iid, &mut out) };
    if out.is_null() {
        println!("GetService: 0x{hr:08X}");
        None
    } else {
        Some(out)
    }
}

/// Энумератор устройств в MTA-квартире текущего потока.
fn com_enumerator() -> Option<*mut IMMDeviceEnumerator> {
    init_com();
    let mut out = ptr::null_mut();
    // SAFETY: CLSID и IID парные, out владеющий.
    let hr = unsafe {
        CoCreateInstance(
            &CLSID_MM_DEVICE_ENUMERATOR,
            ptr::null_mut(),
            CLSCTX_INPROC_SERVER,
            &IID_MM_DEVICE_ENUMERATOR,
            &mut out,
        )
    };
    if out.is_null() {
        println!("CoCreateInstance: 0x{hr:08X}");
        None
    } else {
        Some(out.cast::<IMMDeviceEnumerator>())
    }
}

/// COM MTA на текущем потоке: вывод и loopback живут в собственных нитях зонда.
fn init_com() {
    // SAFETY: lpvReserved при инициализации — ровно null; RpcEChangedMode не мешает:
    // MTA-квартира уже есть у потока примера.
    unsafe {
        CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32);
    }
}

/// Событие с автосбросом для событийного цикла устройства.
fn event_handle() -> Option<HANDLE> {
    // SAFETY: атрибуты и имя не задаются — null допустим.
    let event = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
    if event.is_null() { None } else { Some(event) }
}

/// Минимальный WAV-писатель (16 бит, моно, 48 кГц): заголовок правится при падении
/// владения — прослушку записей делает человек; собственный, чтобы не тянуть
/// зависимость в отладочный пример.
struct WavDump {
    file: Option<std::fs::File>,
    samples: u64,
}

impl WavDump {
    fn create(path: &std::path::Path) -> Self {
        use std::io::Write as _;
        let mut file = std::fs::File::create(path).ok();
        if let Some(open) = file.as_mut() {
            let _ = open.write_all(&wav_header());
        }
        Self { file, samples: 0 }
    }

    fn append(&mut self, samples: &[i16]) {
        use std::io::Write as _;
        if let Some(file) = self.file.as_mut() {
            let mut bytes = Vec::with_capacity(samples.len() * 2);
            for sample in samples {
                bytes.extend_from_slice(&sample.to_le_bytes());
            }
            let _ = file.write_all(&bytes);
            self.samples += samples.len() as u64;
        }
    }
}

impl Drop for WavDump {
    fn drop(&mut self) {
        use std::io::{Seek, SeekFrom, Write as _};
        if let Some(file) = self.file.as_mut() {
            let data_bytes = self.samples * 2;
            let _ = file.seek(SeekFrom::Start(4));
            let _ = file.write_all(&(36 + data_bytes).to_le_bytes());
            let _ = file.seek(SeekFrom::Start(40));
            let _ = file.write_all(&data_bytes.to_le_bytes());
        }
    }
}

/// Линейный интерполятор темпа: вход моно f32 по одному отсчёту, выход — пачками
/// по мере накопления. Шаг = вход/выход (147/160 для 44,1 к → 48 к).
struct LinearUpsample {
    ratio: f64,
    position: f64,
    prev: f32,
}

impl LinearUpsample {
    fn new(input_rate: u32, output_rate: u32) -> Self {
        Self {
            ratio: f64::from(input_rate) / f64::from(output_rate),
            position: 0.0,
            prev: 0.0,
        }
    }

    /// Подаёт входной отсчёт и выдаёт все выходные, чьи позиции покрылись.
    fn push(&mut self, sample: f32) -> Vec<f32> {
        let mut out = Vec::new();
        let mut position = self.position + self.ratio;
        while position >= 1.0 {
            position -= 1.0;
            let t = position as f32;
            out.push(self.prev + (sample - self.prev) * t);
        }
        self.position = position;
        self.prev = sample;
        out
    }
}

/// WAV-заголовок PCM 16 бит моно 48 кГц с нулевыми размерами (правит `Drop`).
fn wav_header() -> [u8; 44] {
    let mut header = [0u8; 44];
    header[0..4].copy_from_slice(b"RIFF");
    header[8..12].copy_from_slice(b"WAVE");
    header[12..16].copy_from_slice(b"fmt ");
    header[16..20].copy_from_slice(&16u32.to_le_bytes());
    header[20..22].copy_from_slice(&1u16.to_le_bytes());
    header[22..24].copy_from_slice(&1u16.to_le_bytes());
    header[24..28].copy_from_slice(&RATE.to_le_bytes());
    header[28..32].copy_from_slice(&(RATE * 2).to_le_bytes());
    header[32..34].copy_from_slice(&2u16.to_le_bytes());
    header[34..36].copy_from_slice(&16u16.to_le_bytes());
    header[36..40].copy_from_slice(b"data");
    header
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_fill_duplicates_mono_sample_across_channels_and_pads_silence() {
        let mut queue = VecDeque::from(vec![0.1, 0.2, 0.3]);
        let mut out = vec![0.0f32; 5 * CHANNELS as usize];
        let taken = fill_stereo(&mut out, &mut queue);
        assert_eq!(taken, 3);
        // Кадры 0–2 — дорожка в обоих каналах одинаково, кадры 3–4 — тишина.
        for (index, frame) in out.chunks_exact(CHANNELS as usize).enumerate() {
            let expected = match index {
                0 => 0.1,
                1 => 0.2,
                2 => 0.3,
                _ => 0.0,
            };
            assert_eq!(frame[0], expected);
            assert_eq!(frame[1], expected);
        }
    }

    #[test]
    fn stereo_fill_takes_one_sample_per_frame_so_track_covers_whole_run() {
        // Регрессия затухания на 22-й секунде: заполнение по слотам брало по два
        // отсчёта на кадр, и дорожка выгорала вдвое быстрее реального времени.
        let track = far_end_timeline(DEFAULT_SECONDS, DEFAULT_DELAYS_MS.len());
        let run_samples = RATE as usize * (DEFAULT_SECONDS as usize + 1) * DEFAULT_DELAYS_MS.len();
        assert_eq!(track.len(), run_samples);
        let mut queue = VecDeque::from(track.clone());
        // Секунда воспроизведения (RATE кадров) съедает ровно RATE отсчётов дорожки.
        let mut out = vec![0.0f32; RATE as usize * CHANNELS as usize];
        fill_stereo(&mut out, &mut queue);
        assert_eq!(queue.len(), run_samples - RATE as usize);
    }

    /// Синтетическая проверка самого эхоподавителя, без устройств и без звука:
    /// «микрофон» — ослабленная задержанная копия дальнего конца плюс независимый
    /// шум собственного тракта. С эхоподавителем остаток уходит в уровень шума,
    /// без него — подавления нет: так видно, что метрика пробы меряет именно
    /// эхоподавление, а не побочные обработки тракта.
    fn synthetic_suppression_db(echo_canceller: bool) -> f64 {
        const ECHO_DELAY_MS: u32 = 30;
        const ECHO_GAIN: f32 = 0.1;
        const SELF_NOISE: f32 = 0.002;
        let far = far_end_timeline(2, 2); // 6 с сигнала: 1 с адаптация + 5 с замер
        let delay_samples = RATE as usize * ECHO_DELAY_MS as usize / 1000;
        let mut noise = 0x9E37_79B9_7F4A_7C15_u64;
        let mic: Vec<i16> = far
            .iter()
            .enumerate()
            .map(|(index, &far_sample)| {
                noise ^= noise << 13;
                noise ^= noise >> 7;
                noise ^= noise << 17;
                let self_noise = ((noise & 0xFFFF) as i32 - 0x8000) as f32 / 98_304.0 * SELF_NOISE;
                let echo = if index >= delay_samples {
                    far[index - delay_samples] * ECHO_GAIN
                } else {
                    0.0
                };
                ((echo + self_noise) * 32_767.0).clamp(-32_767.0, 32_767.0) as i16
            })
            .collect();
        let reference: Vec<i16> = far
            .iter()
            .map(|&sample| (sample * 32_767.0).clamp(-32_767.0, 32_767.0) as i16)
            .collect();

        let mut apm = AudioProcessingModule::new(echo_canceller, false, true, false);
        let settle = RATE as usize;
        let mut raw_energy = 0.0f64;
        let mut processed_energy = 0.0f64;
        let mut active_samples = 0usize;
        for start in (0..mic.len() / FRAME * FRAME).step_by(FRAME) {
            let mut mic_frame = mic[start..start + FRAME].to_vec();
            let mut reverse = reference[start..start + FRAME].to_vec();
            let _ = apm.process_reverse_stream(&mut reverse, RATE as i32, 1);
            let _ = apm.set_stream_delay_ms(ECHO_DELAY_MS as i32);
            let raw: f64 = mic_frame.iter().map(|&s| i64::from(s).pow(2)).sum::<i64>() as f64;
            let _ = apm.process_stream(&mut mic_frame, RATE as i32, 1);
            let reference_rms =
                (reverse.iter().map(|&s| i64::from(s).pow(2)).sum::<i64>() as f64 / reverse.len() as f64).sqrt();
            if reference_rms > ACTIVE_RMS && start >= settle {
                raw_energy += raw;
                processed_energy += mic_frame.iter().map(|&s| i64::from(s).pow(2)).sum::<i64>() as f64;
                active_samples += FRAME;
            }
        }
        let rms = |energy: f64| (energy / (active_samples.max(1) as f64)).sqrt().max(1.0);
        20.0 * (rms(raw_energy) / rms(processed_energy)).log10()
    }

    #[test]
    fn aec3_cancels_synthetic_echo_and_suppression_collapses_without_canceller() {
        let with = synthetic_suppression_db(true);
        let without = synthetic_suppression_db(false);
        println!("синтетика AEC3: с подавителем {with:.1} дБ, без — {without:.1} дБ");
        assert!(
            with >= 15.0,
            "эхоподавитель должен давить синтетическое эхо глубже 15 дБ, получено {with:.1} дБ"
        );
        assert!(
            without <= 5.0,
            "без эхоподавителя подавление должно схлопнуться (не выше 5 дБ), получено {without:.1} дБ"
        );
    }
}
