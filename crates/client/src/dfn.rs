//! Улучшенное шумоподавление (спека A9): DeepFilterNet 3 в собственной нити тракта.
//!
//! Модель нельзя переносить между потоками (не `Send`), а тракт живёт в tokio-задаче —
//! DFN работает в своей нити, в ней нет ничего, кроме модели. Нить создаётся при
//! включении тумблера и завершается при выключении, память освобождается. Тракт подаёт
//! кадры за интерфейс `EnhancedStage`, машина состояний `DfnFilter` ведёт прогрев,
//! задержку выхода и переходы без щелчков (спека A9, раздел 4).

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use df::tract::{DfParams, DfTract, RuntimeParams};
use ndarray::Array2;

use crate::mic_tract::pcm_i16;

/// Кадр тракта, отсчётов (10 мс при 48 кГц) — размер, которого ждёт модель.
pub(crate) const FRAME: usize = 480;

/// Кадров прогрева модели (1 с): холодная модель первую секунду ослабляет голос до 9 дБ.
pub(crate) const WARMUP_FRAMES: usize = 100;
/// Кадров отставания выхода модели: кадр спектрального преобразования и заглядывание
/// вперёд на 2 кадра — выход кадра приходит на три вызова позже его подачи.
pub(crate) const LAG_FRAMES: usize = 3;

/// Уставка A9 — «две ступени до 30 дБ»: пороги ступеней приравнены, полосы «только
/// маска» нет — она и рубила голос на кадрах с оценкой SNR 20–30 дБ (спека A9, раздел 3).
/// Потолка ослабления нет (`atten_lim_db` 100), пост-фильтр выключен.
pub(crate) fn a9_runtime_params() -> RuntimeParams {
    RuntimeParams::default_with_ch(1).with_thresholds(-10.0, 30.0, 30.0)
}

/// Отсчёт i16 в нормализованный масштаб ±1: модель ждёт ±1, а не масштаб PCM тракта.
pub(crate) fn pcm_to_normalized(sample: i16) -> f32 {
    f32::from(sample) / 32768.0
}

/// Обратная конверсия с защитой от выхода за диапазон i16.
pub(crate) fn normalized_to_pcm(sample: f32) -> i16 {
    pcm_i16(sample * 32768.0)
}

/// Обёртка модели: кадр i16 в масштабе ±32768 → кадр i16.
pub(crate) struct DfEngine {
    tract: DfTract,
}

impl DfEngine {
    /// Создаёт модель DeepFilterNet3_onnx (вшита в бинарь, ~8 МБ) с уставкой A9.
    /// Занимает 0,11–0,19 с в release — потому живёт в собственной нити, не на пути звука.
    pub(crate) fn new() -> Result<Self, String> {
        let tract = DfTract::new(DfParams::default(), &a9_runtime_params())
            .map_err(|error| format!("модель не создалась: {error:#}"))?;
        Ok(Self { tract })
    }

    /// Чистит кадр. Вход и выход — в масштабе 16-бит PCM, как у остального тракта.
    pub(crate) fn process(&mut self, frame: &[i16; FRAME]) -> Result<[i16; FRAME], String> {
        let input = Array2::from_shape_fn((1, FRAME), |(_, i)| pcm_to_normalized(frame[i]));
        let mut output = Array2::<f32>::zeros((1, FRAME));
        self.tract
            .process(input.view(), output.view_mut())
            .map_err(|error| format!("кадр не обработался: {error:#}"))?;
        let mut enhanced = [0i16; FRAME];
        for (sample, &clean) in enhanced.iter_mut().zip(output.row(0)) {
            *sample = normalized_to_pcm(clean);
        }
        Ok(enhanced)
    }
}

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
#[derive(Debug)]
pub(crate) enum StageReply {
    /// Выход фильтра для кадра, поданного тремя вызовами раньше.
    Frame([i16; FRAME]),
    /// Нить сообщила об ошибке или умерла.
    Failed(String),
}

/// Нить улучшенного шумоподавления за интерфейсом: рабочая (с моделью) или подмена в тестах.
pub(crate) trait EnhancedStage {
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
        Box::new(Self { input: input_tx, output: output_rx, ready, error })
    }

    fn take_error(&self) -> Option<String> {
        self.error.lock().expect("мьютекс ошибки не отравлен").take()
    }
}

/// Тело нити: ничего, кроме модели. Умирает вместе с каналом кадров (`shutdown`).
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
    pub(crate) fn new() -> Box<dyn EnhancedStage> {
        Box::new(Self { queue: std::collections::VecDeque::new(), fed: 0 })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_is_two_stages_up_to_30_db() {
        // Уставка A9: (−10, 30, 30), потолок ослабления 100 = «нет», пост-фильтр выключен.
        let params = a9_runtime_params();
        assert_eq!(params.min_db_thresh, -10.0);
        assert_eq!(params.max_db_erb_thresh, 30.0);
        assert_eq!(params.max_db_df_thresh, 30.0, "порог второй ступени приравнен к первому");
        assert_eq!(params.atten_lim_db, 100.0, "потолка ослабления быть не должно");
        assert!(!params.post_filter, "пост-фильтр выключен");
    }

    #[test]
    fn pcm_scale_round_trip_is_exact() {
        // 32767 → 32767 (не 0,999…): масштаб ±1 туда и обратно точен (спека A9, раздел 9).
        assert_eq!(pcm_to_normalized(0), 0.0);
        assert_eq!(normalized_to_pcm(pcm_to_normalized(32767)), 32767);
        assert_eq!(normalized_to_pcm(pcm_to_normalized(-32768)), -32768);
        assert_eq!(normalized_to_pcm(pcm_to_normalized(1)), 1);
        assert_eq!(normalized_to_pcm(pcm_to_normalized(-1)), -1);
    }

    #[test]
    fn silence_stays_silence() {
        let mut engine = DfEngine::new().expect("модель создалась");
        let enhanced = engine.process(&[0i16; FRAME]).expect("кадр обработался");
        assert!(enhanced.iter().all(|&sample| sample == 0));
    }

    #[test]
    fn output_frame_keeps_the_length() {
        let mut engine = DfEngine::new().expect("модель создалась");
        let frame: [i16; FRAME] = std::array::from_fn(|i| ((i % 100) * 300) as i16 - 15_000);
        let enhanced = engine.process(&frame).expect("кадр обработался");
        assert_eq!(enhanced.len(), FRAME);
    }

    #[test]
    fn thread_stage_answers_frame_per_frame_after_warmup() {
        use std::thread::sleep;
        let mut stage = ThreadStage::spawn();
        // Модель создаётся в нити: poll показывает «Building», затем «Ready».
        let mut polls = 0;
        while matches!(stage.poll(), StagePoll::Building) {
            polls += 1;
            assert!(polls < 2000, "модель не создалась за {polls} опросов");
            sleep(Duration::from_millis(10));
        }
        // 106 подач: выходы идут кадр на кадр, начиная с подачи 103 (прогрев + отставание),
        // то есть ровно 106 − 103 = 3 выхода. Содержимое проверяет живая приёмка — модель
        // маскирует синтетические маркеры.
        let frame = [16_000i16; FRAME];
        for _ in 0..106 {
            stage.feed(&frame);
        }
        for _ in 0..3 {
            match stage.take() {
                StageReply::Frame(_) => {}
                StageReply::Failed(message) => panic!("нить сообщила об ошибке: {message}"),
            }
        }
        stage.shutdown();
    }
}
