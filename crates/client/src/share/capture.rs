//! Показ своего экрана: захват монитора или окна в отдельном потоке, кадры не больше 2560
//! по длинной стороне (натив до потолка идёт как есть) и публикация трека с источником «экран».

// Координаты кадра: u32-стороны в i32-аргументы libyuv (`argb_to_i420`) и масштабирования
// I420-буфера; стороны экрана заведомо в пределах i32.
#![expect(
    clippy::cast_possible_wrap,
    reason = "координаты захвата: пиксели u32 в i32-аргументы libyuv и scale, стороны экрана меньше 2³¹"
)]

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use kiotalk_core::screen::{self, FRAMES_PER_SEC, MAX_BITRATE, MOTION_FRAMES_PER_SEC};
use livekit::{
    options::{TrackPublishOptions, VideoCodec, VideoEncoding},
    prelude::*,
    webrtc::{
        desktop_capturer::{
            CaptureError, DesktopCaptureSourceType, DesktopCapturer, DesktopCapturerOptions, DesktopFrame,
        },
        native::yuv_helper,
        video_frame::{
            I420Buffer, VideoBuffer as _, VideoFormatType, VideoFrame, VideoRotation, native::VideoFrameBufferExt as _,
        },
        video_source::{RtcVideoSource, VideoResolution, native::NativeVideoSource},
    },
};

use tokio::sync::{mpsc::UnboundedSender, oneshot};

use crate::share::sender::CursorSender;
use crate::share::view::PreviewSink;

const UNAVAILABLE: &str = "захват экрана недоступен на этой системе";
const NO_FRAME: &str = "захват не отдал ни одного кадра";
const SOURCE_GONE: &str = "показанный монитор или окно больше не существуют";
/// Захватчик сразу и стабильно отказывается: этот источник ему взять не по силам.
const CAPTURE_REFUSED: &str = "захватчик не смог начать захват этого монитора или окна — попробуйте другой";
/// Показ нельзя начать, пока клиент переподключается: трек ушёл бы в мёртвую комнату.
pub const NOT_CONNECTED: &str = "нет связи с комнатой";
/// Переменная окружения, которой задаётся кодек показа: `vp8`, `vp9` или `av1` (по умолчанию `vp9`).
const ENV_CODEC: &str = "KIOTALK_SCREEN_CODEC";
/// Столько захват ждёт первый кадр.
const FIRST_FRAME: Duration = Duration::from_secs(5);
/// Столько постоянных ошибок подряд означают отказ захватчика: так незахватываемое окно
/// распознаётся за долю секунды, а не после ожидания первого кадра.
const REFUSED_AFTER: u32 = 5;
/// Столько публикация трека ждёт подтверждения сервера.
const PUBLISH_TIMEOUT: Duration = Duration::from_secs(10);
const PUBLISH_TIMED_OUT: &str = "сервер не подтвердил публикацию экрана за 10 секунд";
/// Столько ошибок захвата подряд означают, что источник исчез: три секунды при десяти кадрах в секунду.
const GONE_AFTER: u32 = 3 * FRAMES_PER_SEC;
/// Столько временных ошибок подряд (те же три секунды) попадают в журнал: молчащий захват
/// выглядит работающим показом, но кадров не даёт.
const TEMPORARY_STREAK_TO_LOG: u32 = 3 * FRAMES_PER_SEC;
/// Через такое отсутствие кадров в идущем показе цикл пишет предупреждение.
const NO_FRAME_LOG_AFTER: Duration = Duration::from_secs(5);
/// Статичный показ повторяет последний кадр с таким шагом: чтобы запрос ключевого
/// кадра от зрителя всегда мог быть выполнен кодировщиком.
const REPEAT_FRAME_AFTER: Duration = Duration::from_secs(1);
/// С таким шагом поток захвата спит: так он быстро замечает остановку.
const SLEEP_STEP: Duration = Duration::from_millis(10);

/// Что показывают: монитор или окно.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureKind {
    Screen,
    Window,
}

/// Монитор или окно, которое можно показать.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureTarget {
    pub kind: CaptureKind,
    /// Идентификатор источника в захватчике SDK.
    pub id: u64,
    /// Строка списка: «Монитор 1» или заголовок окна.
    pub label: String,
}

/// Первое, что сообщает поток захвата.
enum First {
    Frame { width: u32, height: u32 },
    Failed(String),
}

/// Поток захвата остановился сам: показываемый монитор или окно исчезли — причину пишет
/// в журнал сам поток захвата, сессии достаточно знать номер показа.
#[derive(Debug)]
pub struct CaptureFailed {
    /// Номер показа: совпадает с `ScreenShare::id`, пока показ идёт.
    pub id: u64,
}

/// Перечисляет мониторы и окна. Мониторы идут первыми, по порядку; окна — с непустыми
/// заголовками. Ошибка — когда SDK не смог создать захватчик.
///
/// # Errors
///
/// Возвращает текст ошибки, если SDK не смог создать захватчик: перечисление не состоялось.
pub fn list_sources() -> Result<Vec<CaptureTarget>, String> {
    // На Windows перечислению нужен COM, и инициализация его не должна оставаться на
    // потоке, который вызвал `list_sources`: перечисление идёт в собственном потоке,
    // который вместе с квартирой COM закончится.
    thread::scope(|scope| {
        // Паника перечисления — сбой SDK, а не вина пользователя: деградация до отказа,
        // чтобы сбой не ронял задачу сессии.
        if let Ok(sources) = scope.spawn(enumerate_sources).join() {
            sources
        } else {
            log::warn!("перечисление источников показа паниковало, список недоступен");
            Err(UNAVAILABLE.to_string())
        }
    })
}

/// Само перечисление; идёт в отдельном потоке.
fn enumerate_sources() -> Result<Vec<CaptureTarget>, String> {
    prepare_thread();
    let mut sources = Vec::new();
    for kind in [CaptureKind::Screen, CaptureKind::Window] {
        let capturer = capturer(kind).ok_or_else(|| UNAVAILABLE.to_string())?;
        let mut ordinal = 0;
        for source in capturer.get_source_list() {
            let title = source.title();
            // Окно без заголовка в списке не узнать: это служебные и свёрнутые окна.
            if kind == CaptureKind::Window && title.trim().is_empty() {
                continue;
            }
            ordinal += 1;
            let label = match kind {
                CaptureKind::Screen => format!("Монитор {ordinal}"),
                CaptureKind::Window => title,
            };
            sources.push(CaptureTarget {
                kind,
                id: source.id(),
                label,
            });
        }
    }
    Ok(sources)
}

/// Высота миниатюры источника в «Что показать» (как в прототипе).
pub const THUMB_HEIGHT: u32 = 117;
/// Потолок ширины миниатюры: узкие по аспекту источники не разрывают сетку плиток.
pub const THUMB_MAX_WIDTH: u32 = 200;
/// Столько одиночный кадр миниатюры ждёт первого кадра: WGC на старте бывает
/// молчит, но миниатюра не должна тянуть несколько секунд.
const THUMBNAIL_FIRST_FRAME: Duration = Duration::from_secs(2);

/// Одиночный кадр источника для миниатюры «Что показать» (OW-7). Блокирующий: зовётся
/// из собственного потока с COM (как `list_sources`). Несколько попыток — WGC на старте
/// бывает отдаёт временные ошибки; отказ — `None` без шума, источник остаётся в списке
/// именем. Курсора в кадре нет — тот же слой захвата, что у показа.
#[must_use]
pub fn capture_thumbnail(target: &CaptureTarget) -> Option<egui::ColorImage> {
    prepare_thread();
    let mut capturer = capturer(target.kind)?;
    let source = capturer
        .get_source_list()
        .into_iter()
        .find(|source| source.id() == target.id)?;
    // Кадр переводится в картинку прямо в потоке захватчика: `DesktopFrame` живёт
    // только там, наружу уходит готовая картинка из обычных байтов.
    let frame_in = Arc::new(Mutex::new(None::<egui::ColorImage>));
    let refused = Arc::new(AtomicBool::new(false));
    capturer.start_capture(Some(source), {
        let frame_in = frame_in.clone();
        let refused = refused.clone();
        move |result| match result {
            Ok(frame) => {
                let (width, height) = frame_size(&frame);
                if let Some(image) = thumbnail_from_frame(frame.data(), frame.stride(), width, height) {
                    *frame_in.lock().unwrap_or_else(PoisonError::into_inner) = Some(image);
                } else {
                    refused.store(true, Ordering::Relaxed);
                }
            }
            // Источник, который WGC взять не может, — как в показе: быстрый отказ.
            Err(CaptureError::Permanent) => refused.store(true, Ordering::Relaxed),
            Err(CaptureError::Temporary) => {}
        }
    });
    let deadline = Instant::now() + THUMBNAIL_FIRST_FRAME;
    loop {
        if refused.load(Ordering::Relaxed) {
            break;
        }
        capturer.capture_frame();
        let frame = frame_in.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(image) = frame {
            return Some(image);
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(SLEEP_STEP);
    }
    log::debug!("миниатюра источника «{}» не удалась", target.label);
    None
}

/// Кадр захватчика в картинку миниатюры: I420, уменьшение до плитки, RGBA.
#[expect(
    clippy::cast_possible_truncation,
    reason = "стороны миниатюры идут в i32/u32-аргументы libyuv: размер плитки — считанные десятки-сотни пикселей, усечение недостижимо"
)]
fn thumbnail_from_frame(data: &[u8], stride: u32, width: u32, height: u32) -> Option<egui::ColorImage> {
    let mut buffer = to_i420(data, stride, width, height)?;
    let target = thumbnail_size((buffer.width(), buffer.height()));
    let scaled = if target == (buffer.width(), buffer.height()) {
        buffer
    } else {
        buffer.scale(target.0 as i32, target.1 as i32)
    };
    let (width, height) = (scaled.width() as usize, scaled.height() as usize);
    // У libwebrtc формат `ABGR` — байты R, G, B, A в памяти: ровно их ждёт `ColorImage`
    // (см. перевод чужого экрана в `share/view.rs`).
    let mut rgba = vec![0u8; width * height * 4];
    scaled.to_argb(
        VideoFormatType::ABGR,
        &mut rgba,
        (width * 4) as u32,
        width as i32,
        height as i32,
    );
    Some(egui::ColorImage::from_rgba_unmultiplied([width, height], &rgba))
}

/// Размер миниатюры: высота `THUMB_HEIGHT`, ширина по аспекту с потолком `THUMB_MAX_WIDTH`.
/// Стороны чётные — этой чётности ждёт масштабировщик I420; совсем мелкий источник
/// увеличивается: плитки «Что показать» выглядят одинаково.
fn thumbnail_size(source: (u32, u32)) -> (u32, u32) {
    let scale = (f64::from(THUMB_HEIGHT) / f64::from(source.1.max(1)))
        .min(f64::from(THUMB_MAX_WIDTH) / f64::from(source.0.max(1)));
    // Считается в 64 битах: произведение стороны на масштаб в диапазоне u32 не выходит.
    let side = |length: u32| {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "сторона миниатюры после max(2.0) положительна и заведомо в пределах u32, дробный хвост пикселя не значим"
        )]
        ((f64::from(length) * scale).max(2.0) as u32 & !1)
    };
    (side(source.0), side(source.1))
}

/// Стороны кадра захватчика: u32 с защитой от отрицательных (см. `on_frame`).
fn frame_size(frame: &DesktopFrame) -> (u32, u32) {
    #[expect(
        clippy::cast_sign_loss,
        reason = "стороны кадра после max(0) неотрицательны: отрицательный размер кадра не бывает"
    )]
    (frame.width().max(0) as u32, frame.height().max(0) as u32)
}

/// Готовит поток к работе захватчика. SDK инициализирует COM только в своих потоках,
/// а на Windows Windows Graphics Capture работает лишь там, где COM инициализирован.
#[cfg(windows)]
fn prepare_thread() {
    // SAFETY: CoInitializeEx требует в lpvReserved ровно null (аргумент зарезервирован);
    // инициализация MTA-квартиры привязана к текущему потоку и освобождается системой
    // при его завершении, поэтому парный CoUninitialize не нужен.
    unsafe {
        windows_sys::Win32::System::Com::CoInitializeEx(
            std::ptr::null(),
            windows_sys::Win32::System::Com::COINIT_MULTITHREADED as u32,
        );
    }
}

/// На других системах захватчику ничего не нужно.
#[cfg(not(windows))]
fn prepare_thread() {}

/// Показ своего экрана: захват и опубликованный трек.
pub struct ScreenShare {
    /// Поля capture, cursor, track: `stop` гасит capture → track → cursor до unpublish.
    capture: Capture,
    /// Отправитель курсора отдельным слоем; гаснет вместе с показом.
    cursor: CursorSender,
    /// Номер захвата: им сессия узнаёт сообщение потока захвата этого показа.
    id: u64,
    /// Живёт, пока опубликован трек.
    track: LocalVideoTrack,
    /// Идентификатор публикации; сервер выдаёт новый при полном переподключении.
    pub sid: TrackSid,
    /// Что показывают: «Монитор 1» или заголовок окна.
    pub label: String,
}

impl ScreenShare {
    /// Начинает показ `target`: запускает захват, дожидается первого кадра — он задаёт
    /// размер трека — и публикует трек. Если источник исчезнет позже, поток захвата
    /// сообщит об этом в `failed`; уменьшенные копии кадров уходят в `preview`.
    ///
    /// # Errors
    ///
    /// Возвращает текст ошибки: захват не открылся, первый кадр не пришёл, публикация
    /// не удалась.
    pub async fn start(
        local: &LocalParticipant,
        target: CaptureTarget,
        failed: UnboundedSender<CaptureFailed>,
        preview: PreviewSink,
    ) -> Result<Self, String> {
        let codec = codec();
        let slot = Arc::new(OnceLock::new());
        let (capture, first) = Capture::start(target.clone(), slot.clone(), failed, preview)?;
        // Windows Graphics Capture отдаёт кадр из своего потока: первого кадра ждём, а не берём на месте.
        let size = match tokio::time::timeout(FIRST_FRAME + Duration::from_secs(1), first).await {
            Ok(Ok(First::Frame { width, height })) => (width, height),
            Ok(Ok(First::Failed(text))) => return Err(text),
            Ok(Err(_)) | Err(_) => return Err(NO_FRAME.to_string()),
        };
        let (width, height) = screen::frame_size(size.0, size.1);
        log::info!(
            "показ экрана: {}, {}×{} → {width}×{height}, запрошен кодек {}",
            target.label,
            size.0,
            size.1,
            codec.as_str()
        );

        let source = NativeVideoSource::new(VideoResolution { width, height }, true);
        let track = LocalVideoTrack::create_video_track("screen", RtcVideoSource::Native(source.clone()));
        // Публикация может зависнуть на прервавшейся связи: без потолка запуск показа не
        // вернулся бы никогда.
        let publication = tokio::time::timeout(
            PUBLISH_TIMEOUT,
            local.publish_track(LocalTrack::Video(track.clone()), publish_options(codec)),
        )
        .await
        .map_err(|_| PUBLISH_TIMED_OUT.to_string())?
        .map_err(|error| error.to_string())?;
        // Трек опубликован: с этого момента кадры захвата уходят в него.
        let _ = slot.set(source);
        // Отправитель курсора: размер кадра без потолка 2560 — по нему опознаётся источник.
        let cursor = CursorSender::start(local.clone(), target.clone(), size);
        let id = capture.id;
        Ok(Self {
            capture,
            cursor,
            id,
            track,
            sid: publication.sid(),
            label: target.label,
        })
    }

    /// Номер захвата: им сессия узнаёт сообщение потока захвата этого показа.
    #[must_use]
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Заканчивает показ: останавливает захват и снимает публикацию.
    ///
    /// # Errors
    ///
    /// Возвращает текст ошибки, если снять публикацию не удалось: захвата больше нет,
    /// трек надо снимать заново или после переподключения.
    pub async fn stop(self, local: &LocalParticipant) -> Result<(), String> {
        drop(self.capture);
        drop(self.track);
        drop(self.cursor);
        local
            .unpublish_track(&self.sid)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

/// Параметры публикации экрана: источник «экран», без симулкаста, потолок темпа
/// движения (V5) и потолок 10 Мбит/с. `max_framerate` — потолок, а не цель: кодировщик
/// кодирует то, что приходит из цикла захвата. При нехватке канала SDK держит
/// разрешение, а не частоту кадров.
fn publish_options(codec: VideoCodec) -> TrackPublishOptions {
    TrackPublishOptions {
        source: TrackSource::Screenshare,
        video_codec: codec,
        simulcast: false,
        video_encoding: Some(VideoEncoding {
            max_bitrate: MAX_BITRATE,
            max_framerate: f64::from(MOTION_FRAMES_PER_SEC),
        }),
        ..Default::default()
    }
}

/// Кодек показа — VP9: чётче текст при том же битрейте. Для сравнения кодеков его задаёт
/// переменная окружения `KIOTALK_SCREEN_CODEC` (`vp8`, `vp9` или `av1`, без учёта регистра); незнакомое значение означает VP9.
fn codec() -> VideoCodec {
    codec_from(std::env::var(ENV_CODEC).ok().as_deref())
}

fn codec_from(value: Option<&str>) -> VideoCodec {
    let value = value.unwrap_or_default().trim().to_ascii_lowercase();
    match value.as_str() {
        "" | "vp9" => VideoCodec::VP9,
        "vp8" => VideoCodec::VP8,
        "av1" => VideoCodec::AV1,
        // Аппаратный H.264 (AMF на Radeon, NVENC на Nvidia): чётче текст при высоком
        // битрейте, CPU почти не тратится — на этом строится резкость показа в Discord.
        "h264" => VideoCodec::H264,
        other => {
            log::warn!("{ENV_CODEC}: неизвестный кодек «{other}», показ идёт кодеком VP9");
            VideoCodec::VP9
        }
    }
}

/// Захват в отдельном потоке. Останавливается удалением.
struct Capture {
    id: u64,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    /// Запускает поток; размер первого кадра или ошибку он пришлёт в `first`.
    fn start(
        target: CaptureTarget,
        slot: Arc<OnceLock<NativeVideoSource>>,
        failed: UnboundedSender<CaptureFailed>,
        preview: PreviewSink,
    ) -> Result<(Self, oneshot::Receiver<First>), String> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);

        let (first_tx, first_rx) = oneshot::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let thread = thread::Builder::new()
            .name("screen-capture".to_string())
            .spawn({
                let stop = stop.clone();
                move || capture_loop(&target, id, &slot, &stop, first_tx, &failed, &preview)
            })
            .map_err(|error| format!("не удалось запустить захват: {error}"))?;
        Ok((
            Self {
                id,
                stop,
                thread: Some(thread),
            },
            first_rx,
        ))
    }
}

impl Drop for Capture {
    /// Останавливает поток и ждёт его: к возвращению кадры больше не уходят в трек.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Что захватчик уже отдал. Обновляется из потока захвата SDK.
#[derive(Default)]
struct Seen {
    /// Размер последнего кадра: ширина в старших 32 битах, высота в младших; 0 — кадра ещё не было.
    /// Размер хранится одним значением: два отдельных не прочитались бы «новая ширина со старой
    /// высотой», если источник меняет разрешение.
    size: AtomicU64,
    /// Ошибки захвата подряд.
    errors: AtomicU32,
    /// Временные ошибки подряд: захватчик жив, но кадров не даёт — показ молча
    /// превращается в чёрный, поэтому серия долгоиграющих временных ошибок попадает в журнал.
    temporary: AtomicU32,
    /// Сколько кадров всего ушло в трек: по нему цикл замечает остановку кадров.
    frames: AtomicU64,
}

/// Последний отданный кадр: копии плоскостей I420. Статичный показ не порождает новых
/// кадров, и запросу ключевого кадра от зрителя нечего кодировать — последний кадр
/// повторяется в трек с низким темпом, чтобы кодировщик ответил ключевым.
#[derive(Clone)]
struct LastFrame {
    width: u32,
    height: u32,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl LastFrame {
    /// Снимок плоскостей буфера.
    fn snapshot(buffer: &I420Buffer, width: u32, height: u32) -> Self {
        let (y, u, v) = buffer.data();
        Self {
            width,
            height,
            y: y.to_vec(),
            u: u.to_vec(),
            v: v.to_vec(),
        }
    }

    /// Восстанавливает буфер из снимка.
    fn buffer(&self) -> I420Buffer {
        let mut buffer = I420Buffer::new(self.width, self.height);
        let (y, u, v) = buffer.data_mut();
        y.copy_from_slice(&self.y);
        u.copy_from_slice(&self.u);
        v.copy_from_slice(&self.v);
        buffer
    }
}

fn capturer(kind: CaptureKind) -> Option<DesktopCapturer> {
    let source_type = match kind {
        CaptureKind::Screen => DesktopCaptureSourceType::Screen,
        CaptureKind::Window => DesktopCaptureSourceType::Window,
    };
    // Курсор идёт отдельным слоем: в кадре его нет, позицию и видимость шлёт `cursor_sender`.
    let mut options = DesktopCapturerOptions::new(source_type);
    options.set_include_cursor(false);
    DesktopCapturer::new(options)
}

fn capture_loop(
    target: &CaptureTarget,
    id: u64,
    slot: &Arc<OnceLock<NativeVideoSource>>,
    stop: &Arc<AtomicBool>,
    first: oneshot::Sender<First>,
    failed: &UnboundedSender<CaptureFailed>,
    preview: &PreviewSink,
) {
    prepare_thread();
    let Some(mut capturer) = capturer(target.kind) else {
        let _ = first.send(First::Failed(UNAVAILABLE.to_string()));
        return;
    };
    // Список, из которого выбирал пользователь, мог устареть: источник ищется заново.
    let source = capturer
        .get_source_list()
        .into_iter()
        .find(|source| source.id() == target.id);
    let Some(source) = source else {
        let _ = first.send(First::Failed(SOURCE_GONE.to_string()));
        return;
    };
    let seen = Arc::new(Seen::default());
    // Последний отданный кадр: им повторяется статичный показ.
    let last = Arc::new(Mutex::new(None));
    capturer.start_capture(Some(source), {
        let seen = seen.clone();
        let slot = slot.clone();
        let last = last.clone();
        let preview = preview.clone();
        move |result| on_frame(result, &seen, &slot, &last, &preview)
    });

    // Первый кадр решает размер трека.
    let deadline = Instant::now() + FIRST_FRAME;
    let size = loop {
        capturer.capture_frame();
        let size = seen.size.load(Ordering::Relaxed);
        if size != 0 {
            break size;
        }
        // Захватчик стабильно отказывается, не отдав ни кадра: например, это окно,
        // которое Windows Graphics Capture взять не может.
        if seen.errors.load(Ordering::Relaxed) >= REFUSED_AFTER {
            let _ = first.send(First::Failed(CAPTURE_REFUSED.to_string()));
            return;
        }
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if Instant::now() >= deadline {
            let _ = first.send(First::Failed(NO_FRAME.to_string()));
            return;
        }
        thread::sleep(SLEEP_STEP);
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "распаковка размера, упакованного в u64: высота живёт в младших 32 битах, усечение и есть её чтение"
    )]
    let _ = first.send(First::Frame {
        width: (size >> 32) as u32,
        height: size as u32,
    });

    // Дальше — темп цикла по движению (V5): в покое `FRAMES_PER_SEC`, при движении
    // `MOTION_FRAMES_PER_SEC`, пока показ не остановят.
    let mut period = pacing_period(0);
    let mut next = Instant::now();
    // Сторож кадров: показ без кадров — не показ. Ошибками он не счётется (захватчик бывает
    // жив, а кадров не даёт), поэтому сравнивается число выданных кадров.
    let mut seen_frames = seen.frames.load(Ordering::Relaxed);
    let mut progress = Instant::now();
    // Время последнего НОВОГО кадра захватчика: по нему статичный показ повторяет
    // последний кадр, чтобы кодировщик всегда мог выдать ключевой.
    let mut last_new_frame_at = Instant::now();
    // Подряд идущие тики с новым кадром: непрерывное изменение содержимого (движение).
    let mut motion_streak = 0u32;
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        // Источник исчез — окно закрыли, монитор отключили: показа больше нет.
        if seen.errors.load(Ordering::Relaxed) >= GONE_AFTER {
            log::warn!("показ экрана остановлен: {SOURCE_GONE}");
            let _ = failed.send(CaptureFailed { id });
            return;
        }
        capturer.capture_frame();
        let frames = seen.frames.load(Ordering::Relaxed);
        if frames == seen_frames {
            // Первый тик без нового кадра — движение кончилось: сразу в покой.
            motion_streak = 0;
            if progress.elapsed() > NO_FRAME_LOG_AFTER {
                log::warn!(
                    "показ идёт без кадров уже {} с: {}",
                    NO_FRAME_LOG_AFTER.as_secs(),
                    SOURCE_GONE
                );
                progress = Instant::now();
            }
        } else {
            seen_frames = frames;
            progress = Instant::now();
            last_new_frame_at = Instant::now();
            motion_streak = motion_streak.saturating_add(1);
        }
        let new_period = pacing_period(motion_streak);
        if new_period != period {
            period = new_period;
            log::debug!(
                "темп показа: {} кадров/с",
                Duration::from_secs(1).as_secs_f32() / period.as_secs_f32()
            );
        }
        repeat_if_static(&mut last_new_frame_at, &last, slot, preview);
        // Отставший цикл не наверстывает упущенное: следующий кадр идёт через полный период.
        next = next.max(Instant::now()) + period;
        if !sleep_until(stop, next) {
            return;
        }
    }
}

/// Статичный показ: последний кадр повторяется в трек с низким темпом, чтобы запрос
/// ключевого кадра от зрителя был выполнен. Повтор не считается новым кадром: сторож
/// должен видеть остановку захватчика.
fn repeat_if_static(
    last_new_frame_at: &mut Instant,
    last: &Mutex<Option<LastFrame>>,
    slot: &OnceLock<NativeVideoSource>,
    preview: &PreviewSink,
) {
    if last_new_frame_at.elapsed() < REPEAT_FRAME_AFTER {
        return;
    }
    let snapshot = last.lock().unwrap_or_else(PoisonError::into_inner).clone();
    if let (Some(source), Some(frame)) = (slot.get(), snapshot) {
        // Неподвижное окно могло прислать кадр до открытия области превью.
        let mut buffer = frame.buffer();
        preview.publish(&mut buffer);
        source.capture_frame(&VideoFrame {
            rotation: VideoRotation::VideoRotation0,
            timestamp_us: 0,
            frame_metadata: None,
            buffer,
        });
        *last_new_frame_at = Instant::now();
    }
}

/// Подряд идущие тики с новым кадром, после которых цикл считается движущимся
/// (спека V5): ≈300 мс непрерывного изменения при базовом темпе.
const MOTION_STREAK: u32 = 3;

/// Период цикла захвата по счётчику движения (V5): в покое — по `FRAMES_PER_SEC`,
/// после `MOTION_STREAK` тиков с новыми кадрами подряд — по `MOTION_FRAMES_PER_SEC`.
fn pacing_period(motion_streak: u32) -> Duration {
    if motion_streak >= MOTION_STREAK {
        Duration::from_secs(1) / MOTION_FRAMES_PER_SEC
    } else {
        Duration::from_secs(1) / FRAMES_PER_SEC
    }
}

/// Спит до `until`, возвращая `false`, если по пути попросили остановиться.
fn sleep_until(stop: &AtomicBool, until: Instant) -> bool {
    while Instant::now() < until {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        thread::sleep(until.saturating_duration_since(Instant::now()).min(SLEEP_STEP));
    }
    !stop.load(Ordering::Relaxed)
}

/// Обработчик кадра захватчика. Вызывается из потока захвата SDK, пока кадр не освобождён:
/// перевод в I420 делается здесь же.
fn on_frame(
    result: Result<DesktopFrame, CaptureError>,
    seen: &Seen,
    slot: &OnceLock<NativeVideoSource>,
    last: &Mutex<Option<LastFrame>>,
    preview: &PreviewSink,
) {
    let frame = match result {
        Ok(frame) => frame,
        Err(CaptureError::Permanent) => {
            seen.errors.fetch_add(1, Ordering::Relaxed);
            return;
        }
        // Временные ошибки бывают у самого захватчика, например пока стартует Windows Graphics Capture.
        // Серия длиной в три секунды означает, что кадров нет, а показ из-за них молча чернеет:
        // серия попадает в журнал один раз, у следующего кадра счёт обнуляется.
        Err(CaptureError::Temporary) => {
            let streak = seen.temporary.fetch_add(1, Ordering::Relaxed) + 1;
            if streak == TEMPORARY_STREAK_TO_LOG {
                log::warn!("захват не даёт кадров: {streak} временных ошибок подряд");
            }
            return;
        }
    };
    seen.errors.store(0, Ordering::Relaxed);
    seen.temporary.store(0, Ordering::Relaxed);
    seen.frames.fetch_add(1, Ordering::Relaxed);
    let (width, height) = frame_size(&frame);
    if width == 0 || height == 0 {
        return;
    }
    seen.size
        .store(u64::from(width) << 32 | u64::from(height), Ordering::Relaxed);
    let Some(source) = slot.get() else {
        return;
    };
    // Паника не должна уходить через стек захвата SDK: кадр просто пропускается.
    let converted = catch_unwind(AssertUnwindSafe(|| {
        to_i420(frame.data(), frame.stride(), width, height)
    }));
    let mut buffer = match converted {
        Ok(Some(buffer)) => buffer,
        Ok(None) => return,
        Err(_) => {
            log::warn!("кадр экрана {width}×{height} не переведён в I420 и пропущен");
            return;
        }
    };
    // Снимок делается от буфера, который уходит в трек: его размерности могли смениться
    // при приведении к потолку длинной стороны.
    *last.lock().unwrap_or_else(PoisonError::into_inner) =
        Some(LastFrame::snapshot(&buffer, buffer.width(), buffer.height()));
    // Своё превью: уменьшенная копия кадра — окну, если оно её сейчас показывает.
    preview.publish(&mut buffer);
    source.capture_frame(&VideoFrame {
        rotation: VideoRotation::VideoRotation0,
        timestamp_us: 0,
        frame_metadata: None,
        buffer,
    });
}

/// Переводит кадр захвата — 32 бита на пиксель, строки шагом `stride` — в I420 не больше
/// `MAX_EDGE` по длинной стороне. `None`, если кадр не помещается в данные.
fn to_i420(data: &[u8], stride: u32, width: u32, height: u32) -> Option<I420Buffer> {
    // Считается в 64 битах: произведение сторон не обязано помещаться в 32.
    let bytes = u64::from(stride) * u64::from(height);
    if u64::from(stride) < u64::from(width) * 4 || (data.len() as u64) < bytes {
        return None;
    }
    // Перевод и масштабирование делает libyuv: это быстро и в отладочной сборке.
    let mut full = I420Buffer::new(width, height);
    {
        let (y, u, v) = full.data_mut();
        let chroma = width.div_ceil(2);
        yuv_helper::argb_to_i420(
            data,
            stride,
            y,
            width,
            u,
            chroma,
            v,
            chroma,
            width as i32,
            height as i32,
        );
    }
    let (target_width, target_height) = screen::frame_size(width, height);
    Some(if (target_width, target_height) == (width, height) {
        full
    } else {
        full.scale(target_width as i32, target_height as i32)
    })
}

#[cfg(test)]
mod tests {
    use livekit::options::VideoCodec;

    use super::*;

    /// Кадр 2×2 из пикселей одного цвета: 32 бита на пиксель, синий, зелёный, красный, непрозрачный.
    fn bgra_frame(blue: u8, green: u8, red: u8) -> Vec<u8> {
        [blue, green, red, 255].repeat(4)
    }

    #[test]
    fn capture_pixel_is_blue_green_red_alpha() {
        // Яркость по BT.601: у красного около 82, у синего около 41.
        let red = to_i420(&bgra_frame(0, 0, 255), 8, 2, 2).expect("кадр переведён");
        let (y, u, v) = red.data();
        assert!(
            y.iter().all(|&y| (75..=90).contains(&y)),
            "красный ярче: y={y:?} u={u:?} v={v:?}"
        );
        let blue = to_i420(&bgra_frame(255, 0, 0), 8, 2, 2).expect("кадр переведён");
        let (y, u, v) = blue.data();
        assert!(
            y.iter().all(|&y| (35..=50).contains(&y)),
            "синий темнее: y={y:?} u={u:?} v={v:?}"
        );
    }

    #[test]
    fn wide_frame_within_the_cap_is_kept_as_is() {
        let (width, height) = (2000, 100);
        let frame =
            to_i420(&vec![255; (width * 4 * height) as usize], width * 4, width, height).expect("кадр переведён");
        assert_eq!(
            (frame.width(), frame.height()),
            (2000, 100),
            "натив до потолка идёт без ресемплинга"
        );
        let (y, _, _) = frame.data();
        assert!(y.iter().all(|&v| v >= 230), "белый кадр остаётся белым: {}", y[0]);
    }

    #[test]
    fn wide_frame_is_scaled_down_to_the_cap() {
        let (width, height) = (3200, 100);
        let frame =
            to_i420(&vec![255; (width * 4 * height) as usize], width * 4, width, height).expect("кадр переведён");
        assert_eq!((frame.width(), frame.height()), (2560, 80));
        let (y, _, _) = frame.data();
        assert!(y.iter().all(|&v| v >= 230), "белый кадр остаётся белым: {}", y[0]);
    }

    #[test]
    fn small_frame_is_kept_as_is() {
        let frame = to_i420(&bgra_frame(0, 0, 0), 8, 2, 2).expect("кадр переведён");
        assert_eq!((frame.width(), frame.height()), (2, 2));
    }

    #[test]
    fn frame_with_padded_rows_keeps_the_picture() {
        // Захватчик выравнивает строки: шаг больше строки пикселей. Слева красная полоса, справа синяя.
        let (width, height, stride) = (4u32, 2u32, 20u32);
        let mut data = vec![200u8; (stride * height) as usize];
        for row in 0..height as usize {
            for column in 0..width as usize {
                let pixel = if column < 2 { [0, 0, 255, 255] } else { [255, 0, 0, 255] };
                let at = row * stride as usize + column * 4;
                data[at..at + 4].copy_from_slice(&pixel);
            }
        }
        let frame = to_i420(&data, stride, width, height).expect("кадр переведён");
        let (y, _, _) = frame.data();
        for row in 0..height as usize {
            let line = &y[row * width as usize..row * width as usize + width as usize];
            // Яркость по BT.601: у красного около 82, у синего около 41.
            assert!(
                line[..2].iter().all(|&y| (75..=90).contains(&y)),
                "слева красное: {line:?}"
            );
            assert!(
                line[2..].iter().all(|&y| (35..=50).contains(&y)),
                "справа синее: {line:?}"
            );
        }
    }

    #[test]
    fn frame_that_does_not_fit_its_data_is_rejected() {
        assert!(
            to_i420(&bgra_frame(0, 0, 0), 4, 2, 2).is_none(),
            "шаг меньше строки пикселей"
        );
        assert!(
            to_i420(&bgra_frame(0, 0, 0)[..12], 8, 2, 2).is_none(),
            "данных меньше `stride × height`"
        );
    }

    #[test]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "плоскости теста имеют 48 и 12 байт: индексы 0…47 заведомо влезают в u8"
    )]
    fn last_frame_snapshot_roundtrips_planes() {
        let mut buf = I420Buffer::new(8, 6);
        {
            let (y, u, v) = buf.data_mut();
            for (at, byte) in y.iter_mut().enumerate() {
                *byte = at as u8;
            }
            for (at, byte) in u.iter_mut().enumerate() {
                *byte = at as u8;
            }
            for (at, byte) in v.iter_mut().enumerate() {
                *byte = (at + 12) as u8;
            }
        }
        let snapshot = LastFrame::snapshot(&buf, 8, 6);
        let mut restored = snapshot.buffer();
        assert_eq!((restored.width(), restored.height()), (8, 6));
        let (y, u, v) = restored.data_mut();
        assert_eq!(y.len(), 48);
        assert_eq!(u.len(), 12);
        assert_eq!(v.len(), 12);
        for (at, byte) in y.iter().enumerate() {
            assert_eq!(*byte, at as u8, "y[{at}]");
        }
        for (at, byte) in u.iter().enumerate() {
            assert_eq!(*byte, at as u8, "u[{at}]");
        }
        for (at, byte) in v.iter().enumerate() {
            assert_eq!(*byte, (at + 12) as u8, "v[{at}]");
        }
    }

    #[test]
    fn publish_options_match_the_specification() {
        let options = publish_options(VideoCodec::VP9);
        assert_eq!(options.source, TrackSource::Screenshare);
        assert_eq!(options.video_codec, VideoCodec::VP9);
        assert!(!options.simulcast);
        let encoding = options.video_encoding.expect("поток задан явно");
        assert_eq!(encoding.max_bitrate, 10_000_000);
        // Потолок — темп движения (V5): кодировщик кодирует то, что приходит.
        assert_eq!(encoding.max_framerate, 15.0);
    }

    #[test]
    fn pacing_stays_at_rest_until_the_motion_streak() {
        // В покое и в начале движения темп базовый; после трёх тиков подряд с новыми
        // кадрами — темп движения. Сброс в покой делает сам цикл: первый тик без
        // нового кадра обнуляет счётчик, и темп возвращается к базовому.
        assert_eq!(pacing_period(0), Duration::from_millis(100));
        assert_eq!(pacing_period(MOTION_STREAK - 1), Duration::from_millis(100));
        assert_eq!(
            pacing_period(MOTION_STREAK),
            Duration::from_secs(1) / MOTION_FRAMES_PER_SEC
        );
        assert_eq!(
            pacing_period(MOTION_STREAK + 10),
            Duration::from_secs(1) / MOTION_FRAMES_PER_SEC
        );
    }

    #[test]
    fn codec_comes_from_the_environment_and_defaults_to_vp9() {
        assert_eq!(codec_from(None), VideoCodec::VP9);
        assert_eq!(codec_from(Some("  ")), VideoCodec::VP9);
        assert_eq!(codec_from(Some(" VP9 ")), VideoCodec::VP9);
        assert_eq!(codec_from(Some("AV1")), VideoCodec::AV1);
        assert_eq!(codec_from(Some("av1")), VideoCodec::AV1);
        assert_eq!(codec_from(Some("h265")), VideoCodec::VP9);
        assert_eq!(codec_from(Some("vp8")), VideoCodec::VP8);
    }
}

#[cfg(test)]
mod thumbnail_tests {
    use super::*;

    #[test]
    fn thumbnail_size_keeps_height_and_caps_width() {
        // Альбомный монитор: ширина упирается в потолок, высота по аспекту вниз.
        assert_eq!(thumbnail_size((1920, 1080)), (200, 112));
        // Портретный монитор: ширина по аспекту.
        assert_eq!(thumbnail_size((1080, 1920)), (64, 116));
        // Совсем мелкий источник увеличивается: плитки выглядят одинаково.
        assert_eq!(thumbnail_size((160, 90)), (200, 112));
        // Дробный масштаб даёт чётные стороны: этой чётности ждёт масштабировщик I420.
        assert_eq!(thumbnail_size((1234, 777)), (184, 116));
    }
}
