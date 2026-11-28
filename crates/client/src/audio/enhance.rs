//! Улучшенное шумоподавление (спека A9): `DeepFilterNet` 3 в собственной нити тракта.
//!
//! Модель нельзя переносить между потоками (не `Send`), а тракт живёт в tokio-задаче —
//! DFN работает в своей нити, в ней нет ничего, кроме модели. Нить резидентная
//! (тёплый старт, OPEN_WORK, OW-9): создаётся со стартом тракта и прогревается до
//! готовности, включение тумблера не ждёт постройки модели, выключение паркует нить
//! до следующего включения, отказ выбрасывает её. Остановка тракта роняет нить вместе
//! с машиной — память модели освобождается. Тракт подаёт кадры за интерфейс
//! `EnhancedStage`, машина состояний `DfnFilter` ведёт задержку выхода и переходы
//! без щелчков (спека A9, раздел 4).

// Машина состояний держит инварианты («стадия при создании есть», «мьютекс не отравлен»):
// expect с сообщением — их документация, ложное срабатывание = баг машины.
#![expect(
    clippy::expect_used,
    reason = "инварианты стадий DfnFilter: expect с сообщением — их документация"
)]

use std::collections::VecDeque;
use std::time::Instant;

use df::tract::RuntimeParams;

use crate::audio::enhance::stage::{EnhancedStage, StageFactory, StagePoll, StageReply};
use crate::audio::tract::pcm_i16;

/// Кадр тракта, отсчётов (10 мс при 48 кГц) — размер, которого ждёт модель.
pub const FRAME: usize = 480;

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

/// Фаза машины состояний улучшенного шумоподавления (спека A9, раздел 4). Нить держится
/// отдельно — так фазы меняются без заимствования стадии. Прогрев живёт в самой нити
/// (тихие кадры до готовности), поэтому у машины прогревной фазы нет: готовая нить
/// сразу копит отставание.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    /// Улучшенное шумоподавление неактивно: воздух — как без него. Нить припаркована.
    Off,
    /// Нить создаёт модель; кадры нити не отдаются.
    Creating,
    /// Три кадра не уходят сразу: копятся выходы `RNNoise` для смесей перехода.
    Holding(usize),
    /// Три кадра смеси выходов `RNNoise` и DFN, вес DFN растёт.
    ToDfn(usize),
    /// Воздух — выход DFN.
    On,
    /// Три кадра смеси, вес DFN падает; затем накопленные выходы `RNNoise` подряд.
    ToRn(usize),
}

/// Вес выхода DFN в смеси кадра перехода: линейно по трём кадрам — 1/4, 1/2, 3/4 при
/// включении и 3/4, 1/2, 1/4 при выключении (спека A9, раздел 4).
#[expect(
    clippy::cast_precision_loss,
    reason = "индексы перехода 0…3 и `LAG_FRAMES` в f32 — значения крошечные, точность на них не теряется"
)]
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

/// Машина состояний улучшенного шумоподавления. `RNNoise` в тракте работает всегда: его
/// выход (`rn_out`) уходит в эфир, пока DFN не готов, и входит в смеси переходов; его
/// вероятность речи (`prob`) — детектор гейта A5, в режимах DFN она берётся того кадра,
/// которому соответствует выход DFN, то есть на `LAG_FRAMES` раньше.
pub(crate) struct DfnFilter {
    phase: Phase,
    /// Нить с моделью в работе; `None` — нить припаркована или упала.
    stage: Option<Box<dyn EnhancedStage>>,
    /// Припаркованная нить между включениями: тёплая и готовая, включение поднимает
    /// её без постройки модели. `None` — парковки нет.
    parked: Option<Box<dyn EnhancedStage>>,
    /// Выходы `RNNoise` с вероятностями речи поданных кадров, до `LAG_FRAMES` пар: выход
    /// DFN для кадра N смешивается с `RNNoise` кадра N, гейт берёт вероятность кадра N.
    history: VecDeque<(Vec<i16>, f32)>,
    /// Просьба владельца: галочка «Улучшенное шумоподавление».
    requested: bool,
    /// Момент включения галочки — для замера тёплого старта в журнале.
    requested_at: Option<Instant>,
    /// Чем создать нить после отказа паркующейся: та же рабочая `ThreadStage::spawn`.
    factory: StageFactory,
    /// Ошибка нити, забирается `take_failure`.
    failure: Option<String>,
}

impl DfnFilter {
    /// Нить приходит готовой к старту машины — тракты создают её заранее, чтобы модель
    /// строилась и грела до первого включения тумблера. Фабрика — путь восстановления
    /// после отказа, когда парковки нет.
    pub(crate) fn new(stage: Box<dyn EnhancedStage>, factory: StageFactory) -> Self {
        Self {
            phase: Phase::Off,
            stage: Some(stage),
            parked: None,
            history: VecDeque::new(),
            requested: false,
            requested_at: None,
            factory,
            failure: None,
        }
    }

    /// Галочка «Улучшенное шумоподавление». Включение поднимает припаркованную нить,
    /// выключение паркует её; команды во время перехода вступают в силу после него.
    pub(crate) fn set_requested(&mut self, on: bool) {
        self.requested = on;
        self.requested_at = on.then(Instant::now);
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

    /// Путь ошибки: нить выброшена вместе с парковкой, тумблер считается выключенным,
    /// тракт остаётся на `RNNoise` — эфир не менялся, текущий кадр уходит как обычно
    /// (спека A9, раздел 4).
    fn fail(&mut self, message: String, rn_out: &[i16], prob: f32) -> Vec<(Vec<i16>, f32)> {
        // Сломанная нить и её парковка умирают вместе: память модели освобождает Drop.
        self.stage.take();
        self.parked.take();
        self.history.clear();
        self.phase = Phase::Off;
        self.requested = false;
        self.requested_at = None;
        self.failure = Some(message);
        vec![(rn_out.to_vec(), prob)]
    }

    /// Обрабатывает входной кадр; возвращает кадры для эфира в порядке ухода с
    /// вероятностью речи каждого. Эффективный фильтр — DFN, только если включена галочка
    /// «Улучшенное шумоподавление»; `RNNoise` работает всегда.
    pub(crate) fn process(&mut self, frame: &[i16; FRAME], rn_out: &[i16], prob: f32) -> Vec<(Vec<i16>, f32)> {
        let effective = self.requested;
        // Включение: припаркованная нить переходит в работу, после отказа создаётся новая.
        if effective && matches!(self.phase, Phase::Off) {
            if self.stage.is_none() {
                self.stage = Some(self.parked.take().unwrap_or_else(|| (self.factory)()));
            }
            self.phase = Phase::Creating;
        }
        // Выключение при создании модели — сразу: в эфире ничего не менялось, нить паркуется.
        if !effective && matches!(self.phase, Phase::Creating) {
            if let Some(mut stage) = self.stage.take() {
                stage.reset_output();
                self.parked = Some(stage);
            }
            self.phase = Phase::Off;
        }
        match self.phase {
            Phase::Off | Phase::Creating => self.process_off_or_creating(frame, rn_out, prob),
            Phase::Holding(held) => self.process_holding(held, frame, rn_out, prob),
            Phase::ToDfn(mixed) => self.process_to_dfn(mixed, frame, rn_out, prob),
            Phase::On => self.process_on(effective, frame, rn_out, prob),
            Phase::ToRn(mixed) => self.process_to_rn(mixed, frame, rn_out, prob),
        }
    }

    /// Фазы «выключено» и «создание модели»: воздух — выход `RNNoise`; готовая (прогретая
    /// в нити) модель сразу копит отставание — прогрев живёт в нити, машине он не нужен.
    fn process_off_or_creating(&mut self, _frame: &[i16; FRAME], rn_out: &[i16], prob: f32) -> Vec<(Vec<i16>, f32)> {
        if let Phase::Creating = self.phase {
            let poll = self.stage.as_mut().expect("стадия при создании есть").poll();
            match poll {
                StagePoll::Ready => {
                    self.phase = Phase::Holding(0);
                }
                StagePoll::Building => {}
                StagePoll::Failed(message) => return self.fail(message, rn_out, prob),
            }
        }
        vec![(rn_out.to_vec(), prob)]
    }

    /// Накопление: `LAG_FRAMES` кадров копятся для смесей перехода, в эфир ничего
    /// не уходит (спека A9, раздел 4).
    fn process_holding(
        &mut self,
        held: usize,
        frame: &[i16; FRAME],
        rn_out: &[i16],
        prob: f32,
    ) -> Vec<(Vec<i16>, f32)> {
        self.stage.as_mut().expect("стадия при накоплении есть").feed(frame);
        self.history.push_back((rn_out.to_vec(), prob));
        if held + 1 >= LAG_FRAMES {
            self.phase = Phase::ToDfn(0);
        } else {
            self.phase = Phase::Holding(held + 1);
        }
        Vec::new()
    }

    /// Переход на DFN: `LAG_FRAMES` кадров смешиваются с накопленными выходами `RNNoise`,
    /// вес DFN растёт (спека A9, раздел 4).
    fn process_to_dfn(
        &mut self,
        mixed: usize,
        frame: &[i16; FRAME],
        rn_out: &[i16],
        prob: f32,
    ) -> Vec<(Vec<i16>, f32)> {
        let stage = self.stage.as_mut().expect("стадия при переходе на DFN есть");
        stage.feed(frame);
        match stage.take() {
            StageReply::Frame(enhanced) => {
                // История может быть пустой после смены устройства: нить продолжает работу,
                // её состояние сходится за секунду (спека A9, раздел 4) — недостающую пару
                // заменяет пара текущей подачи.
                let (rn_old, prob_old) = self.history.pop_front().unwrap_or_else(|| (rn_out.to_vec(), prob));
                self.history.push_back((rn_out.to_vec(), prob));
                if mixed + 1 >= LAG_FRAMES {
                    self.phase = Phase::On;
                    // Замер тёплого старта (OPEN_WORK, OW-9): от клика тумблера до воздуха DFN.
                    if let Some(started) = self.requested_at.take() {
                        log::debug!(
                            "улучшенное шумоподавление включилось за {} мс",
                            started.elapsed().as_millis()
                        );
                    }
                } else {
                    self.phase = Phase::ToDfn(mixed + 1);
                }
                vec![(mix(&rn_old, &enhanced, dfn_weight(mixed, true)), prob_old)]
            }
            StageReply::Failed(message) => self.fail(message, rn_out, prob),
        }
    }

    /// DFN на воздухе: выход DFN уходит чистым; выключенный тумблер вступает в силу
    /// после этого кадра (спека A9, раздел 4).
    fn process_on(&mut self, effective: bool, frame: &[i16; FRAME], rn_out: &[i16], prob: f32) -> Vec<(Vec<i16>, f32)> {
        let stage = self.stage.as_mut().expect("стадия в DFN есть");
        stage.feed(frame);
        match stage.take() {
            StageReply::Frame(enhanced) => {
                // RNNoise-кадр выбрасывается: в эфир уходит чистый выход DFN.
                // История может быть пустой после смены устройства: нить продолжает работу,
                // её состояние сходится за секунду (спека A9, раздел 4) — недостающую пару
                // заменяет пара текущей подачи.
                let (_rn_old, prob_old) = self.history.pop_front().unwrap_or_else(|| (rn_out.to_vec(), prob));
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

    /// Переход на `RNNoise`: `LAG_FRAMES` кадров смеси с падающим весом DFN, затем
    /// накопленные выходы `RNNoise` подряд; нить паркуется до следующего включения
    /// (спека A9, раздел 4).
    fn process_to_rn(&mut self, mixed: usize, frame: &[i16; FRAME], rn_out: &[i16], prob: f32) -> Vec<(Vec<i16>, f32)> {
        let stage = self.stage.as_mut().expect("стадия при переходе на RNNoise есть");
        stage.feed(frame);
        match stage.take() {
            StageReply::Frame(enhanced) => {
                // История может быть пустой после смены устройства: нить продолжает работу,
                // её состояние сходится за секунду (спека A9, раздел 4) — недостающую пару
                // заменяет пара текущей подачи.
                let (rn_old, prob_old) = self.history.pop_front().unwrap_or_else(|| (rn_out.to_vec(), prob));
                self.history.push_back((rn_out.to_vec(), prob));
                let mut aired = vec![(mix(&rn_old, &enhanced, dfn_weight(mixed, false)), prob_old)];
                if mixed + 1 >= LAG_FRAMES {
                    // Нить паркуется: после трёх смешанных накопленные выходы RNNoise
                    // уходят подряд (спека A9, раздел 4). Хвост смешения сбрасывается,
                    // чтобы повторное включение начинало с выходов новой подачи.
                    let mut stage = self.stage.take().expect("стадия при переходе на RNNoise есть");
                    stage.reset_output();
                    self.parked = Some(stage);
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

/// Метод только для тестов (обычная сборка его не использует).
#[cfg(test)]
impl DfnFilter {
    /// Нить живёт (улучшенное шумоподавление активно).
    pub(crate) fn is_active(&self) -> bool {
        self.stage.is_some()
    }
}

pub mod engine;
pub(crate) mod stage;

#[cfg(test)]
mod tests;
