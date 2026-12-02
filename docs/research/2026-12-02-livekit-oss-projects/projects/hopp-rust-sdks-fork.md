# Hopp — форк LiveKit Rust SDK и собственная сборка libwebrtc

- URL: https://github.com/gethopp/rust-sdks (форк https://github.com/livekit/rust-sdks)
- Сравнение с официальным SDK: https://github.com/livekit/rust-sdks/compare/livekit:main...gethopp:hopp
- Лицензия: Apache-2.0 (как у официального SDK)
- Стек: Rust (те же crate: `livekit`, `libwebrtc`, `webrtc-sys`)
- Зрелость: ветка `main` — копия официального SDK без единой правки (0 своих
  коммитов, отстаёт на 238); вся доработка — в ветке `hopp` (12 коммитов поверх
  базы от 17.07.2026) и в старых ветках `patches` (2025) и
  `properly_set_is_screencast`
- Клон: `lk-research\gethopp-rust-sdks` (ветка main); содержание правок ветки
  `hopp` получено через GitHub compare API 02.12.2026

Почему это важно: Hopp — почти единственный открытый проект, который делает то
же, что kiotalk (показ экрана с Windows-клиента на Rust через LiveKit Rust SDK),
поэтому список его правок SDK — готовый перечень «чего не хватает SDK» для
показа экрана с низкой задержкой.

## Звук

### H-F1. Минимальная задержка приёмного буфера = 0 для каждого полученного трека

- Суть: сразу после подписки на удалённый трек Hopp вызывает
  `receiver.set_jitter_buffer_minimum_delay(Some(0.0))` с комментарием
  «Set jitter buffer minimum delay to 0 for lowest latency». Это разрешает
  libwebrtc держать буфер приёма (NetEq для звука, видеобуфер для картинки)
  минимально возможным вместо значения по умолчанию.
- Где: ветка `hopp`, `livekit/src/room/participant/remote_participant.rs`
  (сразу перед `track.set_transceiver(Some(transceiver))`); обёртка добавлена в
  `libwebrtc/src/rtp_receiver.rs` и `libwebrtc/src/native/rtp_receiver.rs`.
- Уровень: **[код]** (diff из compare API).
- Что есть в официальном SDK, которым пользуется kiotalk (0.12.0): сама функция
  во внутреннем слое есть — `webrtc-sys/src/rtp_receiver.rs:51`,
  `webrtc-sys/src/rtp_receiver.cpp:75` (`receiver_->SetJitterBufferMinimumDelay`),
  но публичного метода у `RtpReceiver` в crate `libwebrtc` нет и `livekit`
  её нигде не вызывает (проверено поиском по клону официального `rust-sdks`
  02.12.2026). Не путать с `enable_zero_playout_delay()` — то про задержку
  отправки своего звука, это про приём чужого.
- Пригодность для kiotalk: плюс — снижение задержки приёма (по заявлению Hopp);
  минус/риск — на плохой сети меньше «запаса» против джиттера, возможны рывки
  **[гипотеза]**. Цена: маленький патч SDK (обёртка + вызов, ~20 строк, как у
  Hopp) либо обращение в upstream; блокеров по E2EE/Windows нет. Требует спайка
  с измерением задержки и числа «провалов» звука.

## Показ экрана

### H-F2. H.264 High profile для показа экрана и «строгий» список кодеков

- Суть: при выборе кодека для публикации Hopp для источника `Screenshare`
  предпочитает профиль `profile-level-id=640033` (High 3.3, «better
  performance»), а для камеры оставляет `42e01f`. Кроме того, в настройки
  transceiver передаётся только запрошенный кодек, без «частичных» совпадений:
  «keep this restricted to the requested codec so later tracks can negotiate a
  different codec on the same PC» — иначе ответ сервера может выбрать другой
  профиль (на Apple это уводило с VideoToolbox на OpenH264).
- Где: ветка `hopp`, `livekit/src/rtc_engine/rtc_session.rs` (блок подбора
  кодека, ~строки 1848–1880 на базе форка).
- Уровень: **[код]**.
- Пригодность для kiotalk: напрямую применимо к ситуации kiotalk с
  `single_peer_connection = false`: когда на одном peer connection публикуются
  разные треки, «лишние» кодеки в списке позволяют серверу выбрать
  неожиданный формат. kiotalk сейчас публикует экран в VP9 — подбор профиля
  H.264 актуален только при переключении на H.264 через `KIOTALK_SCREEN_CODEC=h264`
  (внимание: на Windows кодировщик H.264 в SDK — программный OpenH264,
  поддержку High profile им надо проверять отдельно **[гипотеза]**).

### H-F3. Собственная сборка libwebrtc

- Суть: Hopp собирает libwebrtc из своего форка
  `https://github.com/gethopp/webrtc.git` (ветка `m144_release_hopp` на базе
  `webrtc-sdk/webrtc@m144_release`) и раздаёт пребилд через релизы
  `gethopp/rust-sdks` (`WEBRTC_TAG = "webrtc-9c9f414"`).
- Где: ветка `hopp`, `webrtc-sys/libwebrtc/.gclient`, `webrtc-sys/build/src/lib.rs`.
- Уровень: **[код]** (сам факт). Что именно изменено внутри форка webrtc — не
  изучено (репозиторий не клонировался) **[гипотеза]**.
- Пригодность для kiotalk: очень дорого (своя сборка libwebrtc — недели работы).
  Имеет смысл только если спайк покажет, что нужный механизм (например, H-F1)
  нельзя получить маленьким патчем.


### H-F4. Исключение своих окон из захвата

- Суть: `DesktopCapturer::set_excluded_applications(Vec<u64>)` — список
  приложений, окна которых не попадают в захват экрана (чтобы окно самого
  приложения не «зеркалилось» в показе).
- Где: ветка `hopp`, `webrtc-sys/src/desktop_capturer.cpp`,
  `webrtc-sys/include/livekit/desktop_capturer.h`, `libwebrtc/src/desktop_capturer.rs`.
- Уровень: **[код]** (в форке); в официальном SDK такой функции нет (поиск
  `excluded_applications` — 0 совпадений).
- Пригодность для kiotalk: kiotalk захватывает экран собственным кодом через
  Windows Graphics Capture, а не capturer-ом SDK — переносить сам код некуда;
  вопрос, позволяет ли Windows Graphics Capture исключать окна, — **[гипотеза]**,
  нужен спайк.

## Стабильность подключения

Своих правок, касающихся переподключения, в ветке `hopp` нет (сравнение с
официальным SDK показало только файлы из разделов выше) — **[код]**.

## Реакция на события

### H-F5. Отличаемый признак «пользователь сам остановил показ»

- Суть: добавлена ошибка захвата `CaptureError::UserStopped`
  (`ERROR_USER_STOPPED` из capturer-а). Когда человек нажимает системную кнопку
  «прекратить показ» (панель Windows вокруг захваченного экрана), capturer
  сообщает именно это событие, а не generic-ошибку, и приложение корректно
  завершает показ.
- Где: ветка `hopp`, `webrtc-sys/src/desktop_capturer.rs`, `.cpp`,
  `libwebrtc/src/desktop_capturer.rs`, `libwebrtc/src/native/desktop_capturer.rs`.
- Уровень: **[код]** (в форке); в официальном SDK варианта `UserStopped` нет
  (поиск — 0 совпадений).
- Пригодность для kiotalk: закрывает известное ограничение kiotalk «нет сигнала
  "экран закончился"»: если пользователь останавливает показ системной кнопкой,
  kiotalk сейчас узнаёт об этом только по пропаже кадров. Поскольку захват у
  kiotalk свой (WGC), нужно проверить, приходит ли закрытие сессии захвата от
  системной кнопки **[гипотеза]**, и по нему снимать публикацию и слать
  событие зрителям.

## UX просмотра

Своего UI в этом репозитории нет (только SDK); см. `hopp.md`.

## Прочее / за рамками

- Ветка `properly_set_is_screencast` (2025): «Set is_screencast on
  publish_track». В официальном SDK это уже есть:
  `libwebrtc/src/video_source.rs:86 NativeVideoSource::new(resolution, is_screencast)`,
  и kiotalk уже передаёт `true` (`crates/client/src/share/capture.rs:335`) —
  делать ничего не нужно.
- Ветка `patches` (2025, старая база): «Force screencast to true», «Enable
  showing cursor when capturing», «Set wgc screen capturer option», «Set
  directx capturer option» — история экспериментов, в текущем виде не изучались.
- Только для Apple: в `webrtc-sys/src/video_decoder_factory.cpp` аппаратный
  декодер VideoToolbox не отключается при несовпадении профиля H.264 в SDP —
  для Windows-only kiotalk неприменимо.

## Краткое резюме для kiotalk

1. Готовый маленький патч SDK «минимальная задержка приёма = 0» (H-F1) —
   кандидат на спайк по задержке звука/видео.
2. «Строгий» подбор кодека и профиль H.264 для экрана (H-F2) — учесть при любых
   экспериментах с H.264 и с режимом одного peer connection.
3. Сигнал «пользователь остановил показ системной кнопкой» (H-F5) — путь к
   закрытию ограничения «нет сигнала об окончании экрана», нужен спайк на WGC.
4. Собственная сборка libwebrtc (H-F3) — крайняя мера, не закладывать в план.
