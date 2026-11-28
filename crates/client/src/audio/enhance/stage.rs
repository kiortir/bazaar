//! Нить улучшенного шумоподавления за интерфейсом `EnhancedStage`: рабочая стадия
//! (модель живёт и умирает вместе с нитью) и подмена для тестов. Нить резидентная:
//! тёплый старт (`OPEN_WORK`, OW-9) — модель строится и прогревается тихими кадрами
//! ещё до готовности, парковка между включениями сбрасывает невостребованные выходы.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use std::time::Duration;

use super::{FRAME, WARMUP_FRAMES, engine::DfEngine};

/// Готовность нити к приёму кадров.
#[derive(Debug)]
pub(crate) enum StagePoll {
    /// Модель ещё создаётся: кадры нити не отдавать (спека A9, таблица состояний).
    Building,
    /// Модель готова: кадры можно подавать.
    Ready,
    /// Нить сообщила об ошибке или умерла.
    Failed(String),
}

/// Ответ нити на поданный кадр.
#[expect(
    clippy::large_enum_variant,
    reason = "кадр 480 отсчётов i16 — штатный груз стадии: `Box` добавил бы аллокацию на каждый кадр тракта ради пары байтов выигрыша"
)]
#[derive(Debug)]
pub(crate) enum StageReply {
    /// Выход фильтра для кадра, поданного тремя вызовами раньше.
    Frame([i16; FRAME]),
    /// Нить сообщила об ошибке или умерла.
    Failed(String),
}

/// Нить улучшенного шумоподавления за интерфейсом: рабочая (с моделью) или подмена в тестах.
/// Стадии `Send`: конвейер тракта — tokio-задача, рука держит стадию через await. Сама
/// модель чужих потоков не покидает — она создаётся и живёт в своей нити, наружу торчат
/// только каналы и атомики.
pub(crate) trait EnhancedStage: Send {
    /// Спрашивает о готовности модели: состояние «Создание модели» → «Прогрев».
    fn poll(&mut self) -> StagePoll;
    /// Подаёт кадр на вход нити, ничего не ожидая.
    fn feed(&mut self, frame: &[i16; FRAME]);
    /// Дожидается выхода для кадра, поданного тремя вызовами раньше. Блокировка — на время
    /// обработки кадра нитью (0,43–0,53 мс, максимум 2,7 мс в release), меньше такта захвата.
    fn take(&mut self) -> StageReply;
    /// Сбрасывает невостребованные выходы — хвост смешения перед парковкой: повторное
    /// включение должно начинать с выходов новой подачи, а не с хвоста прежней.
    fn reset_output(&mut self);
}

/// Рабочая нить: модель создаётся в ней самой и живёт, пока нить не остановлена.
/// До поднятия флага готовности нить строит модель и прогревает её ста тихими кадрами,
/// поэтому «Ready» означает «построена и прогрета». Живёт резидентно: парковка между
/// включениями не останавливает нить, остановка — только падение владельца.
pub(crate) struct ThreadStage {
    input: std::sync::mpsc::Sender<[i16; FRAME]>,
    output: std::sync::mpsc::Receiver<[i16; FRAME]>,
    ready: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
}

impl ThreadStage {
    /// Запускает нить и сразу возвращается: модель создаётся и прогревается в нити
    /// (0,11–0,19 с постройки + ~33 мс прогрева в release).
    pub(crate) fn spawn() -> Box<dyn EnhancedStage> {
        let (input_tx, input_rx) = std::sync::mpsc::channel();
        let (output_tx, output_rx) = std::sync::mpsc::channel();
        let ready = Arc::new(AtomicBool::new(false));
        let error = Arc::new(Mutex::new(None));
        // Клоны уходят в нить: оригиналы остаются в `ThreadStage` (`move`-замыкание
        // забрало бы их целиком, и структура не собралась бы).
        let (thread_ready, thread_error) = (ready.clone(), error.clone());
        std::thread::Builder::new()
            .name("dfn".to_string())
            .spawn(move || thread_body(input_rx, output_tx, thread_ready, thread_error))
            .expect("нить DFN запускается");
        Box::new(Self {
            input: input_tx,
            output: output_rx,
            ready,
            error,
        })
    }

    fn take_error(&self) -> Option<String> {
        self.error.lock().expect("мьютекс ошибки не отравлен").take()
    }
}

/// Тело нити: ничего, кроме модели. Умирает вместе с каналом кадров (падение владельца).
/// Прогрев (100 тихих кадров) делается до поднятия флага готовности: тёплый старт
/// (`OPEN_WORK`, OW-9) — клик тумблера не ждёт ни постройки модели, ни прогрева.
#[expect(
    clippy::needless_pass_by_value,
    reason = "тело нити принимает владение каналами и флагами: передача по значению переносит их из `move`-замыкания в нить, где они живут до её конца"
)]
fn thread_body(
    input: std::sync::mpsc::Receiver<[i16; FRAME]>,
    output: std::sync::mpsc::Sender<[i16; FRAME]>,
    ready: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
) {
    let mut engine = match DfEngine::new() {
        Ok(engine) => engine,
        Err(message) => {
            *error.lock().expect("мьютекс ошибки не отравлен") = Some(message);
            return;
        }
    };
    let silence = [0i16; FRAME];
    for _ in 0..WARMUP_FRAMES {
        if engine.process(&silence).is_err() {
            *error.lock().expect("мьютекс ошибки не отравлен") =
                Some("модель не прошла прогрев".to_string());
            return;
        }
    }
    ready.store(true, Ordering::Relaxed);
    while let Ok(frame) = input.recv() {
        match engine.process(&frame) {
            // Отставание выхода (3 кадра) держит машина: выход подачи N забирается
            // `take` на три подачи позже. Нить отдаёт каждый выход.
            Ok(enhanced) => {
                let _ = output.send(enhanced);
            }
            Err(message) => {
                *error.lock().expect("мьютекс ошибки не отравлен") = Some(message);
                return;
            }
        }
    }
}

impl EnhancedStage for ThreadStage {
    fn poll(&mut self) -> StagePoll {
        if let Some(message) = self.take_error() {
            return StagePoll::Failed(message);
        }
        if self.ready.load(Ordering::Relaxed) {
            StagePoll::Ready
        } else {
            StagePoll::Building
        }
    }

    fn feed(&mut self, frame: &[i16; FRAME]) {
        // Ошибка отправки означает мёртвую нить — её увидит `poll` или `take`.
        let _ = self.input.send(*frame);
    }

    fn take(&mut self) -> StageReply {
        if let Some(message) = self.take_error() {
            return StageReply::Failed(message);
        }
        match self.output.recv_timeout(Duration::from_secs(2)) {
            Ok(enhanced) => StageReply::Frame(enhanced),
            // Нить умерла (в том числе паника модели) или перестала отвечать: тракт
            // вернётся на RNNoise, а не зависнет.
            Err(_) => StageReply::Failed(
                self.take_error()
                    .unwrap_or_else(|| "нить улучшенного шумоподавления не отвечает".to_string()),
            ),
        }
    }

    fn reset_output(&mut self) {
        // Хвост смешения — до трёх выходов. Нить успевает их выдать за такт захвата:
        // цикл заканчивается после 5 мс тишины, задержка на пути выключения — один такт.
        while self.output.recv_timeout(Duration::from_millis(5)).is_ok() {}
    }
}

/// Чем создавать нить: рабочая `ThreadStage::spawn` или подмена в тестах.
pub(crate) type StageFactory = fn() -> Box<dyn EnhancedStage>;

/// Подмена для тестов: выполняет контракт стадии без нити и модели — очередь выходов
/// (каждая подача даёт выход, отставание забора держит машина) и, по требованию,
/// первые опросы «модель ещё строится». Выход — тот же поданный кадр, поэтому тесты
/// машин состояний идут на предсказуемом материале (спека A9, раздел 9).
#[cfg(test)]
pub(crate) struct FakeStage {
    queue: std::collections::VecDeque<[i16; FRAME]>,
    building_polls: usize,
    polled: usize,
}

#[cfg(test)]
impl FakeStage {
    #[expect(
        clippy::new_ret_no_self,
        reason = "`new` — фабрика `StageFactory`: возвращает `Box<dyn EnhancedStage>`, подменяя рабочую нить в тестах; `Self` скрыт за объектной безопасностью"
    )]
    pub(crate) fn new() -> Box<dyn EnhancedStage> {
        Self::with_building_polls(0)
    }

    /// Подмена, первые `polls` опросов отвечающая «модель ещё строится»: путь парковки
    /// при включении на ещё не построенной нити.
    pub(crate) fn with_building_polls(polls: usize) -> Box<dyn EnhancedStage> {
        Box::new(Self {
            queue: std::collections::VecDeque::new(),
            building_polls: polls,
            polled: 0,
        })
    }
}

#[cfg(test)]
impl EnhancedStage for FakeStage {
    fn poll(&mut self) -> StagePoll {
        self.polled += 1;
        if self.polled <= self.building_polls {
            StagePoll::Building
        } else {
            StagePoll::Ready
        }
    }

    fn feed(&mut self, frame: &[i16; FRAME]) {
        self.queue.push_back(*frame);
    }

    fn take(&mut self) -> StageReply {
        StageReply::Frame(self.queue.pop_front().expect("выход после прогрева есть"))
    }

    fn reset_output(&mut self) {
        self.queue.clear();
    }
}
