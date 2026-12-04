//! Сценарии микрофона (спека 2026-11-27-e2e, §6): синтетический тон 440 Гц доходит до
//! записи обоих участников — своя дорожка по тапу тракта и чужая по приёму; у слушающего
//! флаг микрофона синхронен с публикацией, тап записи переживает мьют. Отдельно — тёплый
//! тракт на убиваемой синтетике (спека У8): «выдёргивание» устройства после handover
//! машина восстановления сессии доводит до тоста и выключенной кнопки.

// Сценарий приёмки: разворачивать ошибки — норма (conventions.md, раздел 11).
#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "сценарий приёмки намеренно разворачивает ошибки и паникует на неожидаемом ходе"
)]

use std::{path::Path, time::Duration};

use kiotalk_client::audio::pullable::pull_synthetic;
use kiotalk_client::session::{ParticipantRow, RecordingState, SessionCommand, UiEvent};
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

/// Строка «Борис» в списке участников с флагом микрофона `on`.
fn boris_microphone(on: bool) -> impl Fn(&[ParticipantRow]) -> bool {
    move |rows| rows.iter().any(|row| row.name == "Борис" && row.microphone_on == on)
}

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
    listener.participants_where("микрофон говорящего виден", FLAG_TIMEOUT, boris_microphone(true));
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
    listener.participants_where("микрофон включён", FLAG_TIMEOUT, boris_microphone(true));

    speaker.cmd(SessionCommand::SetMicrophone(false));
    listener.participants_where("микрофон выключен", FLAG_TIMEOUT, boris_microphone(false));

    // Повторное включение: тап записи переприсоединяется, индикатор снова живой.
    speaker.cmd(SessionCommand::SetMicrophone(true));
    listener.participants_where("микрофон снова включён", FLAG_TIMEOUT, boris_microphone(true));
    speaker.mic_level_above(INDICATOR_LEVEL);
}

/// Устройство и жетон убиваемой синтетики сценария.
const PULL_DEVICE: &str = "synthetic:pullable-u8:sine-440";
const PULL_TOKEN: &str = "u8";
/// Причина «выдёргивания», одна на сценарий: уходит в `pull_synthetic` и в том же
/// виде ждётся в тосте машины восстановления — совпадение текста подтверждает путь
/// причина → `ended` → `failures` → сессия.
const PULL_REASON: &str = "устройство выдернуто";

#[test]
#[ignore = "нужен Docker с livekit-server: прогон — cargo nt-e2e"]
fn warm_tract_recovers_after_device_pull() {
    env_logger::try_init().ok();
    let runtime = tokio::runtime::Runtime::new().expect("runtime сценария");
    let stack = runtime.block_on(Stack::start()).expect("стек поднялся");

    // Слушающий входит первым (`anna`); говорящий — `boris` с тёплым трактом на
    // убиваемой синтетике: handover лобби → сессия, как у окна.
    let mut listener = Member::join(stack.login("anna"), false);
    listener.connected();
    listener.participants();
    let mut speaker = Member::join_warm(stack.login("boris"), PULL_DEVICE);
    speaker.connected();

    // Подтверждение handover: тон идёт в эфир ПОСЛЕ перепривязки отказов на сессию.
    listener.participants_where("тёплый микрофон говорящего виден", FLAG_TIMEOUT, boris_microphone(true));
    speaker.mic_level_above(INDICATOR_LEVEL);

    // «Выдёргивание» строго после подтверждённого handover: раньше причина ушла бы
    // лоббовскому логгеру, а не сессии.
    assert!(pull_synthetic(PULL_TOKEN, PULL_REASON), "синтетика на жетоне жива");

    // Машина восстановления говорящего: тост и кнопка в факте «выключено». Тост —
    // с той же причиной, что ушла в `pull_synthetic`: путь до сессии не потерял текст.
    speaker.expect(
        "тост о недоступном микрофоне с причиной выдёргивания",
        FLAG_TIMEOUT,
        |event| match event {
            UiEvent::Notice(text) if text.contains("Микрофон недоступен") && text.contains(PULL_REASON) => {
                Some(())
            }
            _ => None,
        },
    );
    speaker.expect(
        "кнопка микрофона выключена и не «в процессе»",
        FLAG_TIMEOUT,
        |event| match event {
            UiEvent::Microphone {
                on: false,
                pending: false,
            } => Some(()),
            _ => None,
        },
    );
    // Дорожка снята с публикации — факт протокола у слушающего.
    listener.participants_where("микрофон говорящего пропал", FLAG_TIMEOUT, boris_microphone(false));

    // Восстановление по включению: новый тракт через MicJob::StartAndPublish на той же
    // синтетике — жетон освободился при смерти нити.
    speaker.cmd(SessionCommand::SetMicrophone(true));
    listener.participants_where(
        "микрофон говорящего снова включён",
        FLAG_TIMEOUT,
        boris_microphone(true),
    );
    speaker.mic_level_above(INDICATOR_LEVEL);

    // Выход без зависания — регресс-класс handover (инцидент 2026-11-27).
    speaker.cmd(SessionCommand::Leave);
    assert_eq!(speaker.left(), "");
    listener.cmd(SessionCommand::Leave);
    assert_eq!(listener.left(), "");
}
