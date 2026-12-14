//! Тесты сессии: проводка событий, участники, устройства, подписки, запись.
use std::{collections::HashSet, path::Path};

use livekit::prelude::{DisconnectReason, TrackSource};

use super::devices::{DevicesReport, devices_event};
use super::mic_worker::{MicJob, MicOutcome, supervise, tract_failed};
use super::microphone::{MicAction, drain_level, level_tap_follows, mic_action, microphone_publish_options};
use super::participants::{
    codec_name, participants_diff, participants_list, set_microphone_state, set_screen_state, upsert_row,
};
use super::reconcile::{ParticipantSnapshot, reconcile};
use super::recording::{interruption_is_current, interruption_notice, recording_stopped_notice};
use super::run::{End, disconnected_end};
use super::screens::{frames_stalled, subscription_signal_allowed};
use super::*;
use crate::api::ApiError;
use crate::audio::devices::LevelMeter;
use kiotalk_core::recording::manifest::InterruptReason;

fn row(identity: &str, name: &str) -> ParticipantRow {
    ParticipantRow {
        identity: identity.to_string(),
        name: name.to_string(),
        is_self: false,
        speaking: false,
        microphone_on: false,
        screen_on: false,
        screen_codec: String::new(),
    }
}

fn device(id: &str, name: &str) -> Device {
    Device {
        id: id.to_string(),
        name: name.to_string(),
    }
}

fn snapshot(
    identity: &str,
    name: &str,
    microphone_on: bool,
    screen_on: bool,
    screen_codec: Option<&str>,
) -> ParticipantSnapshot {
    ParticipantSnapshot {
        identity: identity.to_string(),
        name: name.to_string(),
        microphone_on,
        screen_on,
        screen_codec: screen_codec.map(str::to_string),
    }
}

#[test]
fn join_errors_name_their_texts_and_retryability() {
    assert_eq!(JoinError::Unavailable.text(), "Сервер недоступен");
    assert!(JoinError::Unavailable.retryable());
    assert_eq!(
        JoinError::Forbidden.text(),
        "Доступа к этому серверу нет",
        "текст потери доступа — тот же, что у 403 на любом запросе сервера"
    );
    assert!(!JoinError::Forbidden.retryable(), "права нет — повторять нечего");
    assert_eq!(
        JoinError::Handshake("тик".into()).text(),
        "Не удалось войти в комнату: тик"
    );
    assert!(JoinError::Handshake("тик".into()).retryable());
    // Текст 401 у окна не показывается: сессия кончилась — принудительный выход (Р16).
    assert_eq!(JoinError::Unauthorized.text(), "Сессия закончилась. Войдите ещё раз.");
    assert!(!JoinError::Unauthorized.retryable(), "сессии нет — повторять нечего");
}

#[test]
fn api_errors_map_to_join_errors() {
    // Права на связь нет (состав, 403) или сервера и комнаты нет (404) — потеря доступа.
    assert_eq!(JoinError::from_api(ApiError::Forbidden), JoinError::Forbidden);
    assert_eq!(JoinError::from_api(ApiError::Unavailable), JoinError::Unavailable);
    assert_eq!(
        JoinError::from_api(ApiError::BadResponse),
        JoinError::Handshake("сервис вернул нечитаемый ответ".into())
    );
    // 401 у токена связи: сессия учётной записи кончилась — принудительный выход (Р16),
    // а не отказ входа «не удалось войти» под кнопкой.
    assert_eq!(JoinError::from_api(ApiError::Unauthorized), JoinError::Unauthorized);
}

#[test]
fn self_comes_first_and_others_are_sorted_by_name() {
    let remotes = vec![row("b", "Вера"), row("a", "Анна"), row("c", "Борис")];
    let rows = participants_list("me", "Я", true, &HashSet::new(), &remotes);
    let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(names, ["Я", "Анна", "Борис", "Вера"]);
    assert!(rows[0].is_self && rows[0].microphone_on);
    assert!(rows[1..].iter().all(|row| !row.is_self && !row.microphone_on));
}

#[test]
fn speaking_marks_only_listed_identities() {
    let remotes = vec![row("a", "Анна"), row("b", "Борис")];
    let speaking: HashSet<String> = ["me".to_string(), "b".to_string()].into_iter().collect();
    let rows = participants_list("me", "Я", false, &speaking, &remotes);
    assert_eq!(
        rows.iter().map(|row| row.speaking).collect::<Vec<_>>(),
        [true, false, true]
    );
}

#[test]
fn upsert_adds_new_and_renames_known_participant() {
    let mut rows = Vec::new();
    upsert_row(&mut rows, "a", "Анна");
    upsert_row(&mut rows, "a", "Анна Петрова");
    upsert_row(&mut rows, "b", "Борис");
    let names: Vec<(&str, &str)> = rows
        .iter()
        .map(|row| (row.identity.as_str(), row.name.as_str()))
        .collect();
    assert_eq!(names, [("a", "Анна Петрова"), ("b", "Борис")]);
}

#[test]
fn дифф_первая_отправка_возвращает_список() {
    // last: None → Some(next.clone())
    let next = vec![row("a", "Анна")];
    assert_eq!(participants_diff(None, &next), Some(next.clone()));
}

#[test]
fn дифф_без_изменений_возвращает_none() {
    // last == next (состав и порядок) → None
    let list = vec![row("a", "Анна"), row("b", "Борис")];
    assert_eq!(participants_diff(Some(&list), &list), None);
}

#[test]
fn дифф_при_изменении_возвращает_новый_список() {
    // изменился microphone_on одной строки → Some
    let last = vec![row("a", "Анна")];
    let mut next = vec![row("a", "Анна")];
    next[0].microphone_on = true;
    assert_eq!(participants_diff(Some(&last), &next), Some(next));
}

#[test]
fn дифф_чувствителен_к_порядку() {
    // те же элементы в другом порядке → Some
    let last = vec![row("a", "Анна"), row("b", "Борис")];
    let next = vec![row("b", "Борис"), row("a", "Анна")];
    assert_eq!(participants_diff(Some(&last), &next), Some(next));
}

#[test]
fn microphone_state_follows_only_microphone_publications() {
    let mut rows = vec![row("a", "Анна")];
    set_microphone_state(&mut rows, "a", TrackSource::Screenshare, true);
    assert!(!rows[0].microphone_on);
    set_microphone_state(&mut rows, "a", TrackSource::Microphone, true);
    assert!(rows[0].microphone_on);
    set_microphone_state(&mut rows, "a", TrackSource::Microphone, false);
    assert!(!rows[0].microphone_on);
}

#[test]
fn microphone_publish_options_match_the_specification() {
    let options = microphone_publish_options();
    assert_eq!(options.source, TrackSource::Microphone);
    assert!(
        !options.dtx,
        "DTX выключен: фраза после паузы кодируется с самого начала"
    );
    let encoding = options.audio_encoding.expect("битрейт задан явно");
    assert_eq!(
        encoding.max_bitrate, 64_000,
        "потолок 64 кбит/с — запас на шум микрофона"
    );
}

#[test]
fn screen_state_names_the_codec_and_clears_with_the_publication() {
    let mut rows = vec![row("a", "Анна")];
    set_screen_state(&mut rows, "a", Some("VP9"));
    assert!(rows[0].screen_on);
    assert_eq!(rows[0].screen_codec, "VP9");
    set_screen_state(&mut rows, "a", None);
    assert!(!rows[0].screen_on);
    assert_eq!(rows[0].screen_codec, "");
    // Неизвестному участнику состояние не заводится.
    set_screen_state(&mut rows, "b", Some("VP8"));
    assert_eq!(rows.len(), 1);
}

#[test]
fn codec_name_is_cut_from_the_mime_type() {
    assert_eq!(codec_name("video/VP8"), "VP8");
    assert_eq!(codec_name("video/rtx"), "rtx");
    assert_eq!(codec_name("VP8"), "VP8");
}

#[test]
fn reconcile_удаляет_отсутствующих_и_возвращает_identity() {
    // rows: [a, b, c], present: [a, c] → rows: [a, c], вернулось ["b"]
    let mut rows = vec![row("a", "Анна"), row("b", "Борис"), row("c", "Вера")];
    let present = vec![
        snapshot("a", "Анна", false, false, None),
        snapshot("c", "Вера", false, false, None),
    ];
    let gone = reconcile(&mut rows, &present);
    assert_eq!(
        rows.iter().map(|row| row.identity.as_str()).collect::<Vec<_>>(),
        ["a", "c"]
    );
    assert_eq!(gone, ["b"]);
}

#[test]
fn reconcile_добавляет_новых_с_состояниями_снапшота() {
    // present: [{identity:"x", name:"Кси", microphone_on:true, screen_on:true, screen_codec:Some("vp8")}]
    // → строка x: microphone_on=true, screen_on=true, screen_codec=Some("vp8"), is_self=false, speaking=false
    let mut rows = Vec::new();
    let present = vec![snapshot("x", "Кси", true, true, Some("vp8"))];
    let gone = reconcile(&mut rows, &present);
    assert_eq!(gone, [] as [String; 0]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].identity, "x");
    assert_eq!(rows[0].name, "Кси");
    assert!(rows[0].microphone_on);
    assert!(rows[0].screen_on);
    assert_eq!(rows[0].screen_codec, "vp8");
    assert!(!rows[0].is_self && !rows[0].speaking);
}

#[test]
fn reconcile_обновляет_имя_и_состояния_существующих() {
    // row b: name "Борис", mic=false; snapshot b: name "Борис Ю.", mic=true, screen_on=false → row обновлена
    let mut rows = vec![row("b", "Борис")];
    let present = vec![snapshot("b", "Борис Ю.", true, false, None)];
    let gone = reconcile(&mut rows, &present);
    assert_eq!(gone, [] as [String; 0]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].identity, "b");
    assert_eq!(rows[0].name, "Борис Ю.");
    assert!(rows[0].microphone_on);
    assert!(!rows[0].screen_on);
    assert_eq!(rows[0].screen_codec, "");
}

#[test]
fn reconcile_не_трогает_speaking_и_порядок() {
    // rows: [a(speaking=true), b]; present: [a, b] → порядок [a, b], a.speaking=true
    let mut rows = vec![row("a", "Анна"), row("b", "Борис")];
    rows[0].speaking = true;
    let present = vec![
        snapshot("a", "Анна", false, false, None),
        snapshot("b", "Борис", false, false, None),
    ];
    let gone = reconcile(&mut rows, &present);
    assert_eq!(gone, [] as [String; 0]);
    assert_eq!(
        rows.iter().map(|row| row.identity.as_str()).collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert!(rows[0].speaking);
}

#[test]
fn reconcile_без_изменений_возвращает_пустой_вектор() {
    // rows == present → []
    let mut rows = vec![row("a", "Анна")];
    let present = vec![snapshot("a", "Анна", false, false, None)];
    let gone = reconcile(&mut rows, &present);
    assert_eq!(gone, [] as [String; 0]);
    assert_eq!(rows, [row("a", "Анна")]);
}

#[test]
fn reconcile_пустой_present_удаляет_всех() {
    // rows: [a, b], present: [] → rows: [], вернулось ["a", "b"] в порядке строк
    let mut rows = vec![row("a", "Анна"), row("b", "Борис")];
    let gone = reconcile(&mut rows, &[]);
    assert_eq!(rows, [] as [ParticipantRow; 0]);
    assert_eq!(gone, ["a", "b"]);
}

#[test]
fn subscription_signal_is_sent_at_most_once_per_spacing() {
    let spacing = Duration::from_secs(1);
    assert!(subscription_signal_allowed(None, spacing), "первый сигнал всегда можно");
    assert!(
        !subscription_signal_allowed(Some(Duration::from_millis(200)), spacing),
        "сигнал ушёл мгновение назад: встречный запрос откладывается до тика"
    );
    assert!(
        subscription_signal_allowed(Some(Duration::from_millis(1200)), spacing),
        "с прошлого сигнала достаточно времени"
    );
}

#[test]
fn screen_frames_stall_is_detected_only_while_watching_live() {
    let stall = Duration::from_secs(10);
    assert!(
        !frames_stalled(None, true, stall),
        "кадров не было вовсе: это обычное ожидание первого кадра"
    );
    assert!(
        !frames_stalled(Some(Duration::from_secs(3)), true, stall),
        "кадры идут недавно"
    );
    assert!(
        frames_stalled(Some(Duration::from_secs(11)), true, stall),
        "кадры встали: журнал предупреждает"
    );
    assert!(
        !frames_stalled(Some(Duration::from_secs(11)), false, stall),
        "живой показ не смотрят: сторож молчит"
    );
}

#[test]
fn selected_device_missing_from_list_is_reset_to_default() {
    let lists = (
        vec![device("m1", "Микрофон")],
        vec![device("s1", "Динамики"), device("s2", "Наушники")],
    );
    let UiEvent::Devices { microphone, output, .. } = devices_event(&lists, Some("gone"), Some("s2")) else {
        panic!("ожидался список устройств");
    };
    assert_eq!(microphone, None);
    assert_eq!(output, Some("s2".to_string()));
}

#[test]
fn selection_change_with_same_lists_is_reported() {
    let lists = (vec![device("m1", "Микрофон")], vec![device("s1", "Динамики")]);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut report = DevicesReport::default();

    // Первый отчёт уходит всегда: до него окно ничего не знает.
    report.send_if_changed(&tx, &lists, None, None);
    assert!(rx.try_recv().is_ok(), "первый отчёт уходит");

    // Плановый опрос с тем же результатом молчит: спама событий нет.
    report.send_if_changed(&tx, &lists, None, None);
    assert!(rx.try_recv().is_err(), "без изменений повторного отчёта нет");

    // Смена микрофона при прежнем составе списков доходит до окна: раньше отчёт
    // сравнивался только по составу, и галочка выбранного устройства в поповере
    // не двигалась, а текущий выбор после входа не показывался.
    report.send_if_changed(&tx, &lists, Some("m1"), None);
    assert!(rx.try_recv().is_ok(), "смена микрофона доходит до окна");

    // То же для вывода: переключение де-факто происходит, состав списков не меняется.
    report.send_if_changed(&tx, &lists, Some("m1"), Some("s1"));
    assert!(rx.try_recv().is_ok(), "смена вывода доходит до окна");
}

#[test]
fn late_interruption_of_previous_recording_is_recognised() {
    let current = Path::new("C:/Записи/2026-11-24 12.00 room");
    assert!(interruption_is_current(current, Some(current)), "обрыв идущей записи");
    assert!(
        interruption_is_current(current, None),
        "записи нет: сообщение относится к последней"
    );
    assert!(!interruption_is_current(Path::new("C:/Записи/прежняя"), Some(current)));
}

#[test]
fn interruption_notice_names_the_reason_and_the_folder() {
    let folder = PathBuf::from("C:/Записи/встреча");
    assert_eq!(
        interruption_notice(InterruptReason::DiskFull, &folder),
        "Запись остановлена: закончилось место на диске. Файлы: C:/Записи/встреча"
    );
    assert_eq!(
        interruption_notice(InterruptReason::WriteError, &folder),
        "Запись остановлена: ошибка записи. Файлы: C:/Записи/встреча"
    );
}

#[test]
#[expect(clippy::float_cmp, reason = "без кадров индикатор должен дойти до нуля")]
fn level_follows_the_tap_and_decays_without_frames() {
    let (frames, tap) = std::sync::mpsc::channel();
    let mut meter = LevelMeter::default();
    assert_eq!(drain_level(Some(&tap), &mut meter), 0.0, "кадров нет — ноль");
    let loud: Vec<i16> = (0..480).map(|i| if i % 2 == 0 { 32_767 } else { -32_768 }).collect();
    frames.send(loud).unwrap();
    assert!(
        drain_level(Some(&tap), &mut meter) > 0.9,
        "громкий кадр поднимает уровень"
    );
    let level = (0..200)
        .map(|_| drain_level(Some(&tap), &mut meter))
        .last()
        .expect("200 опросов");
    assert_eq!(level, 0.0, "без кадров уровень спадает до нуля, а не замирает");
    assert_eq!(
        drain_level(None, &mut LevelMeter::default()),
        0.0,
        "тапа нет — микрофон выключен"
    );
}

#[test]
fn microphone_on_reuses_the_live_tract_without_a_new_start() {
    // Живой тракт (например, переданный лобби) публикуется без старта захвата.
    assert_eq!(mic_action(true, false, true, false), MicAction::Publish);
}

#[test]
fn microphone_on_without_a_tract_starts_a_new_one() {
    assert_eq!(mic_action(true, false, false, false), MicAction::StartAndPublish);
}

#[test]
fn microphone_on_unmutes_the_published_muted_track() {
    // Трек уже в комнате, но под заглушкой: включение — мгновенный unmute,
    // публикация не переиздаётся; живость тракта не важна.
    assert_eq!(mic_action(true, true, true, true), MicAction::Unmute);
    assert_eq!(mic_action(true, true, false, true), MicAction::Unmute);
}

#[test]
fn microphone_off_mutes_the_published_track() {
    // «Выключение» не снимает трек: мгновенная заглушка, обратимая тем же путём.
    assert_eq!(mic_action(false, true, true, false), MicAction::Mute);
}

#[test]
fn orders_repeating_the_state_change_nothing() {
    assert_eq!(mic_action(true, true, true, false), MicAction::Idle);
    assert_eq!(mic_action(false, true, true, true), MicAction::Idle);
    assert_eq!(mic_action(false, false, true, false), MicAction::Idle);
    assert_eq!(mic_action(false, false, false, false), MicAction::Idle);
    // Нарушенный инвариант (публикация без тракта): включение без заглушки — Idle
    // (публиковать нечего и так опубликовано), выключение глушит висящую публикацию.
    assert_eq!(mic_action(true, true, false, false), MicAction::Idle);
    assert_eq!(mic_action(false, true, false, false), MicAction::Mute);
}

#[test]
fn mic_worker_job_and_outcome_carry_the_order_and_the_result() {
    // Поверхность работника — конструируемые типы: приказ говорит, что публиковать
    // и в каком состоянии оставить трек, исход возвращает факт в цикл. Поведение
    // (сеть, захват) по §6 спеки не юнит-тестится.
    let job = MicJob::StartAndPublish {
        device: None,
        enhanced: true,
        on: false,
    };
    let MicJob::StartAndPublish { device, enhanced, on } = job else {
        panic!("приказ StartAndPublish разбирается")
    };
    assert_eq!(device, None);
    assert!(enhanced);
    assert!(!on);
    let outcome = MicOutcome {
        on: true,
        tract: None,
        sid: None,
        error: Some("нет тракта".to_string()),
    };
    assert!(outcome.on);
    assert!(outcome.tract.is_none() && outcome.sid.is_none());
    assert_eq!(outcome.error.as_deref(), Some("нет тракта"));
}

#[test]
fn a_tract_start_failure_reports_only_to_the_outcome() {
    // Sender держится: канал отказов должен быть пустым, а не закрытым.
    let (_failures, mut failures_rx) = mpsc::unbounded_channel::<String>();
    let (result, mut result_rx) = mpsc::unbounded_channel();
    tract_failed(true, "устройство не открылось".to_string(), &result);
    assert!(failures_rx.try_recv().is_err(), "канал отказов пуст: нотис один");
    let outcome = result_rx.try_recv().expect("исход доставлен");
    assert_eq!(outcome.error.as_deref(), Some("устройство не открылось"));
    assert!(outcome.on);
}

#[tokio::test]
async fn a_panic_of_the_worker_reaches_the_loop_as_a_failure() {
    let (result, mut rx) = mpsc::unbounded_channel();
    supervise(true, async { panic!("работник упал") }, result).await;
    let outcome = rx.try_recv().expect("исход синтезирован");
    // Пользователю — человеческий текст (точная причина паники уходит в журнал).
    assert!(outcome.error.expect("причина есть").contains("внутренний сбой"));
    assert!(outcome.on && outcome.tract.is_none() && outcome.sid.is_none());
}

#[tokio::test]
async fn a_success_of_the_worker_passes_through() {
    let (result, mut rx) = mpsc::unbounded_channel();
    supervise(false, async {}, result).await;
    assert!(rx.try_recv().is_err(), "успешная работа исхода не создаёт");
}

#[test]
fn going_on_air_opens_the_missing_tap() {
    let (frames, tap_rx) = std::sync::mpsc::channel::<Vec<i16>>();
    let mut tap = None;
    let mut meter = LevelMeter::default();
    level_tap_follows(true, &mut tap, &mut meter, || tap_rx);
    let loud: Vec<i16> = (0..480).map(|i| if i % 2 == 0 { 32_767 } else { -32_768 }).collect();
    frames.send(loud).unwrap();
    assert!(drain_level(tap.as_ref(), &mut meter) > 0.9, "тап открыт: уровень идёт");
}

#[test]
#[expect(clippy::float_cmp, reason = "кадр тишины даёт точный ноль")]
fn staying_on_air_keeps_the_open_tap() {
    // Публикация продолжается: живой тап остаётся, новый не открывается.
    let (frames, tap_rx) = std::sync::mpsc::channel::<Vec<i16>>();
    let mut tap = Some(tap_rx);
    let mut meter = LevelMeter::default();
    level_tap_follows(true, &mut tap, &mut meter, || panic!("живой тап не переоткрывается"));
    frames.send(vec![0i16; 480]).unwrap();
    assert_eq!(
        drain_level(tap.as_ref(), &mut meter),
        0.0,
        "кадр тишины — уровень нулевой, тап прежний"
    );
}

#[test]
#[expect(clippy::float_cmp, reason = "сброс обнуляет накопитель")]
fn going_off_air_closes_the_tap_and_resets_the_meter() {
    // Микрофон выключен, но тракт жив: индикатор показывает то, что в эфире, — ничего.
    let (frames, tap_rx) = std::sync::mpsc::channel::<Vec<i16>>();
    let mut tap = Some(tap_rx);
    let mut meter = LevelMeter::default();
    let loud: Vec<i16> = (0..480).map(|i| if i % 2 == 0 { 32_767 } else { -32_768 }).collect();
    frames.send(loud).unwrap();
    assert!(drain_level(tap.as_ref(), &mut meter) > 0.9);
    level_tap_follows(false, &mut tap, &mut meter, || panic!("вне эфира тап не открывается"));
    assert!(tap.is_none(), "вне эфира тапа нет");
    assert_eq!(meter.level(), 0.0, "накопитель сброшен");
}

#[test]
fn recording_and_share_notices_read_as_in_the_spec() {
    assert_eq!(
        recording_stopped_notice(Path::new("C:/Записи/встреча")),
        "Запись остановлена. Файлы: C:/Записи/встреча"
    );
    assert_eq!(SOURCE_GONE_NOTICE, "Показ остановлен: источник исчез");
}

#[test]
fn active_recording_carries_its_start() {
    let before = Instant::now();
    let state = RecordingState::Active {
        folder: PathBuf::from("C:/Записи"),
        started_at: Instant::now(),
    };
    let RecordingState::Active { folder, started_at } = state else {
        panic!("запись идёт")
    };
    assert_eq!(folder, PathBuf::from("C:/Записи"));
    assert!(started_at >= before, "момент старта приходит с состоянием записи");
}

#[test]
fn any_disconnect_not_by_the_user_is_a_lost_connection() {
    assert_eq!(disconnected_end(DisconnectReason::ClientInitiated), End::Left);
    // Закрытие или удаление комнаты LiveKit — например, перезапущен сервер: для участника
    // это тот же обрыв, а не «встреча завершена»: комната вечная.
    assert_eq!(
        disconnected_end(DisconnectReason::RoomDeleted),
        End::Lost(CONNECTION_LOST.to_string())
    );
    assert_eq!(
        disconnected_end(DisconnectReason::RoomClosed),
        End::Lost(CONNECTION_LOST.to_string())
    );
    assert_eq!(
        disconnected_end(DisconnectReason::UnknownReason),
        End::Lost(CONNECTION_LOST.to_string())
    );
}

#[test]
fn displaced_by_duplicate_identity_reports_sign_in_from_another_place() {
    // Повторный вход того же человека вытесняет прежнее подключение: это не обрыв
    // связи, и причина должна называть случившееся, а не выглядеть потерей комнаты.
    assert_eq!(
        disconnected_end(DisconnectReason::DuplicateIdentity),
        End::Lost("Вы вошли с другого места".to_string())
    );
}
