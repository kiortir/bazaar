//! Тесты улучшенного шумоподавления: уставка A9, машина состояний `DfnFilter`,
//! проводка кадров и конверсии PCM.

// Синтетические отсчёты: маркеры и индексы тестов приводятся к PCM-масштабу по замыслу.
#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    reason = "синтетические отсчёты тестов: маркеры-индексы приводятся к PCM-масштабу по замыслу, значения заведомо в диапазоне"
)]

use super::engine::DfEngine;
use super::stage::{FakeStage, ThreadStage};

use std::time::{Duration, Instant};

use super::*;

#[test]
#[expect(clippy::float_cmp, reason = "проверяем заданные константы пресета")]
fn preset_is_two_stages_up_to_30_db() {
    // Уставка A9: (−10, 30, 30), потолок ослабления 100 = «нет», пост-фильтр выключен.
    let params = a9_runtime_params();
    assert_eq!(params.min_db_thresh, -10.0);
    assert_eq!(params.max_db_erb_thresh, 30.0);
    assert_eq!(
        params.max_db_df_thresh, 30.0,
        "порог второй ступени приравнен к первому"
    );
    assert_eq!(params.atten_lim_db, 100.0, "потолка ослабления быть не должно");
    assert!(!params.post_filter, "пост-фильтр выключен");
}

#[test]
#[expect(clippy::float_cmp, reason = "нулевой отсчёт должен остаться нулём")]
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
fn warmed_thread_stage_answers_frame_per_frame_right_after_ready() {
    use std::thread::sleep;
    let mut stage = ThreadStage::spawn();
    // Модель создаётся и прогревается тихими кадрами в нити: poll показывает «Building»,
    // затем «Ready» — «Ready» означает «построена и прогрета» (тёплый старт, OW-9).
    let started = Instant::now();
    let mut polls = 0;
    while matches!(stage.poll(), StagePoll::Building) {
        polls += 1;
        assert!(polls < 2000, "модель не создалась за {polls} опросов");
        sleep(Duration::from_millis(10));
    }
    log::debug!("нить готова за {} мс", started.elapsed().as_millis());
    // Три подачи — три выхода сразу, без прогревных выбросов: нить отдаёт каждый выход.
    // Содержимое проверяет живая приёмка — модель маскирует синтетические маркеры.
    let frame = [16_000i16; FRAME];
    for _ in 0..3 {
        stage.feed(&frame);
    }
    for _ in 0..3 {
        match stage.take() {
            StageReply::Frame(_) => {}
            StageReply::Failed(message) => panic!("нить сообщила об ошибке: {message}"),
        }
    }
    // Парковочный сброс: невостребованных выходов после этого нет — повторное
    // включение начинается с выходов новой подачи.
    stage.reset_output();
}

/// Кадр с маркером-номером: первый отсчёт равен k, остальные — фону 500.
fn marker_frame(k: i32) -> [i16; FRAME] {
    let mut frame = [500i16; FRAME];
    frame[0] = k as i16;
    frame
}

/// Прогоняет кадры 0..n: выход `RNNoise` всегда [700; 480], вероятность речи — k/1000.
fn run(machine: &mut DfnFilter, n: usize) -> Vec<(Vec<i16>, f32)> {
    let mut aired = Vec::new();
    let rn: Vec<i16> = vec![700; FRAME];
    for k in 0..n {
        aired.extend(machine.process(&marker_frame(k as i32), &rn, k as f32 / 1000.0));
    }
    aired
}

#[test]
fn air_is_ordered_and_each_frame_once() {
    let mut machine = DfnFilter::new(FakeStage::new(), FakeStage::new);
    machine.set_requested(true);
    let aired = run(&mut machine, 150);
    // 150 входов → 147 кадров эфира: готовая нить не прогревается на эфире — кадр
    // готовности, 3 накопления (молчание), 3 смеси, дальше чистый DFN; хвост из трёх
    // выходов ещё в полёте (отставание 3 кадра).
    assert_eq!(aired.len(), 147);
    let (frame, prob) = &aired[0];
    assert_eq!(frame[0], 700, "кадр готовности: воздух — выход RNNoise");
    assert!((prob - 0.0).abs() < 1e-6);
    // Смеси: вес DFN растёт 1/4, 1/2, 3/4 против накопленных входов 1–3.
    for (step, share) in [0.25f32, 0.5, 0.75].iter().enumerate() {
        let (frame, prob) = &aired[1 + step];
        let expected = pcm_i16(700.0 * (1.0 - share) + (1 + step) as f32 * share);
        assert_eq!(frame[0], expected, "смесь {step}: вес DFN {share}");
        assert!(
            (prob - (1 + step) as f32 / 1000.0).abs() < 1e-6,
            "вероятность входа {}",
            1 + step
        );
    }
    // DFN: выход FakeStage — отложенный вход, маркеры идут по порядку, каждый один раз.
    for (slot, (frame, prob)) in aired[4..].iter().enumerate() {
        let input_index = 4 + slot;
        assert_eq!(frame[0], input_index as i16, "слот {slot}");
        assert!((prob - input_index as f32 / 1000.0).abs() < 1e-6);
    }
}

#[test]
fn gate_probability_lags_three_frames_in_dfn() {
    // Гейт получает вероятность того кадра, которому соответствует выход DFN.
    let mut machine = DfnFilter::new(FakeStage::new(), FakeStage::new);
    machine.set_requested(true);
    let aired = run(&mut machine, 140);
    for (slot, (_, prob)) in aired[4..].iter().enumerate() {
        let input_index = 4 + slot;
        assert!(
            (prob - input_index as f32 / 1000.0).abs() < 1e-6,
            "слот {slot}: prob {} против входа {}",
            prob * 1000.0,
            input_index
        );
    }
}

#[test]
fn turning_off_during_creating_parks_the_stage() {
    // Выключение, пока нить ещё строит модель: эфир — по кадру RNNoise на вход,
    // нить паркуется и переиспользуется при повторном включении.
    let mut machine = DfnFilter::new(FakeStage::with_building_polls(2), FakeStage::new);
    machine.set_requested(true);
    let mut aired = run(&mut machine, 1); // опрос №1: модель ещё строится
    assert!(machine.is_active(), "нить в работе");
    machine.set_requested(false);
    aired.extend(run(&mut machine, 1)); // парковка: эфир не менялся
    assert!(!machine.is_active(), "нить припаркована");
    machine.set_requested(true);
    aired.extend(run(&mut machine, 1)); // опрос №2: модель ещё строится, нить уже из парковки
    aired.extend(run(&mut machine, 10)); // опрос №3: готова — накопление, смеси, DFN
    // Эфир: три кадра RNNoise (стройка, парковка, стройка из парковки), кадр готовности —
    // тоже RNNoise, затем накопление (молчание в трёх вызовах), смеси и чистый DFN —
    // без прогревного отрезка: модель прогрелась в нити ещё при старте тракта.
    assert_eq!(aired.len(), 10, "4 RNNoise + 3 смеси + 3 чистых DFN");
    assert!(aired[..4].iter().all(|(frame, prob)| frame[0] == 700 && *prob < 1e-6));
    for (step, share) in [0.25f32, 0.5, 0.75].iter().enumerate() {
        let expected = pcm_i16(700.0 * (1.0 - share) + (1 + step) as f32 * share);
        assert_eq!(aired[4 + step].0[0], expected, "смесь {step} после парковки");
    }
    assert_eq!(aired[7].0[0], 4, "чистый DFN сразу после смесей");
}

#[test]
fn turning_off_from_dfn_mixes_back_and_flushes_rnnoise() {
    let mut machine = DfnFilter::new(FakeStage::new(), FakeStage::new);
    machine.set_requested(true);
    let mut aired = run(&mut machine, 120); // DFN установился (117 кадров эфира)
    assert_eq!(aired.len(), 117);
    machine.set_requested(false);
    let rn: Vec<i16> = vec![700; FRAME];
    // Команда вступает в силу после DFN: кадр 120 ещё уходит чистым DFN (выход входа 117).
    aired.extend(machine.process(&marker_frame(120), &rn, 0.120));
    aired.extend(machine.process(&marker_frame(121), &rn, 0.121));
    aired.extend(machine.process(&marker_frame(122), &rn, 0.122));
    let flushed = machine.process(&marker_frame(123), &rn, 0.123);
    // Обратные смеси: вес DFN падает 3/4, 1/2, 1/4 против накопленных входов 118–120.
    let expected_mix = |input: f32, share: f32| pcm_i16(700.0 * (1.0 - share) + input * share);
    assert_eq!(aired[117].0[0], 117, "последний чистый DFN — выход входа 117");
    assert_eq!(aired[118].0[0], expected_mix(118.0, 0.75));
    assert_eq!(aired[119].0[0], expected_mix(119.0, 0.5));
    // Последний вызов перехода: смесь 1/4 и три накопленных выхода RNNoise подряд.
    assert_eq!(
        flushed.len(),
        4,
        "смесь и накопленные RNNoise — в одном кадре обработки"
    );
    assert_eq!(flushed[0].0[0], expected_mix(120.0, 0.25));
    for (step, (frame, prob)) in flushed[1..].iter().enumerate() {
        assert_eq!(frame[0], 700, "накопленный RNNoise {step}");
        assert!((prob - (121 + step) as f32 / 1000.0).abs() < 1e-6);
    }
    assert!(!machine.is_active(), "нить припаркована");
    // Повторное включение: парковка без постройки и прогрева — накопление, смеси, DFN
    // за 8 кадров; хвост смешения сброшен, выходы — новой подачи.
    machine.set_requested(true);
    let again = run(&mut machine, 8);
    assert_eq!(again.len(), 5, "кадр готовности, 3 смеси и 1 чистый DFN");
    assert_eq!(again[0].0[0], 700, "кадр готовности — RNNoise");
    for (step, share) in [0.25f32, 0.5, 0.75].iter().enumerate() {
        let expected = pcm_i16(700.0 * (1.0 - share) + (1 + step) as f32 * share);
        assert_eq!(again[1 + step].0[0], expected, "смесь {step} после парковки");
    }
    assert_eq!(again[4].0[0], 4, "чистый DFN новой подачи — маркер новой нумерации");
    assert!(machine.is_active(), "нить снова в работе");
}

#[test]
fn device_switch_in_dfn_does_not_break_the_machine() {
    // Смена микрофона при живом DFN: нить продолжается, машина жива, эфир
    // продолжается без паник — история после сброса дозаполняется кадрами подачи
    // (спека A9, раздел 4: «нить продолжает работу, состояние сходится за секунду»).
    let mut machine = DfnFilter::new(FakeStage::new(), FakeStage::new);
    machine.set_requested(true);
    let _ = run(&mut machine, 130); // до состояния DFN
    machine.on_device_switch();
    let aired = run(&mut machine, 20);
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
            "слот {}: prob {} против {}",
            slot + 1,
            prob * 1000.0,
            expected * 1000.0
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

    fn reset_output(&mut self) {}
}

#[test]
fn thread_failure_returns_to_rnnoise() {
    let mut machine = DfnFilter::new(Box::new(BrokenStage), || Box::new(BrokenStage));
    machine.set_requested(true);
    let rn: Vec<i16> = vec![700; FRAME];
    let mut aired = Vec::new();
    for k in 0..110 {
        aired.extend(machine.process(&marker_frame(k), &rn, k as f32 / 1000.0));
        if machine.take_failure().is_some() {
            break;
        }
    }
    assert!(machine.take_failure().is_none(), "ошибка забирается один раз");
    assert!(!machine.is_active(), "нить остановлена");
    assert_eq!(
        aired.last().map(|(frame, _)| frame[0]),
        Some(700),
        "кадр ошибки ушёл как RNNoise"
    );
    // Тумблер считается выключенным: нить не создаётся заново.
    let aired = run(&mut machine, 5);
    assert!(!machine.is_active());
    assert_eq!(aired.len(), 5);
    assert!(aired.iter().all(|(frame, _)| frame[0] == 700));
}

#[test]
fn failure_recreation_uses_the_factory() {
    // Отказ выбрасывает и нить, и её парковку; новое включение после отказа
    // восстанавливает нить фабрикой — и та работает как обычная.
    let rn: Vec<i16> = vec![700; FRAME];
    let mut machine = DfnFilter::new(Box::new(BrokenStage), FakeStage::new);
    machine.set_requested(true);
    for k in 0..110 {
        let _ = machine.process(&marker_frame(k), &rn, k as f32 / 1000.0);
        if machine.take_failure().is_some() {
            break;
        }
    }
    assert!(!machine.is_active(), "сломанная нить выброшена");
    machine.set_requested(true);
    let aired = run(&mut machine, 12);
    // Фабричная нить — готовая FakeStage: кадр готовности, накопление, смеси, DFN.
    assert_eq!(aired.len(), 9, "1 RNNoise + 3 смеси + 5 чистых DFN");
    assert_eq!(aired[0].0[0], 700, "кадр готовности — RNNoise");
    assert_eq!(aired[4].0[0], 4, "чистый DFN фабричной нити после смесей и накопления");
    assert!(machine.is_active(), "восстановленная нить жива");
}
