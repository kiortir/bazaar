//! Сценарии микрофона (спека 2026-11-27-e2e, §6): синтетический тон 440 Гц доходит до
//! записи обоих участников — своя дорожка по тапу тракта и чужая по приёму; у слушающего
//! флаг микрофона синхронен с публикацией, тап записи переживает мьют.

// Сценарий приёмки: разворачивать ошибки — норма (conventions.md, раздел 11).
#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "сценарий приёмки намеренно разворачивает ошибки и паникует на неожидаемом ходе"
)]

use std::{path::Path, time::Duration};

use kiotalk_client::session::{RecordingState, SessionCommand};
use kiotalk_e2e::{room::Member, stack::Stack, wav};

/// Синтетический тон сценария: 440 Гц — цель content-check по частоте.
const TONE: &str = "synthetic:sine-440";
/// Допуск по частоте content-check: оценка по переходам через ноль грубая, но точная
/// до процентов даже после Opus.
const TONE_HZ: (f64, f64) = (400.0, 480.0);
/// Уровень контента на дорожке: амплитуда 4000 даёт RMS ≈ 2800 в масштабе PCM16.
const CONTENT_RMS: f64 = 1000.0;
/// Уровень на индикаторе говорящего: RMS/32768 ≈ 0.086 у тона; порог ниже, но
/// заведомо выше тишины.
const INDICATOR_LEVEL: f32 = 0.04;
/// Столько ждём, пока тон наполнит файлы записи: кодек, сеть, писатель.
const TONE_FILL: Duration = Duration::from_secs(4);
/// Столько ждём флаг участника у слушающего: событие приходит сразу, запас — на сеть.
const FLAG_TIMEOUT: Duration = Duration::from_secs(15);

/// В папке записи есть дорожка с тоном 440 Гц достаточной длины и уровня.
fn assert_tone_in(folder: &Path, what: &str) {
    let tracks = wav::read_folder(folder);
    let shown = folder.display();
    assert!(!tracks.is_empty(), "{what}: в папке нет разобранных WAV: {shown}");
    let found = tracks.iter().find(|(_, sound)| {
        sound.duration() >= Duration::from_secs(1)
            && sound.rms() > CONTENT_RMS
            && (TONE_HZ.0..=TONE_HZ.1).contains(&sound.frequency_hz())
    });
    // Дамп диагностики: имя, длительность, RMS и частота каждой дорожки.
    let dump: Vec<_> = tracks
        .iter()
        .map(|(path, sound)| {
            let name = path.file_name().map(|name| name.to_string_lossy().into_owned());
            (name, sound.duration(), sound.rms(), sound.frequency_hz())
        })
        .collect();
    assert!(
        found.is_some(),
        "{what}: ни в одной дорожке нет тона 440 Гц (имя, длительность, RMS, Гц): {dump:?}"
    );
}

/// Начинает запись; в значении — папка с файлами.
fn start_recording(member: &mut Member) -> std::path::PathBuf {
    member.cmd(SessionCommand::StartRecording {
        parent: std::env::temp_dir(),
    });
    match member.recording() {
        RecordingState::Active { folder, .. } => folder,
        other => panic!("запись не началась: {other:?}"),
    }
}

/// Заканчивает запись; в значении — папка с готовыми файлами.
fn stop_recording(member: &mut Member) -> std::path::PathBuf {
    member.cmd(SessionCommand::StopRecording);
    match member.recording() {
        RecordingState::Finished(folder) => folder,
        other => panic!("запись не закончилась: {other:?}"),
    }
}

#[test]
#[ignore = "нужен Docker с livekit-server: прогон — cargo nt-e2e"]
fn microphone_tone_reaches_remote_recording() {
    env_logger::try_init().ok();
    let runtime = tokio::runtime::Runtime::new().expect("runtime сценария");
    let stack = runtime.block_on(Stack::start()).expect("стек поднялся");

    // Слушающий входит первым и сразу пишет: его папка соберёт чужую дорожку.
    // Вход по учёткам (У7): слушающий — `anna`, говорящий — `boris`.
    let mut listener = Member::join(stack.login("anna"), false);
    listener.connected();
    listener.participants();
    start_recording(&mut listener);

    // Говорящий включает синтетический микрофон и пишет свою дорожку тапа тракта.
    let mut speaker = Member::join(stack.login("boris"), false);
    speaker.connected();
    speaker.cmd(SessionCommand::SelectMicrophone(TONE.to_string()));
    start_recording(&mut speaker);
    speaker.cmd(SessionCommand::SetMicrophone(true));

    // Слушающий видит публикацию микрофона.
    listener.participants_where(
        "микрофон говорящего виден",
        FLAG_TIMEOUT,
        |rows| rows.iter().any(|row| row.name == "Борис" && row.microphone_on),
    );
    // Тон доходит до индикатора говорящего: тракт живой.
    speaker.mic_level_above(INDICATOR_LEVEL);

    std::thread::sleep(TONE_FILL);
    let speaker_folder = stop_recording(&mut speaker);
    let listener_folder = stop_recording(&mut listener);

    // Content-check: тон в папках ОБОИХ участников — полный круг
    // синтез → тракт → публикация → SFU → подписка → E2EE → декодер → писатель.
    assert_tone_in(&speaker_folder, "своя дорожка говорящего (тап тракта)");
    assert_tone_in(&listener_folder, "дорожка приёма слушающего");
}

#[test]
#[ignore = "нужен Docker с livekit-server: прогон — cargo nt-e2e"]
fn mute_unmute_microphone() {
    env_logger::try_init().ok();
    let runtime = tokio::runtime::Runtime::new().expect("runtime сценария");
    let stack = runtime.block_on(Stack::start()).expect("стек поднялся");

    // Вход по учёткам (У7): слушающий — `anna`, говорящий — `boris`.
    let mut listener = Member::join(stack.login("anna"), false);
    listener.connected();
    listener.participants();

    let mut speaker = Member::join(stack.login("boris"), false);
    speaker.connected();
    speaker.cmd(SessionCommand::SelectMicrophone(TONE.to_string()));
    speaker.cmd(SessionCommand::SetMicrophone(true));
    let microphone_visible = |on: bool| {
        move |rows: &[kiotalk_client::session::ParticipantRow]| {
            rows.iter().any(|row| row.name == "Борис" && row.microphone_on == on)
        }
    };
    listener.participants_where("микрофон включён", FLAG_TIMEOUT, microphone_visible(true));

    speaker.cmd(SessionCommand::SetMicrophone(false));
    listener.participants_where("микрофон выключен", FLAG_TIMEOUT, microphone_visible(false));

    // Повторное включение: тап записи переприсоединяется, индикатор снова живой.
    speaker.cmd(SessionCommand::SetMicrophone(true));
    listener.participants_where("микрофон снова включён", FLAG_TIMEOUT, microphone_visible(true));
    speaker.mic_level_above(INDICATOR_LEVEL);
}
