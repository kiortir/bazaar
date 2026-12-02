# LiveKit Rust SDK (livekit/rust-sdks)

**URL:** https://github.com/livekit/rust-sdks  **Лицензия:** Apache-2.0 [код, LICENSE:1-5]  **Стек:** Rust (+ пребилд C++ libwebrtc через webrtc-sys, ветка webrtc-sdk m150)
**Зрелость:** официальный SDK LiveKit, на нём строятся Flutter/React Native/Python/C++/Unity клиенты и агенты; клон — main, коммит `a765cd5` от 2026-12-02, пакет `livekit` версии **0.12.1** (livekit/Cargo.toml:3). Kiotalk сидит на 0.12.0 — то есть без патча 0.12.1 (NACK для Opus).
**Что это:** официальный Rust SDK LiveKit: комнатный API (Room/участники/треки), сигналинг (livekit-signaling), протокол (livekit-protocol), API-клиент и токены (livekit-api, livekit-token), поверх привязок webrtc-sys к пребилду libwebrtc. Отдельные крейты: livekit-capture (захват экрана), imgproc+yuv-sys (конвертация кадров), soxr-sys (ресемплинг), livekit-ffi (обвязка для Flutter/иных хостов).
**Где клон:** `C:\Users\kiortir\AppData\Local\Temp\opencode\lk-research\rust-sdks` — полный: livekit, livekit-signaling, livekit-protocol, livekit-api, livekit-region, livekit-rpc, livekit-net, webrtc-sys, libwebrtc, livekit-capture, imgproc, yuv-sys, soxr-sys, livekit-wakeword, livekit-ffi, examples, docs, AGENTS.md.
**Чем интересен kiotalk:** это SDK, на котором построен клиент kiotalk (livekit 0.12.0 / libwebrtc 0.4.2 / webrtc-sys 0.3.55). Все находки здесь применимы напрямую, часто = «обновить версию и включить опцию».

## Звук

### NACK для Opus: повтор потерянных пакетов при выключенном RED — главный патч 0.12.1 [код]
Суть: libwebrtc в составе SDK предлагает в SDP только `transport-cc`, но не `nack` для аудио. SDK 0.12.1 (PR #1683) добавляет `a=rtcp-fb:<pt> nack` к каждому Opus-профайл-тайпу в SDP муззингом на уровне SDK: `munge_opus_nack()` дописывает строку feedback к каждому `a=rtpmap:<pt> opus/48000`, если там ещё нет `nack` (учитывается и `a=rtcp-fb:* nack`). Результат: если RED выключен (в т.ч. из-за E2EE), потерянные аудиопакеты запрашиваются повторно через RTX/NACK вместо «подводного звука» на декодере.
Где: `livekit/src/rtc_engine/peer_transport.rs:405-454` (munge_opus_nack, has_nack), changelog `livekit/CHANGELOG.md:12`.
Два пути включения:
- **Offer (single PC only):** `munge_opus_nack_for_offer` добавляет NACK в КАЖДУЮ аудио-секцию, включая sendonly микрофон — сервер по комментарию берёт аудио-feedback из первой аудио-секции первого offer (peer_transport.rs:432-438).
- **Answer (dual PC):** `munge_opus_nack_for_answer` зеркалит NACK из серверного offer в ответ клиента по mid (peer_transport.rs:440-454, вызов на :223) — то есть в режиме двух PC клиентский NACK для приёма появляется, только если сервер сам предложил его в offer.
Для kiotalk: киоталк на 0.12.0 → NACK нет. Обновление до 0.12.1 — минимальная правка (версия в Cargo.toml). Но в текущей конфигурации kiotalk (`single_peer_connection = false`) гарантированный NACK есть только на пути answer (приём, если сервер предложил); для исходящего микрофона NACK в offer не добавляется вовсе. Полный эффект (оба направления) достигается в single PC mode — который kiotalk выключил из-за коллизии fmtp (см. ниже). Цена: часы (обновление + проверка), потенциально дни (возврат на single PC).

### Коллизия stereo=1 в single PC mode всё ещё присутствует в 0.12.1 [код]
Суть: `munge_stereo_for_audio()` по-прежнему добавляет `stereo=1` ко всем opus fmtp-строкам, но только в single PC mode (peer_transport.rs:338-396, вызов из munge_offer при `inner.single_pc_mode`, :576-579). Никакой защиты от `usedtx=1` сервера нет — конфликт, из-за которого kiotalk выключил single PC, скорее всего воспроизведётся (требует спайка).
Где: `livekit/src/rtc_engine/peer_transport.rs:338-396`.
Для kiotalk: возврат на single PC ради NACK требует сначала спайка на 0.12.1: воспроизводится ли коллизия fmtp (stereo=1 + usedtx=1) при ре-неготиации. Возможный обходной путь — свой музейзинг: добавлять NACK в offer dual-PC издателя (строки munge_opus_nack уже готовы в SDK, но приватные — пришлось бы повторить у себя ~50 строк).

### RED выключается принудительно при E2EE (источник проблемы) [код]
Суть: changelog 0.7.19: «Disable opus red for e2ee enabled clients» (#706) — RED несовместим с E2EE-конвейером SDK, поэтому при включённом шифровании SDK сам выключает RED.
Где: `livekit/CHANGELOG.md:149` (запись 0.7.19).
Для kiotalk: подтверждение известной боли; решение — NACK из 0.12.1, не отказ от E2EE. До 0.12.1 потери скрывал только декодер.

### Причины звучания из changelog (навести порядок версий) [док]
- 0.7.21 #737 «fix some potential audio issues» — очистка аудиокода (CHANGELOG.md:122).
- 0.7.18 #700 «audio preconnect buffer» — буфер предподключения звука, опция `preconnect_buffer` в TrackPublishOptions (CHANGELOG.md:156; options.rs:144).
- 0.7.14 #671 — фикс `audio_frame_ms` (CHANGELOG.md:182): размер аудиокадра влияет на задержку/частоту подачи в NativeAudioSource.

### NativeAudioSource: 10 мс кадры в direct-режиме, буфер кратен 10 мс, AEC/NS/AGC переключаемы [код]
Суть: `NativeAudioSource::new(options, sample_rate, num_channels, queue_size_ms)`: options = {echo_cancellation, noise_suppression, auto_gain_control}. queue_size_ms=0 → direct-путь: capture_frame требует РОВНО 10 мс кадр (sample_rate/100 сэмплов на канал; для 48 кГц моно = 480 сэмплов), иначе ошибка InvalidState. queue_size_ms>0 → буферизация, кратна 10 мс. Опции обработки меняются на лету (set_audio_options), без пересоздания источника.
Где: `libwebrtc/src/native/audio_source.rs:29-131`, `libwebrtc/src/audio_source.rs:22-25`.
Для kiotalk: kiotalk кормит WASAPI 48 кГц моно — совпадает с direct-требованием. Встроенная AEC/NS/AGC выключена у kiotalk'а осознанно («глухли середины слов»); держать выключенной — валидно, API позволяет включить точечно в рантайме (например, только AEC для спайка A8). Цена: 0 (уже используется).

### dtx/red: как SDK доносит их до сервера [код]
Суть: это НЕ параметры кодека на клиенте — флаги уходят в AddTrackRequest: `disable_dtx = !options.dtx`, `disable_red = encryption_type != None || !options.red`; сервер сам строит fmtp opus (usedtx и т.п.) и решает RED. То есть при E2EE red игнорируется всегда.
Где: `livekit/src/room/participant/local_participant.rs:62-88`.
Для kiotalk: dtx:false уже выставлен — правильно для записи и логов; red:false не имеет смысла при E2EE (форсируется). NACK — единственный механизм потерь, см. первую находку.

### E2EE: key provider — ratcheting и кольцо ключей [код]
Суть: KeyProviderOptions: ratchet_window_size=16, key_ring_size=16, ratchet_salt="LKFrameEncryptionKey". Режимы: общий ключ (with_shared_key — kiotalk) и per-participant ключи (set_key по identity). API: set_shared_key(key, key_index), ratchet_shared_key(key_index) → новый ключ из старого, get_shared_key. Ключи по индексам — ротация без разрыва. 0.11.0: out-of-range key index'ы обрабатываются мягко (clamp). Отдельно есть шифрование data-каналов (0.7.21 #708, тест data_channel_encryption.rs) и шифрование data-треков.
Где: `livekit/src/room/e2ee/key_provider.rs:25-115`, changelog CHANGELOG.md:298, :118.
Для kiotalk: общий статичный ключ всех участников сервера — со временем стоит перейти на per-room ключи + ratchet при выходе участника (сейчас вышедший с ключом может дешифровать дальнейшие встречи). Механизм готов в SDK; решение серверной части (выдача ключа комнаты в токене) у kiotalk есть. Цена: 2–3 дня (генерация ключа комнаты, переключение при выходе).

### Встроенная обработка и аудит звука: audio filter plugin, preconnect buffer [док]
Суть: audio filter support (0.7.6, регистрация плагинов обработки — plugin.rs), preconnect buffer (TfPreconnectBuffer — буфер до установления медиа, 0.7.18), audio_test.rs: сотни мс NetEq concealment при старте потока до установления SCTP.
Где: changelog CHANGELOG.md:226, :156; `livekit/src/plugin.rs:68-72`, `livekit/tests/audio_test.rs:71-72`.
Для kiotalk: preconnect buffer — сглаживание «пропадания» первых секунд входящего звука после подключения; флаг в TrackPublishOptions (options.rs:144) — применяется к ПУБЛИКУЕМОМУ треку (наш микрофон у других). Для приёма — уже в SDK. Опционально.

### soxr (ресемплинг) в тракте SDK не участвует [код]
Суть: крейт soxr-sys (привязки libsoxr) используется только livekit-ffi (хостовые сборки Flutter/Node для конвертации частот), в пути livekit/libwebrtc, который использует kiotalk, его нет.
Где: workspace Cargo.toml:23,74; `livekit-ffi/Cargo.toml:22,115`.
Для kiotalk: неактуально (ресемплинг WASAPI→48 кГц kiotalk делает сам или отдает нативную частоту).

## Показ экрана

### Degradation preference по умолчанию от источника: Screenshare → MaintainResolution [код]
Суть: при нехватке канала SDK по умолчанию для камеры жертвует разрешением (MaintainFramerate), для экрана — частотой кадров (MaintainResolution, чёткость текста), для прочего — Balanced. Переопределяется `TrackPublishOptions::degradation_preference`.
Где: `livekit/src/room/options.rs:157-212` (комментарий + get_default_degradation_preference).
Для kiotalk: kiotalk и так держит разрешение — совпадает с дефолтом SDK для Screenshare; явной выгоды нет, но подтверждает выбранное поведение.

### SVC через scalability_mode (одно RTP-кодирование, слои внутри libwebrtc) — только VP9/AV1 [код]
Суть: `TrackPublishOptions::scalability_mode: Option<String>` (например «L3T3_KEY»): один RTP-encoding, слои производит libwebrtc; SFU сообщает о переключаемых уровнях качества (синтезируются VideoLayer'ы половинного разрешения). Для VP8/H264 эффекта нет. Битрейт делится поровну между слоями.
Где: `livekit/src/room/options.rs:151-154, 251-259, 464-495, 395-406`.
Для kiotalk: это «V6 — SVC» из отложенного. Перенос = одна строка в TrackPublishOptions при VP9 (текущий кодек kiotalk), проверить поддержку сервера v1.13. Блокеры: рост нагрузки CPU на 1 vCPU сервера (SFU форвардит слои) и программный энкодер у клиента. Цена спайка: день.

### Simulcast: механика, слои и пресеты [код]
Суть: `simulcast: bool` (дефолт true!) — при разрешении ≥960 по длинной стороне 3 слоя (q/h/f, пресеты H180+H360), ≥480 — 2 слоя. Для экрана — один дополнительный слой: половина разрешения, 3 fps, битрейт max(150k, bit/(4·fps/3)) (options.rs:580-595). Кастомные слои — `simulcast_layers: Option<Vec<VideoPreset>>`.
Где: `livekit/src/room/options.rs:137-140, 261-288, 515, 545, 565-596`.
Для kiotalk: kiotalk выключает simulcast. Включение одного доп. слоя для экрана (3 fps, ~150-200 кбит/с) дало бы «черновой» вид при узком канале без SVC. Но: 3 RTP-потока × программный энкодер = CPU у издателя и 1 vCPU сервера. Цена: 1-2 дня на спайк.

### Пресеты битрейта/разрешения: таблицы SDK [код]
Суть: экран: 1280×720→1 Мбит/с 15fps; 1920×1080→1.5 Мбит/с 15fps; 1920×1080→3 Мбит/с 30fps (максимум пресетов). Камера 16:9: 720p→1.7 Мбит/с, 1080p→3 Мбит/с, 1440p→5 Мбит/с, 4K→8 Мбит/с. VP9 = ×0.85, AV1 = ×0.7 от битрейта пресета. kiotalk выставляет 10 Мбит/с для экрана — выше любого пресета SDK.
Где: `livekit/src/room/options.rs:309-313, 534-577`.
Для kiotalk: ориентир: 1080p15 SDK считает достаточным на 1.5 Мбит/с; 10 Мбит/с kiotalk — очень щедро (CPU программного энкодера можно снизить). Цена: правка константы.

### x-google-start-bitrate: быстрый старт качества видео [код]
Суть: в первый offer с локальным видео SDK пишет fmtp-хинт стартового битрейта = min(90% от целевого, 1 Мбит/с), масштабируемый вниз при медленной установке соединения (1.5 c → 1 Мбит/с … 3.5 c → 300 кбит/с); для экрана — без потолка 1 Мбит/с. Хинт пишется один раз на publisher-соединение (повторный перезапуск сбивает сошедшийся оценщик канала). `x-google-max-bitrate` SDK сознательно не пишет.
Где: `livekit/src/rtc_engine/peer_transport.rs:588-609`, changelog CHANGELOG.md:447, :528-532, :806-812.
Для kiotalk: устраняет «несколько секунд мыла» при старте показа — работает само (для screen share без кэпа). Ничего делать не нужно; полезно знать при отладке качества старта.

### Буферы кадров и захват: SDK не конвертирует пиксели, приложение само [код]
Суть: `NativeVideoSource::capture_frame(&VideoFrame)` принимает любой `VideoBuffer` (типы: Native, I420, I420A, I422, I444, I010, NV12 — video_frame.rs:45-53) и передаёт его sys_handle в libwebrtc как есть — ни ARGB→I420, ни копий внутри SDK нет. Конвертация — на стороне приложения (крейты imgproc = привязки libyuv: `raw_to_i420`, `nv12_to_i420`, `i420_copy` и т.д., imgproc/src/colorcvt/mod.rs:221+; yuv-sys — сырые привязки libyuv).
Где: `libwebrtc/src/video_source.rs:85-98`, `libwebrtc/src/native/video_source.rs:143-177`, `imgproc/src/colorcvt/mod.rs`.
Для kiotalk: подтверждает текущий путь (ARGB→I420 на CPU). «Повторное использование буферов» (V7) готового в SDK не найдено: `I420Buffer::new` выделяет новый буфер; `data_mut()` позволяет refill-ить свой буфер, но libwebrtc держит shared-ptr на переданный буфер (encoder может читать после capture_frame) — безопасный reuse требует либо кольца из 2–3 буферов, либо подтверждения, что буфер освобождён. [гипотеза] кольцо из 2–3 I420-буферов снимет большую часть аллокаций. Цена спайка: 1–2 дня.

### Аппаратные энкодеры на Windows: в этой версии НЕТ (подтверждено кодом) [код]
Суть: перечисление `VideoEncoderBackend` (Auto/Software/Hardware/Nvenc/Vaapi/VideoToolbox/PreEncoded) есть и API `list_available()`, но сборка webrtc-sys под Windows не компилирует НИ ОДНОГО аппаратного энкодера: в windows-ветке build.rs только линковка системных библиотек, VAAPI-код закомментирован (build.rs:138-172); NVENC (H264/H265/AV1 + декодеры) собирается только в linux-ветке при наличии CUDA_HOME/cuda.h (build.rs:280-304); VAAPI — linux x86 (build.rs:203-223); Jetson — linux ARM. Невостребованный backend на Windows → warning и откат на программный (options.rs:146-150).
Где: `libwebrtc/src/rtp_sender.rs:25-41`, `webrtc-sys/build.rs:137-172, 280-304`.
Для kiotalk: версия webrtc-sys в клоне — ровно 0.3.55, как в Cargo.lock kiotalk → в сборке kiotalk аппаратного энкодера на Windows нет, и V8 («аппаратный кодировщик Windows») силами SDK не решается. Варианты: NVENC через собственный pre-encoded путь (SDK умеет публиковать уже закодированные кадры — EncodedVideoFrame/VideoEncoderBackend::PreEncoded, video_source.rs:90-94, 179-187; changelog 0.7.53) со сторонним энкодером (NVENC API/DirectX), либо ждать апстрима. Цена: недели (совпадает с оценкой V8).
Отладка: `LIVEKIT_PREFERRED_HW_ENCODER` (nvenc|vaapi) — только linux [док, webrtc-sys/CHANGELOG.md:428].

### Zero playout delay: минимальная задержка показа у зрителя [код]
Суть: opt-in режим для нативных видео-подписчиков (0.7.52): `enable_zero_playout_delay` снижает буферизацию приёмника до минимума (меньше задержка, хуже устойчивость к джиттеру). ВАЖНО: в 0.12.0 вызывается ДО создания локальных треков — после запуска WebRTC-runtime вызов не удаётся (changelog 0.12.0).
Где: changelog `livekit/CHANGELOG.md:274, 787`; `livekit/src/lib.rs:28-36` (enable_zero_playout_delay, требует вызова до старта WebRTC-runtime).
Для kiotalk: курсор и так отдельным слоем; для экрана задержка приёма влияет на отзывчивость. Эксперимент опционален; блокер — не найден в коде для уточнения эффектов на аудио (только видео-подписчики). Цена: 1 день спайка.

## Стабильность подключения

### Двухуровневый реконнект: resume против полного рестарта — точная схема [код]
Суть: SDK пробует сначала лёгкий **resume**: (0) снимает счётчики переходов состояний PC; (1) переоткрывает сигналинг с причиной реконнекта для сервера; (2) шлёт SyncState строго ДО publisher re-offer; (3) пере-оферит publisher и ждёт ДОКАЗАННОГО восстановления транспорта (не «reports Connected», а реального перехода в Connected за эпизод; для неоднозначного случая окно ожидания PC_RECONNECT_SETTLE_DELAY = 3 c — длиннее ICE-таймаута «мёртвого» транспорта); (4) проверяет живость сигналинга, снимает очередь отложенных мутаций (подписки/мьюты), синтезирует Disconnect для участников, ушедших во время разрыва (ParticipantReconcile). Если resume не удался — **полный рестарт**: новый RtcSession (новые PC, сигналинг, data-каналы), комната удаляет всех удалённых участников и переиздаёт свои треки (unpublish+republish), переустанавливает права подписки, переиздаёт data-треки. Join-time треки при рестарте НЕ повторяются — комната перепубликует существующие.
Где: `livekit/src/rtc_engine/mod.rs:1232-1331` (try_resume_connection + шаги), `:1180-1230` (try_restart_connection, новый RtcSession), `livekit/src/room/mod.rs:1933-1992` (handle_resumed/restarting/restarted: Reconnecting → удаление участников → republish).
Для kiotalk: боли «подписки восстанавливаются не всегда» SDK закрывает сам: права подписки обновляются и после resume, и после рестарта (room/mod.rs:1940-1943, 1992+); очередь мутаций во время реконнекта не теряется. Kiotalk'овская «сверка раз в 2 с» дублирует механизм SDK. Полезно убедиться, что kiotalk не конфликтует с SDK (не рассылает свои set_subscribed поверх очереди SDK).

### Расписание попыток: 0.3/1.2/2.7/4.8/7 c + джиттер ≤1 c, максимум 10 попыток, бюджет 60 c [код]
Суть: квадратичный backoff `min(7 c, 0.3 c · n²)` (совпадает с DefaultReconnectPolicy из livekit-client JS), джиттер ≤1 c со 2-й попытки из случайного хеша (не из часов — на macOS нули). После 10 попыток или 60 c с начала эпизода (RECONNECT_MAX_DURATION) — сдача и Disconnected. Минимальный бюджет ≥ 44 c — переживает outage такой длины.
Где: `livekit/src/rtc_engine/reconnect_strategy.rs:15-69` (константы, nominal, delay), changelog CHANGELOG.md:311.
Для kiotalk: в 0.12.0 (kiotalk) этот фикс УЖЕ есть: он появился в 0.10.1, а kiotalk на 0.12.0. Ничего делать не надо; полезно для объяснения «долго висит Reconnecting до 60 c».

### Отказ от бесполезных попыток: сервер сказал Disconnect — прекращаем; 401/403 — JoinFailure [код]
Суть: если при попытке реконнекта сервер прислал LeaveRequest{action: Disconnect} — реконнект-цикл выходит, не сжигая попытки. Ошибка HTTP 401/403 (validate-проба) классифицируется как JoinFailure и тоже прекращает попытки; сырой 401 от WS-handshake НЕ считается (может быть маскировкой 503 — повторяем).
Где: `livekit/src/rtc_engine/mod.rs:1340-1375`.
Для kiotalk: меньше «вечных реконнектов» после конца комнаты; уже в 0.12.x — ничего делать не надо.

### Таймауты: сигналинг 5 c на попытку, join_retries = 3 [код]
Суть: `SIGNAL_CONNECT_TIMEOUT` = 5 c на каждую попытку сигналинга (retry по join_retries); `connect_timeout` переопределяется в RoomOptions. RoomOptions: join_retries=3, single_peer_connection=true (ДЕФОЛТ true в 0.12.x!), auto_subscribe=true, dynacast=false, adaptive_stream=false.
Где: `livekit-signaling/src/lib.rs:60`, `livekit/src/room/mod.rs:436-485`.
Для kiotalk: kiotalk использует RoomOptions::default() + single_peer_connection=false. Заметить: теперь дефолт SDK — single PC; kiotalk сознательно отходит от дефолта (коллизия fmtp) — при будущих обновлениях следить, не станет ли дефолт единственным поддерживаемым путём (в 0.12.0 появились publish_tracks/zero_playout_delay только для single PC — функция движется туда).

### Надёжные data-каналы переживают resume: полный retry-буфер, дедуп [док]
Суть: 0.9.2: «Fix reliable data channel replay: keep the full retry buffer across resumes, drop duplicate reliable packets» — надёжный канал после resume доигрывает недоставленное и не дублирует. Также 0.8.1 «Ensure participant disconnects are synthesized after connection resume» — отсоединения участников синтезируются после resume.
Где: changelog `livekit/CHANGELOG.md:469, 736`.
Для kiotalk: «recording_started/stopped» по надёжному каналу с повтором раз в 5 c — можно ослабить повтор, если убедиться в версии (0.9.2 < 0.12.0 — уже включено). [код→док: изменений в клоне не сверял построчно]

### Well-known data channels (protocol 18): каналы с фиксированными ID без хендшейка [док]
Суть: 0.10.0: при поддержке сервером data-каналы создаются как negotiated с фиксированными ID — минус round-trip открытия каналов; на старых серверах fallback на in-band. Плюс `SignalOptions` позволяет объявить протокол/capabilities (#1569).
Где: changelog `livekit/CHANGELOG.md:328, :337-338`.
Для kiotalk: живёт на сервере v1.13 — поддерживает ли protocol 18, проверять по серверу (вне моего скоупа). Экономия ~1 round-trip при подключении. [гипотеза: сервер v1.13 (ноябрь 2025?) может не иметь protocol 18 — требует проверки]

### Region failover при реконнекте [док]
Суть: полный рестарт «дial'ит регион, где шла сессия, и фейловерится по цепочке регионов» (rtc_engine/mod.rs:1027, комментарий); в 0.10.0 появился opt-out region failover в connect (#1567). Реализация в крейте livekit-region (вынесен в 0.9.0).
Где: `livekit/src/rtc_engine/mod.rs:1027`, changelog CHANGELOG.md:337, :619-621.
Для kiotalk: один самохост-сервер — неприменимо (нечему фейловериться).

## Реакция на события

### События комнаты: полный список с RoomEvent — что уже покрывает kiotalk [код]
Суть: RoomEvent включает ConnectionStateChanged, Reconnecting, Reconnected, Disconnected, ActiveSpeakersChanged, ConnectionQualityChanged {participant, quality}, ParticipantConnected/Disconnected, TrackPublished/Unpublished/Muted/Unmuted (с reason), LocalTrackPublished/…, TrackSubscribed/Unsubscribed, TrackSubscriptionFailed, TrackStreamStateChanged, TrackE2eeStateChanged, DataReceived, RoomMetadataChanged и др. — kiotalk слушает практически всё это уже.
Где: `livekit/src/room/mod.rs:66-330` (enum RoomEvent, ActiveSpeakersChanged :202, ConnectionQualityChanged :205).
Для kiotalk: новых «быстрых» событий для боли «после смены „Смотрю“ прежний экран идёт до 2 c» в SDK нет — задержка в kiotalk'овской периодической сводке подписок, не в SDK: SDK применяет set_subscribed сразу (очередь мутаций на реконнекте — единственная задержка). [код: track_unpublished/subscribe события обрабатываются немедленно в room/mod.rs]

### TrackUnpublished от издателя и подписка: уведомления в реальном времени [код]
Суть: TrackPublished/Unpublished приходят сигналингом немедленно; у RemoteTrackPublication есть set_subscribed(true/false) (:244), set_video_quality (:279), set_enabled (:291), update_video_dimensions (:309).
Где: `livekit/src/room/publication/remote.rs:244-309`, changelog CHANGELOG.md:97.
Для kiotalk: «экран закончился» у зрителя — есть событие TrackUnpublished (плюс ParticipantDisconnected): kiotalk может реагировать мгновенно вместо опроса. «Смотрю» — вызов set_subscribed немедленно, без периодической сводки; порядок отписка/подписка между двумя участниками не гарантируется протоколом (болезнь «один экран за раз» остаётся, но латентность падает с 2 c до ~миллисекунд). Цена: перенос логики сводки на события — 1–2 дня.

## UX просмотра

### Индикатор качества связи: ConnectionQualityChanged от сервера [код]
Суть: сервер сам считает качество (Excellent/Good/Poor/Lost) и рассылает ConnectionQualityInfo по всем участникам; SDK кладёт его в participant.connection_quality() и событие ConnectionQualityChanged. Client-side вычислений нет.
Где: `livekit/src/room/mod.rs:1672-1691`, `livekit/src/proto.rs:20-26`.
Для kiotalk: закрывает боль «нет индикатора качества связи» без своих RTT-зондов: показать бейдж на каждом участнике + свой. Блокеров нет (E2EE не влияет — сервер видит только транспорт, не контент). Цена: часы. Уточнить частоту апдейтов на сервере (вне скоупа этого репо).

### Выбор устройства вывода и горячее переключение: PlatformAudio [код]
Суть: `PlatformAudio` даёт перечисление devices (recording_devices/playout_devices с GUID, стабильными при hot-plug), set_playout_device/switch_playout_device — переключение вывода «на живую» (stop_playout → set device by GUID → init → start), выбор по GUID или индексу. Windows: WASAPI, «full device enumeration and selection supported».
Где: `livekit/src/platform_audio/mod.rs:100-102, 565-606, 795-1027` (switch_playout_device :976-1012).
Для kiotalk: вывод удалённых трёков идёт через ADM SDK; PlatformAudio позволяет кiotalk'у показать список устройств вывода и переключать без пересоздания комнаты. Согласовать с «обновлением устройств раз в 5 c» (сейчас kiotalk опрашивает сам). Цена: 1–2 дня + проверка, что ADM kiotalk'а и PlatformAudio — один и тот же экземпляр (reference-counted, :79-94). [гипотеза: смена playout-устройства не глушит текущее воспроизведение надолго — малый stop/start разрыв]

### Предпроверка устройств: AEC/NS/AGC доступность и состояние [код]
Суть: PlatformAudio: is_hardware_aec/agc/ns_available(), active_*_type(), configure_audio_processing(AudioProcessingOptions), set_echo_cancellation(enable, prefer_hardware) и т.п. — можно в лобби показать, доступна ли аппаратная обработка и включить/выключить до и во время звонка (SourceOptions меняются на лету: set_audio_options у NativeAudioSource).
Где: `livekit/src/platform_audio/mod.rs:1196-1400`, `libwebrtc/src/audio_source.rs:22-25`, `libwebrtc/src/native/audio_source.rs:72-78`.
Для kiotalk: лобби-предпроверка: устройства есть/нет, mic-индикатор kiotalk уже делает сам; аппаратные проверки — бонус. Практичнее для kiotalk: pre-connect проверка WASAPI-захвата остаётся своей. Цена: 1 день.

## Прочее / за рамками

### Полный список RoomOptions и TrackPublishOptions с дефолтами (что kiotalk не использует) [код]
RoomOptions (livekit/src/room/mod.rs:436-485): auto_subscribe=true; adaptive_stream=false; dynacast=false; e2ee (deprecated) → encryption: Option&lt;E2eeOptions&gt; {encryption_type, key_provider}; rtc_config; join_retries=3; sdk_options {sdk:"rust", version, other_sdks}; single_peer_connection=**true** (дефолт); connect_timeout=5 c; data_stream {max_payload_byte_length (дефолт 5 ГБ)}; publish_tracks: Vec&lt;(LocalTrack, TrackPublishOptions)&gt; — публикация вместе с join (минус round-trip'ы, при single PC уходит в JoinRequest; неудача любой → закрытие комнаты).
TrackPublishOptions (livekit/src/room/options.rs:129-188): video_encoding/audio_encoding: None (SDK сам посчитает по пресетам); video_codec=VP8; dtx=true; red=true; simulcast=true; simulcast_layers: None; source=Unknown; stream=""; preconnect_buffer=false; frame_metadata_features {user_timestamp, frame_id, user_data}; video_encoder=Auto; scalability_mode: None; degradation_preference: None.
Что kiotalk НЕ использует и что это даёт:
- simulcast=true (kiotalk: false) — доп. слои качества, см. раздел «Показ экрана».
- scalability_mode — SVC для VP9/AV1, см. «Показ экрана».
- degradation_preference — дефолт SDK уже MaintainResolution для экрана.
- dynacast — сервер снижает слои неиспользуемым зрителям (0.7.46 #1003, 0.9.5 ре-apply после renegotiation); полезен при включённом simulcast/SVC; на 1 vCPU — небольшая экономия аплинков, [гипотеза] для 3–10 участников несущественно.
- adaptive_stream — клиент уменьшает разрешение по видимому размеру; для «один экран на весь кадр» пользы мало.
- publish_tracks — экономия ~1-2 round-trip при подключении; с E2EE работает и без single PC (публикация обычным путём до возврата connect) [код: комментарий RoomOptions.publish_tracks :456-463].
- single_peer_connection — дефолт SDK; kiotalk выключил из-за коллизии fmtp; см. «Звук» (NACK только здесь для исходящих).
- dtx/red — см. «Звук».
- zero playout delay — см. «Показ экрана».
- **backup_codec в Rust SDK отсутствует** (grep по livekit — нет; это опция client-sdk-js) — фолбэк кодека реализован иначе: select_video_codec откатывает на VP8, если энкодер недоступен (options.rs:437-446).
- stream — группировка треков (у kiotalk один экран — не нужно).

### WARP (SPED + SNAP): быстрее установка соединения [док]
Суть: 0.8.4 — по умолчанию включён и согласуется с сервером: DTLS внутри STUN-пакетов (SPED) и SCTP-INIT внутри SDP (SNAP) — меньше round-trip'ов до первого медиа; на серверах без WARP — обычный DTLS/SCTP.
Где: changelog `livekit/CHANGELOG.md:666-676`.
Для kiotalk: сервер v1.13 — поддерживает ли WARP, проверять отдельно; эффект — быстрее подключение. Ничего включать не надо (клиентская сторона уже так).

### Аварийные завершения на Windows: главные фиксы после 0.12.0 и в 0.12.0 [док]
Суть: 0.12.0: (1) «intermittent abort on Windows»: пребилд собран с _HAS_EXCEPTIONS=0, std::runtime_error хранил указатель на временный буфер — dangling при развёртывании исключения; теперь сообщение владеется исключением; (2) abort в debug при пустом сообщении data-канала; (3) отмена незавершённых переговоров при закрытии комнаты — не утекают PC-фабрики/потоки/энкодеры. 0.9.1: фикс крэша на signaling-потоке при add_ice_candidate (use-after-free стека, deferred completion). 0.8.2: deadlock publisher-транспорта при параллельной переговорке.
Где: changelog `livekit/CHANGELOG.md:280-285, :574-584, :722`.
Для kiotalk: kiotalk на 0.12.0 — уже имеет эти фиксы (кроме NACK-патча 0.12.1). Полезно при разборе редких аварийных завершений Windows-клиента.

### Ошибки E2EE больше не роняют процесс [док]
Суть: 0.9.2: EncryptionError::Failed/DecryptionError::Failed несут reason и не abort'ят процесс — битый кадр data-трека/несовпадение ключа просто дропает кадр. 0.11.0: Handle out-of-range key indices gracefully.
Где: changelog CHANGELOG.md:482-486, :298.
Для kiotalk: расхождение ключей = потеря кадров без крэша; при смене общего ключа у части участников — «немое» видео/аудио, диагностировать по логам SDK.

### Прочее, одна строка
- RPC поверх data-каналов (livekit-rpc, таймаут ответа 15 c, RT 7 c) — для «текстовый чат»/управления, вне скоупа.
- Data streams v2 с прогрессом и total_length (0.10.0) — вне скоупа (чат).
- TokenRefreshed событие (0.7.26) — актуально при долгих сессиях с истекающим токеном; kiotalk'у токен живёт на комнату — не критично.
- MoveParticipant (protocol 15, 0.7.13) — перенос между комнатами, вне скоупа.
- docs/ADM_PROXY_DESIGN.md — дизайн аудио-устройств (set_playout_device, switch, thread-affinity ADM) — источник по PlatformAudio.
- examples/: screensharing, local_audio, play_from_disk, save_to_disk, encrypted_text_stream, platform_audio, wgpu_room, basic_room (перечисление/выбор аудиоустройств) — живые образцы API.

## Краткое резюме для kiotalk
1. **Обновить livekit до 0.12.1 — NACK для Opus при выключенном RED** («подводный звук»): в dual-PC NACK приходит зеркалированием серверного offer; полный эффект (исходящий микрофон) — только в single PC. См. «Звук → NACK для Opus» [код].
2. **Коллизия stereo=1 (single PC) в 0.12.1 не исправлена** — перед возвратом на single PC нужен спайк; альтернатива — повторить музейзинг NACK у себя в dual-PC (~50 строк). «Звук → Коллизия» [код].
3. **Индикатор качества связи готов из коробки**: RoomEvent::ConnectionQualityChanged от сервера (Excellent/Good/Poor/Lost) — часы работы. «UX просмотра» [код].
4. **Мгновенная смена экрана**: TrackPublished/Unpublished/set_subscribed в SDK применяются сразу; периодическая сводка kiotalk'а (2 c) — источник задержки «до 2 c». «Реакция на события» [код].
5. **Выбор и горячее переключение устройства вывода**: PlatformAudio.set_playout_device/switch_playout_device (WASAPI, GUID). «UX просмотра» [код].
6. **Аппаратного энкодера на Windows в SDK нет** (подтверждено build.rs для ровно нашей версии webrtc-sys 0.3.55); путь V8 — pre-encoded публикация стороннего NVENC/DX-энкодера. «Показ экрана» [код].
7. **SVC одной строкой** (`scalability_mode`) или один simulcast-слой — кандидаты для V6-спайка на VP9; учитывать CPU клиента и 1 vCPU сервера. «Показ экрана» [код].
8. **Реконнект SDK уже надёжный** (resume→SyncState→re-offer→доказанное восстановление, очередь мутаций, синтез disconnect'ов, права подписки обновляются) — kiotalk'овская сверка подписок раз в 2 с дублирует SDK. «Стабильность» [код].
9. **Пресеты битрейта SDK**: 1080p15 экран = 1.5 Мбит/с — 10 Мбит/с kiotalk сильно выше нужного, можно снизить нагрузку CPU энкодера. «Показ экрана» [код].
10. **E2EE-ротация ключей готова в SDK** (per-participant, ratchet, кольцо 16) — кандидат на «ключ комнаты + переключение при выходе участника». «Звук → E2EE» [код].
