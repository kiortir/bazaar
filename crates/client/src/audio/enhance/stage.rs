//! Нить улучшенного шумоподавления за интерфейсом `EnhancedStage`: рабочая стадия
//! (модель живёт и умирает вместе с нитью) и подмена для тестов.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use std::time::Duration;

use super::{FRAME, LAG_FRAMES, WARMUP_FRAMES, engine::DfEngine};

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
    /// Останавливает нить: память модели освобождается (спека A9, раздел 4).
    fn shutdown(self: Box<Self>);
}

/// Рабочая нить: модель создаётся в ней самой и живёт, пока нить не остановлена.
/// Первые 103 выхода выбрасываются: 100 кадров прогрева и 3 кадра отставания выхода.
pub(crate) struct ThreadStage {
    input: std::sync::mpsc::Sender<[i16; FRAME]>,
    output: std::sync::mpsc::Receiver<[i16; FRAME]>,
    ready: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
}

impl ThreadStage {
    /// Запускает нить и сразу возвращается: модель создаётся в нити (0,11–0,19 с в release).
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

/// Тело нити: ничего, кроме модели. Умирает вместе с каналом кадров (`shutdown`).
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
    ready.store(true, Ordering::Relaxed);
    let mut received = 0usize;
    while let Ok(frame) = input.recv() {
        match engine.process(&frame) {
            Ok(enhanced) => {
                received += 1;
                // Прогрев (100 кадров) и отставание выхода (3 кадра): выход подачи N
                // уходит на вызове N + 3, выходы прогрева выбрасываются.
                if received > WARMUP_FRAMES + LAG_FRAMES {
                    let _ = output.send(enhanced);
                }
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

    fn shutdown(self: Box<Self>) {
        // Падение отправителя завершает `recv` нити, модель роняется вместе с ней.
    }
}

/// Чем создавать нить: рабочая `ThreadStage::spawn` или подмена в тестах.
pub(crate) type StageFactory = fn() -> Box<dyn EnhancedStage>;

/// Подмена для тестов: выполняет контракт стадии без нити и модели — очередь, первые
/// 100 выходов выброшены, выход отстаёт на 3 подачи. Выход — тот же поданный кадр,
/// поэтому тесты машин состояний идут на предсказуемом материале (спека A9, раздел 9).
#[cfg(test)]
pub(crate) struct FakeStage {
    queue: std::collections::VecDeque<[i16; FRAME]>,
    fed: usize,
}

#[cfg(test)]
impl FakeStage {
    #[expect(
        clippy::new_ret_no_self,
        reason = "`new` — фабрика `StageFactory`: возвращает `Box<dyn EnhancedStage>`, подменяя рабочую нить в тестах; `Self` скрыт за объектной безопасностью"
    )]
    pub(crate) fn new() -> Box<dyn EnhancedStage> {
        Box::new(Self {
            queue: std::collections::VecDeque::new(),
            fed: 0,
        })
    }
}

#[cfg(test)]
impl EnhancedStage for FakeStage {
    fn poll(&mut self) -> StagePoll {
        StagePoll::Ready
    }

    fn feed(&mut self, frame: &[i16; FRAME]) {
        self.fed += 1;
        // Прогрев (первые 100 подач) выбрасывается, как у рабочей нити: выход для подачи
        // N появляется из take на подаче N + 3.
        if self.fed > WARMUP_FRAMES {
            self.queue.push_back(*frame);
        }
    }

    fn take(&mut self) -> StageReply {
        StageReply::Frame(self.queue.pop_front().expect("выход после прогрева есть"))
    }

    fn shutdown(self: Box<Self>) {}
}
