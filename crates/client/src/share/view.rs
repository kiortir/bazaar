//! Просмотр чужого экрана: выбор в «Смотрю», приём кадров и последний кадр для окна.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use egui::ColorImage;
use futures_util::StreamExt;
use livekit::{
    prelude::*,
    webrtc::{
        video_frame::{BoxVideoFrame, I420Buffer, VideoBuffer as _, VideoFormatType, native::VideoFrameBufferExt},
        video_stream::native::NativeVideoStream,
    },
};
use tokio::task::JoinHandle;

use crate::session::ParticipantRow;
use kiotalk_core::screen;

/// Меньше этой стороны кадры — служебные: SDK шлёт чёрную мелочь, когда трек останавливается.
const MIN_FRAME_EDGE: usize = 32;

/// Кадр показываемого экрана в памяти; `serial` растёт с каждым новым кадром. `source` —
/// исходный размер кадра: изображение может быть уменьшенной копией, подпись и цель
/// уменьшения считаются по исходному размеру.
#[derive(Clone, Debug)]
pub struct ScreenFrame {
    pub serial: u64,
    pub source: (u32, u32),
    pub image: Arc<ColorImage>,
}

/// Цель уменьшения кадров показа: размер прямоугольника отрисовки в пикселях устройства.
/// Окно пишет её на каждом кадре отрисовки (`ScreenTexture::show`), задача приёма читает
/// на каждом кадре приёма. `None` — цели нет: кадр идёт как есть.
#[derive(Debug, Default)]
pub struct ScreenTarget(Mutex<Option<(u32, u32)>>);

impl ScreenTarget {
    pub fn set(&self, size: Option<(u32, u32)>) {
        *self.lock() = size;
    }

    pub fn get(&self) -> Option<(u32, u32)> {
        *self.lock()
    }

    fn lock(&self) -> MutexGuard<'_, Option<(u32, u32)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Последний кадр показываемого экрана. Задача приёма кладёт сюда кадры, окно забирает
/// новейший: пока окно занято — например, системным диалогом, — кадры не копятся.
///
/// Кадры помечены поколением. Отмена приёма не останавливает задачу посреди перевода кадра:
/// без метки она успела бы положить кадр уже после очистки очереди, и чужой кадр встал бы
/// под подписью нового экрана.
#[derive(Debug, Default)]
pub struct LatestFrame {
    state: Mutex<FrameState>,
}

#[derive(Debug, Default)]
struct FrameState {
    /// Растёт с каждой очисткой: приём старшего поколения больше не может класть кадры.
    generation: u64,
    frame: Option<ScreenFrame>,
    /// Момент последнего кадра приёма. Очистка его не сбрасывает: смотря на паузу приёма,
    /// сторож застоя разворачивает подписку, из которой кадры не идут.
    last_at: Option<Instant>,
}

impl LatestFrame {
    /// Номер текущего поколения; его берёт задача приёма при старте.
    pub fn generation(&self) -> u64 {
        self.lock().generation
    }

    /// Кладёт новейший кадр приёма поколения `generation`; чужое поколение молча отбрасывается.
    pub fn replace(&self, generation: u64, source: (u32, u32), image: ColorImage) {
        static NEXT_SERIAL: AtomicU64 = AtomicU64::new(1);

        let mut state = self.lock();
        if state.generation != generation {
            return;
        }
        let serial = NEXT_SERIAL.fetch_add(1, Ordering::Relaxed);
        state.frame = Some(ScreenFrame {
            serial,
            source,
            image: Arc::new(image),
        });
        state.last_at = Some(Instant::now());
    }

    /// Столько прошло с последнего кадра приёма; `None`, если кадров не было вовсе.
    pub fn idle(&self) -> Option<Duration> {
        self.lock().last_at.map(|at| at.elapsed())
    }

    /// Новейший кадр, если он не `shown` — тот, что уже в текстуре окна.
    pub fn newer(&self, shown: Option<u64>) -> Option<ScreenFrame> {
        self.lock()
            .frame
            .as_ref()
            .filter(|frame| Some(frame.serial) != shown)
            .cloned()
    }

    /// Очередь пуста: показанного экрана в окне быть не должно.
    pub fn is_empty(&self) -> bool {
        self.lock().frame.is_none()
    }

    /// Кадров больше нет, а приёмы, запущенные до этой очистки, больше не могут их класть.
    pub fn clear(&self) {
        let mut state = self.lock();
        *state = FrameState {
            generation: state.generation.wrapping_add(1),
            frame: None,
            last_at: state.last_at,
        };
    }

    fn lock(&self) -> MutexGuard<'_, FrameState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Задача, читающая кадры чужого экрана. О каждом кадре просит окно перерисоваться.
/// Заканчивается удалением.
pub struct Viewer {
    task: Option<JoinHandle<()>>,
}

impl Viewer {
    pub fn start(
        track: RemoteVideoTrack,
        frames: Arc<LatestFrame>,
        target: Arc<ScreenTarget>,
        repaint: egui::Context,
    ) -> Self {
        // Поколение фиксируется при старте: очистка очереди после него отменяет плоды этой задачи.
        let generation = frames.generation();
        // Цель прежнего показа не должна уменьшать первый кадр нового.
        target.set(None);
        let task = tokio::spawn(async move {
            // Очередь SDK держит один кадр: отставшая задача получит новейший, а не очередь.
            let mut stream = NativeVideoStream::new(track.rtc_track());
            while let Some(frame) = stream.next().await {
                let image = catch_unwind(AssertUnwindSafe(|| to_image(&frame, target.get())));
                match image {
                    Ok(Some((source, image))) => {
                        frames.replace(generation, source, image);
                        repaint.request_repaint();
                    }
                    Ok(None) => {}
                    Err(_) => log::warn!("кадр экрана не переведён для окна и пропущен"),
                }
            }
        });
        Self { task: Some(task) }
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Переводит кадр SDK в изображение окна. Служебные кадры меньше `MIN_FRAME_EDGE`
/// пропускаются — по исходному размеру, до уменьшения; возврат — исходный размер отдельно
/// от изображения. Общий путь чужого экрана и своего превью.
fn to_image(frame: &BoxVideoFrame, target: Option<(u32, u32)>) -> Option<((u32, u32), ColorImage)> {
    let buffer = frame.buffer.as_ref();
    let (width, height) = (buffer.width() as usize, buffer.height() as usize);
    if width < MIN_FRAME_EDGE || height < MIN_FRAME_EDGE {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "стороны кадра взяты из u32 (buffer.width()/height()) и в u32 возвращаются без потерь"
    )]
    let source = (width as u32, height as u32);
    Some((source, i420_to_image(&mut buffer.to_i420(), target)))
}

/// Переводит кадр I420 в изображение окна: RGBA, построчно, без запаса в строках. Кадр больше
/// цели уменьшается средствами SDK (`screen::scaled_size`, libyuv в пребилде, усреднением —
/// проверено пробой шага 8); увеличения нет. Общий путь чужого экрана и своего превью.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "геометрия кадра: usize/u32-размеры уходят в i32/u32-аргументы to_argb и scale libwebrtc; стороны экрана заведомо в пределах i32"
)]
fn i420_to_image(buffer: &mut I420Buffer, target: Option<(u32, u32)>) -> ColorImage {
    let source = (buffer.width(), buffer.height());
    let scaled = screen::scaled_size(source, target);
    let (width, height) = (scaled.0 as usize, scaled.1 as usize);
    // У libwebrtc формат `ABGR` — это байты R, G, B, A в памяти: ровно их ждёт `ColorImage`.
    let mut rgba = vec![0; width * height * 4];
    if scaled == source {
        buffer.to_argb(
            VideoFormatType::ABGR,
            &mut rgba,
            (width * 4) as u32,
            width as i32,
            height as i32,
        );
    } else {
        let reduced = buffer.scale(scaled.0 as i32, scaled.1 as i32);
        reduced.to_argb(
            VideoFormatType::ABGR,
            &mut rgba,
            (width * 4) as u32,
            width as i32,
            height as i32,
        );
    }
    ColorImage::from_rgba_unmultiplied([width, height], &rgba)
}

/// Куда поток захвата кладёт кадры своего превью: очередь с поколением, цель уменьшения
/// и просьба окну перерисоваться.
#[derive(Clone)]
pub struct PreviewSink {
    frames: Arc<LatestFrame>,
    /// Поколение очереди на старте показа: после очистки (`LatestFrame::clear`) кадры этого
    /// показа в очередь не попадают.
    generation: u64,
    target: Arc<ScreenTarget>,
    repaint: egui::Context,
}

impl PreviewSink {
    pub fn new(frames: Arc<LatestFrame>, target: Arc<ScreenTarget>, repaint: egui::Context) -> Self {
        // Поколение фиксируется при старте: очистка очереди после него отменяет плоды этого показа.
        let generation = frames.generation();
        Self {
            frames,
            generation,
            target,
            repaint,
        }
    }

    /// Переводит кадр своего захвата для превью — только пока окно задало цель уменьшения
    /// (`ScreenTarget`): без цели превью не показывается, и захват ничего не переводит зря.
    pub fn publish(&self, buffer: &mut I420Buffer) {
        let Some(target) = self.target.get() else { return };
        let source = (buffer.width(), buffer.height());
        let image = i420_to_image(buffer, Some(target));
        self.frames.replace(self.generation, source, image);
        self.repaint.request_repaint();
    }
}

/// Выбор в «Смотрю»: чей экран смотрит участник. `None` — «Ничего».
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Watch(Option<String>);

impl Watch {
    /// Участник, чей экран смотрят.
    #[must_use]
    pub fn identity(&self) -> Option<&str> {
        self.0.as_deref()
    }

    /// Выбор пользователя: смотреть экран `identity`, если тот его показывает, иначе «Ничего».
    /// Возвращает `true`, если выбор изменился.
    pub fn choose(&mut self, identity: Option<String>, participants: &[ParticipantRow]) -> bool {
        let chosen = identity.filter(|identity| showing(participants, identity));
        if chosen == self.0 {
            return false;
        }
        self.0 = chosen;
        true
    }

    /// Смотрит ли зритель прямо сейчас живой показ: выбран участник, который показывает экран.
    /// Выбор переживает конец показа и выход показывающего (в области остаётся последний
    /// кадр), поэтому «не живой» — это и «Ничего», и протухший выбор без идущего показа.
    #[must_use]
    pub fn is_watching_live(&self, participants: &[ParticipantRow]) -> bool {
        self.identity().is_some_and(|identity| showing(participants, identity))
    }

    /// Проверка после переподключения. Выбор держится, только если показывающий вернулся с экраном.
    /// Возвращает `true`, если выбор сбросился на «Ничего».
    pub fn reconnected(&mut self, participants: &[ParticipantRow]) -> bool {
        let lost = self.identity().is_some_and(|identity| !showing(participants, identity));
        if lost {
            self.0 = None;
        }
        lost
    }
}

/// Показывает ли участник экран прямо сейчас.
#[must_use]
pub fn showing(participants: &[ParticipantRow], identity: &str) -> bool {
    participants.iter().any(|row| row.identity == identity && row.screen_on)
}

#[cfg(test)]
mod tests {
    use livekit::webrtc::video_frame::{VideoFrame, VideoRotation};

    use super::*;

    fn row(identity: &str, screen_on: bool) -> ParticipantRow {
        ParticipantRow {
            identity: identity.to_string(),
            name: identity.to_uppercase(),
            is_self: false,
            speaking: false,
            microphone_on: false,
            screen_on,
            screen_codec: String::new(),
        }
    }

    fn frame(width: u32, height: u32) -> BoxVideoFrame {
        VideoFrame {
            rotation: VideoRotation::VideoRotation0,
            timestamp_us: 0,
            frame_metadata: None,
            buffer: Box::new(I420Buffer::new_black(width, height)),
        }
    }

    /// Кадр одного цвета в I420: 601-ограниченный диапазон, как у кодировщика.
    fn plain_frame(width: u32, height: u32, luma: u8, chroma_blue: u8, chroma_red: u8) -> BoxVideoFrame {
        let mut buffer = I420Buffer::new(width, height);
        {
            let (y, u, v) = buffer.data_mut();
            y.fill(luma);
            u.fill(chroma_blue);
            v.fill(chroma_red);
        }
        VideoFrame {
            rotation: VideoRotation::VideoRotation0,
            timestamp_us: 0,
            frame_metadata: None,
            buffer: Box::new(buffer),
        }
    }

    #[test]
    fn sdk_scale_averages_instead_of_picking() {
        // Проба «что не сверено» спеки V2: усреднение обязательно, выбор ближайшего пикселя
        // рвёт тонкий текст. Полосы 255/0 при уменьшении 2:1 обязаны стать серым.
        let mut buffer = I420Buffer::new(4, 4);
        {
            let (y, u, v) = buffer.data_mut();
            assert_eq!(y.len(), 16, "без запаса в строках");
            for row in 0..4usize {
                for col in 0..4usize {
                    y[row * 4 + col] = if col % 2 == 0 { 255 } else { 0 };
                }
            }
            u.fill(128);
            v.fill(128);
        }
        let scaled = buffer.scale(2, 2);
        let mut rgba = vec![0u8; 2 * 2 * 4];
        scaled.to_argb(VideoFormatType::ABGR, &mut rgba, 8, 2, 2);
        for px in rgba.chunks_exact(4) {
            let (r, g, b) = (px[0], px[1], px[2]);
            assert!(
                (100..155).contains(&r) && (100..155).contains(&g) && (100..155).contains(&b),
                "полосы должны усредниться в серый, получили {r} {g} {b}"
            );
        }
    }

    #[test]
    fn larger_than_target_frame_is_reduced_and_keeps_its_source_size() {
        let image = to_image(&frame(64, 32), Some((32, 16))).expect("кадр переведён");
        assert_eq!(image.0, (64, 32), "исходный размер несётся отдельно от изображения");
        assert_eq!(image.1.size, [32, 16], "изображение уменьшено до цели");
        assert_eq!(
            to_image(&frame(64, 32), Some((64, 32))).expect("равен цели").1.size,
            [64, 32],
            "равен цели — как есть"
        );
        assert_eq!(
            to_image(&frame(64, 32), Some((128, 64))).expect("меньше цели").1.size,
            [64, 32],
            "увеличение запрещено"
        );
        assert_eq!(
            to_image(&frame(64, 32), None).expect("цели нет").1.size,
            [64, 32],
            "цели нет — как есть"
        );
    }

    #[test]
    fn service_frames_are_skipped_before_the_downscale() {
        // Порог — по исходному размеру, до уменьшения: цель не протаскивает мелочь.
        assert!(to_image(&frame(8, 8), Some((2, 2))).is_none());
    }

    #[test]
    fn downscale_plus_conversion_is_no_slower_than_conversion_alone() {
        // Замер спеки V2: синтетический кадр 2560×1440, «перевод в RGBA» против
        // «уменьшение до 1000×562 + перевод». libyuv живёт в пребилде и в debug быстр.
        let big = plain_frame(2560, 1440, 126, 128, 128);
        let shortest = |target: Option<(u32, u32)>| {
            (0..5)
                .map(|_| {
                    let started = Instant::now();
                    to_image(&big, target).expect("кадр переведён");
                    started.elapsed()
                })
                .min()
                .expect("есть замер")
        };
        let before = shortest(None);
        let after = shortest(Some((1000, 562)));
        assert!(after <= before, "после ({after:?}) не дольше, чем до ({before:?})");
    }

    #[test]
    fn screen_target_carries_the_last_size() {
        let target = ScreenTarget::default();
        assert_eq!(target.get(), None, "цели ещё нет");
        target.set(Some((1200, 675)));
        assert_eq!(target.get(), Some((1200, 675)));
        target.set(None);
        assert_eq!(target.get(), None);
    }

    #[test]
    fn frame_becomes_an_opaque_image_of_the_same_size() {
        let (_, image) = to_image(&frame(64, 32), None).expect("кадр переведён");
        assert_eq!(image.size, [64, 32]);
        // Чёрный кадр остаётся чёрным и непрозрачным: байты кадра идут как R, G, B, A.
        assert_eq!(image.pixels.len(), 64 * 32);
        assert!(
            image
                .pixels
                .iter()
                .all(|pixel| *pixel == egui::Color32::from_rgb(0, 0, 0)),
            "{:?}",
            &image.pixels[..4]
        );
    }

    #[test]
    fn tiny_service_frames_are_skipped() {
        // SDK шлёт такие, когда трек останавливается: показывать их не нужно.
        assert!(to_image(&frame(8, 8), None).is_none());
        assert!(to_image(&frame(1920, 1), None).is_none());
        assert!(to_image(&frame(32, 32), None).is_some(), "первый нормальный размер");
    }

    #[test]
    fn grey_frame_stays_grey() {
        let (_, image) = to_image(&plain_frame(64, 32, 126, 128, 128), None).expect("кадр переведён");
        for pixel in &image.pixels {
            let [r, g, b, a] = pixel.to_array();
            assert_eq!(
                [r, g, b, a],
                [128, 128, 128, 255],
                "серый остаётся серым и непрозрачным"
            );
        }
    }

    #[test]
    fn red_frame_stays_red() {
        // Красный в I420: яркость 82, синяя составляющая 90, красная 240. Так проверяется
        // порядок каналов: серый и чёрный его не различают.
        let (_, image) = to_image(&plain_frame(64, 32, 82, 90, 240), None).expect("кадр переведён");
        for pixel in &image.pixels {
            let [r, g, b, a] = pixel.to_array();
            assert!(
                r > 200 && g < 60 && b < 60 && a == 255,
                "красный остаётся красным: [{r}, {g}, {b}, {a}]"
            );
        }
    }

    #[test]
    fn window_keeps_only_the_newest_frame() {
        let frames = LatestFrame::default();
        assert!(frames.newer(None).is_none(), "кадров ещё нет");
        let generation = frames.generation();
        frames.replace(generation, (2, 2), ColorImage::filled([2, 1], egui::Color32::WHITE));
        frames.replace(generation, (2, 2), ColorImage::filled([2, 1], egui::Color32::BLACK));
        let newest = frames.newer(None).expect("есть кадр");
        assert_eq!(*newest.image, ColorImage::filled([2, 1], egui::Color32::BLACK));
        assert!(frames.newer(Some(newest.serial)).is_none(), "этот кадр уже показан");
        frames.clear();
        assert!(frames.newer(None).is_none());
    }

    #[test]
    fn late_frame_of_a_cancelled_reception_is_dropped() {
        let frames = LatestFrame::default();
        let cancelled = frames.generation();
        frames.replace(cancelled, (2, 2), ColorImage::filled([2, 1], egui::Color32::WHITE));
        frames.clear();
        assert!(frames.is_empty());
        // Отменённая задача заканчивает перевод кадра уже после очистки.
        frames.replace(cancelled, (2, 2), ColorImage::filled([2, 1], egui::Color32::BLACK));
        assert!(
            frames.is_empty(),
            "кадр отменённого приёма не попадает в очищенную очередь"
        );
        let current = frames.generation();
        assert_ne!(current, cancelled);
        frames.replace(current, (2, 2), ColorImage::filled([2, 1], egui::Color32::BLACK));
        assert!(!frames.is_empty(), "новый приём кладёт кадры");
    }

    #[test]
    fn idle_counts_from_the_last_real_frame_and_survives_clear() {
        let frames = LatestFrame::default();
        assert_eq!(frames.idle(), None, "кадров ещё не было вовсе");
        frames.replace(
            frames.generation(),
            (4, 4),
            ColorImage::from_rgba_unmultiplied([4, 4], &[128u8; 4 * 4 * 4]),
        );
        let idle = frames.idle().expect("кадр был");
        assert!(idle < Duration::from_secs(1), "отметка свежего кадра: {idle:?}");
        // Очистка не сбрасывает отметку: сторож застоя должен видеть паузу приёма и
        // разворачивать подписку, пока кадры не пошли.
        frames.clear();
        assert!(frames.idle().is_some());
    }

    #[test]
    fn preview_follows_the_window_target_or_stays_quiet() {
        let frames = Arc::new(LatestFrame::default());
        let target = Arc::new(ScreenTarget::default());
        let sink = PreviewSink::new(frames.clone(), target.clone(), egui::Context::default());
        sink.publish(&mut I420Buffer::new_black(64, 32));
        assert!(frames.is_empty(), "цели нет — превью не переводится");
        target.set(Some((32, 16)));
        sink.publish(&mut I420Buffer::new_black(64, 32));
        let frame = frames.newer(None).expect("кадр превью");
        assert_eq!(
            frame.source,
            (64, 32),
            "исходный размер несётся отдельно от изображения"
        );
        assert_eq!(
            (frame.image.size[0], frame.image.size[1]),
            (32, 16),
            "кадр уменьшен до цели"
        );
        // Очистка очереди меняет поколение: кадры этого показа больше не попадают в очередь.
        frames.clear();
        sink.publish(&mut I420Buffer::new_black(64, 32));
        assert!(
            frames.is_empty(),
            "кадр закончившегося показа не попадает в очищенную очередь"
        );
    }

    #[test]
    fn only_participant_showing_a_screen_can_be_chosen() {
        let participants = [row("a", true), row("b", false)];
        let mut watch = Watch::default();
        assert!(!watch.choose(None, &participants), "«Ничего» уже выбрано");
        assert!(
            !watch.choose(Some("b".to_string()), &participants),
            "не показывает: остаётся «Ничего»"
        );
        assert_eq!(watch.identity(), None);
        assert!(watch.choose(Some("a".to_string()), &participants));
        assert!(
            watch.choose(Some("b".to_string()), &participants),
            "выбранный перестал показывать: сброс на «Ничего»"
        );
        assert_eq!(watch.identity(), None);
        assert!(watch.choose(Some("a".to_string()), &participants));
        assert_eq!(watch.identity(), Some("a"));
        assert!(!watch.choose(Some("a".to_string()), &participants), "выбор тот же");
        assert!(showing(&participants, "a") && !showing(&participants, "b"));
    }

    #[test]
    fn watching_is_live_only_while_the_chosen_screen_shows() {
        let participants = [row("a", true), row("b", true)];
        let mut watch = Watch::default();
        assert!(!watch.is_watching_live(&participants), "«Ничего» — живого показа нет");
        watch.choose(Some("a".to_string()), &participants);
        assert!(watch.is_watching_live(&participants));
        // Показывающий закончил показ: выбор остаётся, но живым он больше не считается —
        // новая демонстрация может включиться автоматически.
        let stopped = [row("a", false), row("b", true)];
        assert!(!watch.is_watching_live(&stopped), "показ кончился");
        assert_eq!(watch.identity(), Some("a"), "выбор переживает конец показа");
        // Показывающий вышел из комнаты: строка исчезла, выбор всё ещё держится.
        let gone = [row("b", true)];
        assert!(!watch.is_watching_live(&gone));
        assert_eq!(watch.identity(), Some("a"));
    }

    #[test]
    fn choice_survives_own_reconnect_only_if_the_screen_returns() {
        let participants = [row("a", true), row("b", true)];
        let mut watch = Watch::default();
        watch.choose(Some("a".to_string()), &participants);
        assert!(!watch.reconnected(&participants), "показывающий вернулся с экраном");
        assert_eq!(watch.identity(), Some("a"));
        assert!(
            watch.reconnected(&[row("a", false), row("b", true)]),
            "экран не вернулся: сброс"
        );
        assert_eq!(watch.identity(), None);
        assert!(!watch.reconnected(&[]), "выбора уже нет");
    }
}
