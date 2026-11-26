//! Улучшенное шумоподавление (спека A9): DeepFilterNet 3 в собственной нити тракта.
//!
//! Модель нельзя переносить между потоками (не `Send`), а тракт живёт в tokio-задаче —
//! DFN работает в своей нити, в ней нет ничего, кроме модели. Нить создаётся при
//! включении тумблера и завершается при выключении, память освобождается. Тракт подаёт
//! кадры за интерфейс `EnhancedStage`, машина состояний `DfnFilter` ведёт прогрев,
//! задержку выхода и переходы без щелчков (спека A9, раздел 4).

use std::collections::VecDeque;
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

/// Чем создавать нить: рабочая `ThreadStage::spawn` или подмена в тестах.
pub(crate) type StageFactory = fn() -> Box<dyn EnhancedStage>;

/// Фаза машины состояний улучшенного шумоподавления (спека A9, раздел 4). Нить держится
/// отдельно — так фазы меняются без заимствования стадии.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    /// Улучшенное шумоподавление неактивно: воздух — как без него.
    Off,
    /// Нить создаёт модель; кадры нити не отдаются.
    Creating,
    /// Кадры отдаются, выходы нити (первые 100 — прогрев) выбрасываются ею; в значении —
    /// сколько уже подано.
    Warmup(usize),
    /// Три кадра не уходят сразу: копятся выходы RNNoise для смесей перехода.
    Holding(usize),
    /// Три кадра смеси выходов RNNoise и DFN, вес DFN растёт.
    ToDfn(usize),
    /// Воздух — выход DFN.
    On,
    /// Три кадра смеси, вес DFN падает; затем накопленные выходы RNNoise подряд.
    ToRn(usize),
}

/// Вес выхода DFN в смеси кадра перехода: линейно по трём кадрам — 1/4, 1/2, 3/4 при
/// включении и 3/4, 1/2, 1/4 при выключении (спека A9, раздел 4).
fn dfn_weight(step: usize, rising: bool) -> f32 {
    let step = step as f32;
    if rising {
        (step + 1.0) / (LAG_FRAMES as f32 + 1.0)
    } else {
        (LAG_FRAMES as f32 - step) / (LAG_FRAMES as f32 + 1.0)
    }
}

/// Смешивает кадры по отсчётам: `dfn_share` — вес выхода DFN.
fn mix(rn: &[i16], dfn: &[i16; FRAME], dfn_share: f32) -> Vec<i16> {
    rn.iter()
        .zip(dfn)
        .map(|(&rn_sample, &dfn_sample)| {
            pcm_i16(f32::from(rn_sample) * (1.0 - dfn_share) + f32::from(dfn_sample) * dfn_share)
        })
        .collect()
}

/// Машина состояний улучшенного шумоподавления. RNNoise в тракте работает всегда: его
/// выход (`rn_out`) уходит в эфир, пока DFN не готов, и входит в смеси переходов; его
/// вероятность речи (`prob`) — детектор гейта A5, в режимах DFN она берётся того кадра,
/// которому соответствует выход DFN, то есть на `LAG_FRAMES` раньше.
pub(crate) struct DfnFilter {
    phase: Phase,
    /// Нить с моделью; `None` — улучшенное шумоподавление выключено или упало.
    stage: Option<Box<dyn EnhancedStage>>,
    /// Выходы RNNoise с вероятностями речи поданных кадров, до `LAG_FRAMES` пар: выход
    /// DFN для кадра N смешивается с RNNoise кадра N, гейт берёт вероятность кадра N.
    history: VecDeque<(Vec<i16>, f32)>,
    /// Просьба владельца: галочка «Улучшенное шумоподавление».
    requested: bool,
    factory: StageFactory,
    /// Ошибка нити, забирается `take_failure`.
    failure: Option<String>,
}

impl DfnFilter {
    pub(crate) fn new(factory: StageFactory) -> Self {
        Self {
            phase: Phase::Off,
            stage: None,
            history: VecDeque::new(),
            requested: false,
            factory,
            failure: None,
        }
    }

    /// Галочка «Улучшенное шумоподавление». Нить создаётся при включении и завершается
    /// при выключении; команды во время перехода вступают в силу после него.
    pub(crate) fn set_requested(&mut self, on: bool) {
        self.requested = on;
    }

    /// Смена микрофона: нить продолжается, её состояние сходится за секунду; история
    /// кадров прежнего устройства сбрасывается (спека A9, раздел 4).
    pub(crate) fn on_device_switch(&mut self) {
        self.history.clear();
    }

    /// Ошибка нити, если та случилась при обработке последнего кадра.
    pub(crate) fn take_failure(&mut self) -> Option<String> {
        self.failure.take()
    }

    /// Путь ошибки: нить остановлена, тумблер считается выключенным, тракт остаётся
    /// на RNNoise — эфир не менялся, текущий кадр уходит как обычно (спека A9, раздел 4).
    fn fail(&mut self, message: String, rn_out: &[i16], prob: f32) -> Vec<(Vec<i16>, f32)> {
        if let Some(stage) = self.stage.take() {
            stage.shutdown();
        }
        self.history.clear();
        self.phase = Phase::Off;
        self.requested = false;
        self.failure = Some(message);
        vec![(rn_out.to_vec(), prob)]
    }

    /// Обрабатывает входной кадр; возвращает кадры для эфира в порядке ухода с
    /// вероятностью речи каждого. `suppression_on` — состояние «Шумоподавления»:
    /// эффективный фильтр — DFN только при обоих включённых тумблерах.
    pub(crate) fn process(
        &mut self,
        frame: &[i16; FRAME],
        rn_out: &[i16],
        prob: f32,
        suppression_on: bool,
    ) -> Vec<(Vec<i16>, f32)> {
        let effective = suppression_on && self.requested;
        // Включение: нить создаётся с приходом тумблера, модель — в ней.
        if effective && self.stage.is_none() {
            self.stage = Some((self.factory)());
            self.phase = Phase::Creating;
        }
        // Выключение при создании модели и прогреве — сразу: в эфире ничего не менялось.
        if !effective && matches!(self.phase, Phase::Creating | Phase::Warmup(_)) {
            if let Some(stage) = self.stage.take() {
                stage.shutdown();
            }
            self.phase = Phase::Off;
        }
        match self.phase {
            Phase::Off | Phase::Creating => {
                if let Phase::Creating = self.phase {
                    let poll = self.stage.as_mut().expect("стадия при создании есть").poll();
                    match poll {
                        StagePoll::Ready => {
                            // Модель готова: кадр уходит в прогрев в этом же вызове — так прогрев
                            // не теряет кадр на RNNoise-пути, а оракулы тестов сходятся по индексам.
                            let stage = self.stage.as_mut().expect("стадия при создании есть");
                            stage.feed(frame);
                            self.phase =
                                if WARMUP_FRAMES > 1 { Phase::Warmup(1) } else { Phase::Holding(0) };
                            return vec![(rn_out.to_vec(), prob)];
                        }
                        StagePoll::Building => {}
                        StagePoll::Failed(message) => return self.fail(message, rn_out, prob),
                    }
                }
                vec![(rn_out.to_vec(), prob)]
            }
            Phase::Warmup(submitted) => {
                self.stage.as_mut().expect("стадия при прогреве есть").feed(frame);
                if submitted + 1 >= WARMUP_FRAMES {
                    self.phase = Phase::Holding(0);
                } else {
                    self.phase = Phase::Warmup(submitted + 1);
                }
                vec![(rn_out.to_vec(), prob)]
            }
            Phase::Holding(held) => {
                // Три кадра не уходят сразу: копятся для смесей (спека A9, раздел 4).
                self.stage.as_mut().expect("стадия при накоплении есть").feed(frame);
                self.history.push_back((rn_out.to_vec(), prob));
                if held + 1 >= LAG_FRAMES {
                    self.phase = Phase::ToDfn(0);
                } else {
                    self.phase = Phase::Holding(held + 1);
                }
                Vec::new()
            }
            Phase::ToDfn(mixed) => {
                let stage = self.stage.as_mut().expect("стадия при переходе на DFN есть");
                stage.feed(frame);
                match stage.take() {
                    StageReply::Frame(enhanced) => {
                        // История может быть пустой после смены устройства: нить продолжает работу,
                        // её состояние сходится за секунду (спека A9, раздел 4) — недостающую пару
                        // заменяет пара текущей подачи.
                        let (rn_old, prob_old) =
                            self.history.pop_front().unwrap_or_else(|| (rn_out.to_vec(), prob));
                        self.history.push_back((rn_out.to_vec(), prob));
                        if mixed + 1 >= LAG_FRAMES {
                            self.phase = Phase::On;
                        } else {
                            self.phase = Phase::ToDfn(mixed + 1);
                        }
                        vec![(mix(&rn_old, &enhanced, dfn_weight(mixed, true)), prob_old)]
                    }
                    StageReply::Failed(message) => self.fail(message, rn_out, prob),
                }
            }
            Phase::On => {
                let stage = self.stage.as_mut().expect("стадия в DFN есть");
                stage.feed(frame);
                match stage.take() {
                    StageReply::Frame(enhanced) => {
                        // RNNoise-кадр выбрасывается: в эфир уходит чистый выход DFN.
                        // История может быть пустой после смены устройства: нить продолжает работу,
                        // её состояние сходится за секунду (спека A9, раздел 4) — недостающую пару
                        // заменяет пара текущей подачи.
                        let (_rn_old, prob_old) =
                            self.history.pop_front().unwrap_or_else(|| (rn_out.to_vec(), prob));
                        self.history.push_back((rn_out.to_vec(), prob));
                        if !effective {
                            // Выключение вступает в силу после DFN: три кадра смеси назад
                            // на RNNoise — нити нужен её выход, чтобы смешать кадры обратно.
                            self.phase = Phase::ToRn(0);
                        }
                        vec![(enhanced.to_vec(), prob_old)]
                    }
                    StageReply::Failed(message) => self.fail(message, rn_out, prob),
                }
            }
            Phase::ToRn(mixed) => {
                let stage = self.stage.as_mut().expect("стадия при переходе на RNNoise есть");
                stage.feed(frame);
                match stage.take() {
                    StageReply::Frame(enhanced) => {
                        // История может быть пустой после смены устройства: нить продолжает работу,
                        // её состояние сходится за секунду (спека A9, раздел 4) — недостающую пару
                        // заменяет пара текущей подачи.
                        let (rn_old, prob_old) =
                            self.history.pop_front().unwrap_or_else(|| (rn_out.to_vec(), prob));
                        self.history.push_back((rn_out.to_vec(), prob));
                        let mut aired =
                            vec![(mix(&rn_old, &enhanced, dfn_weight(mixed, false)), prob_old)];
                        if mixed + 1 >= LAG_FRAMES {
                            // Нить больше не нужна: после трёх смешанных накопленные
                            // выходы RNNoise уходят подряд (спека A9, раздел 4).
                            // `shutdown` владеет нитью — забираем её из машины.
                            let stage =
                                self.stage.take().expect("стадия при переходе на RNNoise есть");
                            stage.shutdown();
                            self.phase = Phase::Off;
                            aired.extend(self.history.drain(..));
                        } else {
                            self.phase = Phase::ToRn(mixed + 1);
                        }
                        aired
                    }
                    StageReply::Failed(message) => self.fail(message, rn_out, prob),
                }
            }
        }
    }
}

/// Метод только для тестов (обычная сборка его не использует).
#[cfg(test)]
impl DfnFilter {
    /// Нить живёт (улучшенное шумоподавление активно).
    pub(crate) fn is_active(&self) -> bool {
        self.stage.is_some()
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

    /// Кадр с маркером-номером: первый отсчёт равен k, остальные — фону 500.
    fn marker_frame(k: i32) -> [i16; FRAME] {
        let mut frame = [500i16; FRAME];
        frame[0] = k as i16;
        frame
    }

    /// Прогоняет кадры 0..n: выход RNNoise всегда [700; 480], вероятность речи — k/1000.
    fn run(machine: &mut DfnFilter, n: usize, suppression: bool) -> Vec<(Vec<i16>, f32)> {
        let mut aired = Vec::new();
        let rn: Vec<i16> = vec![700; FRAME];
        for k in 0..n {
            aired.extend(machine.process(&marker_frame(k as i32), &rn, k as f32 / 1000.0, suppression));
        }
        aired
    }

    #[test]
    fn air_is_ordered_and_each_frame_once() {
        let mut machine = DfnFilter::new(FakeStage::new);
        machine.set_requested(true);
        let aired = run(&mut machine, 150, true);
        // 150 входов → 147 кадров эфира: 100 прогревных, 3 смеси, 44 чистых DFN,
        // выходы входов 147–149 ещё в полёте (отставание 3 кадра).
        assert_eq!(aired.len(), 147);
        for (k, (frame, prob)) in aired[..100].iter().enumerate() {
            assert_eq!(frame[0], 700, "прогрев: воздух — выход RNNoise");
            assert!((prob - k as f32 / 1000.0).abs() < 1e-6);
        }
        // Смеси: вес DFN растёт 1/4, 1/2, 3/4 против накопленных входов 100–102.
        for (step, share) in [0.25f32, 0.5, 0.75].iter().enumerate() {
            let (frame, prob) = &aired[100 + step];
            let expected = pcm_i16(700.0 * (1.0 - share) + (100 + step) as f32 * share);
            assert_eq!(frame[0], expected, "смесь {step}: вес DFN {share}");
            assert!((prob - (100 + step) as f32 / 1000.0).abs() < 1e-6, "вероятность входа {}", 100 + step);
        }
        // DFN: выход FakeStage — отложенный вход, маркеры идут по порядку, каждый один раз.
        for (slot, (frame, prob)) in aired[103..].iter().enumerate() {
            let input_index = 103 + slot;
            assert_eq!(frame[0], input_index as i16, "слот {slot}");
            assert!((prob - input_index as f32 / 1000.0).abs() < 1e-6);
        }
    }

    #[test]
    fn gate_probability_lags_three_frames_in_dfn() {
        // Гейт получает вероятность того кадра, которому соответствует выход DFN.
        let mut machine = DfnFilter::new(FakeStage::new);
        machine.set_requested(true);
        let aired = run(&mut machine, 140, true);
        for (slot, (_, prob)) in aired[103..].iter().enumerate() {
            let input_index = 103 + slot;
            assert!(
                (prob - input_index as f32 / 1000.0).abs() < 1e-6,
                "слот {slot}: prob {} против входа {}", prob * 1000.0, input_index
            );
        }
    }

    #[test]
    fn turning_off_during_creating_and_warmup_keeps_the_stream() {
        let mut machine = DfnFilter::new(FakeStage::new);
        machine.set_requested(true);
        let mut aired = run(&mut machine, 50, true); // создание модели → часть прогрева
        assert!(machine.is_active());
        machine.set_requested(false); // выключение при прогреве — сразу
        // Второй отрезок — вручную: `run` считает k с нуля, а поток должен продолжиться
        // (кадры 50–99 со своими вероятностями), чтобы проверить «по кадру на вход».
        let rn: Vec<i16> = vec![700; FRAME];
        for k in 50..100 {
            aired.extend(machine.process(&marker_frame(k), &rn, k as f32 / 1000.0, true));
        }
        assert!(!machine.is_active(), "нить остановлена");
        // Эфир не менялся: по кадру на вход, выход RNNoise со своей вероятностью.
        assert_eq!(aired.len(), 100);
        for (k, (frame, prob)) in aired.iter().enumerate() {
            assert_eq!(frame[0], 700);
            assert!((prob - k as f32 / 1000.0).abs() < 1e-6);
        }
    }

    #[test]
    fn turning_off_from_dfn_mixes_back_and_flushes_rnnoise() {
        let mut machine = DfnFilter::new(FakeStage::new);
        machine.set_requested(true);
        let mut aired = run(&mut machine, 120, true); // DFN установился (117 кадров эфира)
        assert_eq!(aired.len(), 117);
        machine.set_requested(false);
        let rn: Vec<i16> = vec![700; FRAME];
        // Команда вступает в силу после DFN: кадр 120 ещё уходит чистым DFN (выход входа 117).
        aired.extend(machine.process(&marker_frame(120), &rn, 0.120, true));
        aired.extend(machine.process(&marker_frame(121), &rn, 0.121, true));
        aired.extend(machine.process(&marker_frame(122), &rn, 0.122, true));
        let flushed = machine.process(&marker_frame(123), &rn, 0.123, true);
        // Обратные смеси: вес DFN падает 3/4, 1/2, 1/4 против накопленных входов 118–120.
        let expected_mix = |input: f32, share: f32| pcm_i16(700.0 * (1.0 - share) + input * share);
        assert_eq!(aired[117].0[0], 117, "последний чистый DFN — выход входа 117");
        assert_eq!(aired[118].0[0], expected_mix(118.0, 0.75));
        assert_eq!(aired[119].0[0], expected_mix(119.0, 0.5));
        // Последний вызов перехода: смесь 1/4 и три накопленных выхода RNNoise подряд.
        assert_eq!(flushed.len(), 4, "смесь и накопленные RNNoise — в одном кадре обработки");
        assert_eq!(flushed[0].0[0], expected_mix(120.0, 0.25));
        for (step, (frame, prob)) in flushed[1..].iter().enumerate() {
            assert_eq!(frame[0], 700, "накопленный RNNoise {step}");
            assert!((prob - (121 + step) as f32 / 1000.0).abs() < 1e-6);
        }
        assert!(!machine.is_active(), "нить завершена");
        // Дальше — обычный путь: по кадру на вход.
        let after = run(&mut machine, 3, true);
        assert_eq!(after.len(), 3);
        assert!(after.iter().all(|(frame, _)| frame[0] == 700));
    }

    #[test]
    fn dfn_is_effective_only_with_noise_suppression_on() {
        // Эффективный фильтр — DFN только при обоих включённых тумблерах (спека A9, раздел 4).
        let mut machine = DfnFilter::new(FakeStage::new);
        machine.set_requested(true);
        let aired = run(&mut machine, 5, false);
        assert!(!machine.is_active(), "без «Шумоподавления» нить не создаётся");
        assert_eq!(aired.len(), 5, "эфир — как без улучшенного шумоподавления");
        let _ = run(&mut machine, 1, true);
        assert!(machine.is_active(), "«Шумоподавление» включили — нить создаётся");
        let _ = run(&mut machine, 130, true); // до состояния DFN
        let aired = run(&mut machine, 6, false); // «Шумоподавление» выключили при живом DFN
        assert!(!machine.is_active(), "обратный переход завершён, нить остановлена");
        assert_eq!(aired.len(), 9, "три смеси и накопленные RNNoise, затем обычный путь");
    }

    #[test]
    fn device_switch_in_dfn_does_not_break_the_machine() {
        // Смена микрофона при живом DFN: нить продолжается, машина жива, эфир
        // продолжается без паник — история после сброса дозаполняется кадрами подачи
        // (спека A9, раздел 4: «нить продолжает работу, состояние сходится за секунду»).
        let mut machine = DfnFilter::new(FakeStage::new);
        machine.set_requested(true);
        let _ = run(&mut machine, 130, true); // до состояния DFN
        machine.on_device_switch();
        let aired = run(&mut machine, 20, true);
        assert!(machine.is_active(), "нить после смены устройства жива");
        assert_eq!(aired.len(), 20, "по кадру на вход, без паник и пропусков");
        // Режим On отдаёт чистый выход DFN, поэтому маркеры — не 700 (RNNoise), а входы
        // FakeStage. Первые три слота — отложенные выходы подач прежнего устройства,
        // застрявшие в нити на момент сброса истории (подачи 127–129): нить продолжается,
        // а не начинается с нуля. Дальше — выходы текущей подачи с обычным отставанием
        // в три кадра (маркеры 0–16) строго по порядку: история не рассинхронизирует эфир.
        for (slot, marker) in [127i16, 128, 129].iter().enumerate() {
            assert_eq!(aired[slot].0[0], *marker, "слот {slot}: хвост прежней подачи");
        }
        for (slot, (frame, _)) in aired[3..].iter().enumerate() {
            assert_eq!(frame[0], slot as i16, "слот {}: подача текущего устройства", slot + 3);
        }
        // Вероятности: у хвоста прежней подачи — пара текущей подачи (история пуста),
        // дальше — по порядку с тем же отставанием: гейт сходится за те же три кадра.
        assert!(aired[0].1.abs() < 1e-6, "первый слот: пара текущей подачи, не прежней");
        for (slot, (_, prob)) in aired[1..].iter().enumerate() {
            let expected = slot as f32 / 1000.0;
            assert!(
                (prob - expected).abs() < 1e-6,
                "слот {}: prob {} против {}", slot + 1, prob * 1000.0, expected * 1000.0
            );
        }
    }

    /// Подмена-поломка: нить отвечает ошибкой на первый же забор выхода.
    struct BrokenStage;

    impl EnhancedStage for BrokenStage {
        fn poll(&mut self) -> StagePoll {
            StagePoll::Ready
        }

        fn feed(&mut self, _frame: &[i16; FRAME]) {}

        fn take(&mut self) -> StageReply {
            StageReply::Failed("модель сломалась".to_string())
        }

        fn shutdown(self: Box<Self>) {}
    }

    #[test]
    fn thread_failure_returns_to_rnnoise() {
        let mut machine = DfnFilter::new(|| Box::new(BrokenStage));
        machine.set_requested(true);
        let rn: Vec<i16> = vec![700; FRAME];
        let mut aired = Vec::new();
        for k in 0..110 {
            aired.extend(machine.process(&marker_frame(k), &rn, k as f32 / 1000.0, true));
            if machine.take_failure().is_some() {
                break;
            }
        }
        assert!(machine.take_failure().is_none(), "ошибка забирается один раз");
        assert!(!machine.is_active(), "нить остановлена");
        assert_eq!(aired.last().map(|(frame, _)| frame[0]), Some(700), "кадр ошибки ушёл как RNNoise");
        // Тумблер считается выключенным: нить не создаётся заново.
        let aired = run(&mut machine, 5, true);
        assert!(!machine.is_active());
        assert_eq!(aired.len(), 5);
        assert!(aired.iter().all(|(frame, _)| frame[0] == 700));
    }
}
