# Element Call (element-hq/element-call)

**URL:** https://github.com/element-hq/element-call
**Лицензия:** AGPL-3.0 (двойная: LICENSE-AGPL-3.0 + LICENSE-COMMERCIAL). kiotalk проприетарный → только идеи/механизмы, не код.
**Стек:** TypeScript, React, Vite; медиа — LiveKit через собственный SDK-пакет `sdk/` в этом же репозитории (`@element-hq/matrixrtc-sdk`, зависимость livekit-client ^2.18.1, package.json:111); матричная часть — matrix-js-sdk (MSC4195 get_token / delegate_delayed_leave).
**Зрелость:** ~1031 звезда; последний коммит 2026-12-02 (ab8340e); активная разработка, прод в Element (app.element.io).
**Что это:** клиент групповых звонков Matrix (аудио+видео+показ экрана), медиа через LiveKit SFU, контент E2EE поверх транспортного шифрования LiveKit. Ключи E2EE доставляются по каналам Matrix, а не через SFU.
**Где клон:** C:\Users\kiortir\AppData\Local\Temp\opencode\lk-research\element-call (корень + src + **sdk** — вся логика LiveKit-клиента в sdk/src/media-backend/livekit; docs). matrix-js-sdk: ...\lk-research\matrix-js-sdk (src/matrixrtc — MembershipManager, delayed leave).
**Чем интересен kiotalk:** единственный изучаемый проект с E2EE поверх LiveKit в проде; сильно проработанные состояния соединения и UX обрывов; lk-jwt-service — Rust-сервис токенов с решением проблемы участников-призраков.

## Звук

### RED отключён из-за E2EE — та же боль, что в kiotalk; замены у них нет [код]
sdk/src/media-backend/livekit/livekitOptions.ts:90-92: `red: false` с комментарием: «disable red because the livekit server strips out red packets for clients that don't support it (firefox) but of course that doesn't work with e2ee». Element Call в E2EE-звонках живёт без RED — потерянные пакеты не восстанавливаются повторами. Собственной замены (форс-NACK и т.п.) в клоне не найдено.
Для kiotalk: подтверждает «подводный» звук как общую боль E2EE+LiveKit; готового ответа у Element Call нет. Путь kiotalk (livekit 0.12.1: negotiate NACK for Opus при выключенном RED) остаётся правильным. Цена: уже запланировано обновлением SDK.

### Аудио показа экрана: обработка речи выключена полностью [код]
sdk/src/media-backend/livekit/publishOptions.ts:63-80: `screenShareCaptureOptions` для звука показа — `autoGainControl: false, noiseSuppression: false, voiceIsolation: false`; комментарий: «No echo cancellation: it would cancel the other members' voices out of the shared audio» (эхоподавление заглушило бы голоса участников, идущие в колонках шарящего).
Для kiotalk: системный звук вне скоупа, но механика пригодится при его появлении: у звука показа отключать обработку речи — иначе она портит музыку/видео. Цена: строки.

### DTX включён, audioPreset music, stopMicTrackOnMute: false [код]
sdk/src/media-backend/livekit/livekitOptions.ts:88-100: `dtx: true`, `audioPreset: AudioPresets.music`, `stopMicTrackOnMute: false`, `forceStereo: false`; там же 138: `webAudioMix: false`.
Для kiotalk: kiotalk сознательно выключил DTX (решение A2) — Element Call идёт противоположным путём (дефолт LiveKit). Новой информации для пересмотра A2 не даёт; расхождение осознанное с обеих сторон.

### Звуковая индикация событий: «чужой показ начался», вход/выход, рука [код]
src/room/CallEventAudioRenderer.tsx:40-42, 80-88: на событие `newScreenShare$` (появление чужого показа) проигрывается звук screenshareStarted; там же остальные события звонка. Каталог звуков src/sound/: join_call, left_call, raise_hand, screen_share_started, end_talk, start_talk_local, call_timeout, call_declined, ringtone — каждый в mp3+ogg (листинг каталога). Отдельные аудио-рендереры для реакций и звонка (ReactionAudioRenderer.tsx, RingingAudioRenderer.tsx в src/room/).
Для kiotalk: звук «экран начался» решает «не понял, что кто-то начал показ» — в kiotalk это событие `TrackPublished(source=Screenshare)` в цикле событий. Цена: часы + подбор/запись звуков (полдня).

## Показ экрана

### Simulcast показа — только если админ задал слои в конфиге [код]
sdk/src/media-backend/livekit/livekitOptions.ts:74-85: `screenShareSimulcastLayers` строится только из `media_quality.screen_share.simulcast_layers` (конфиг хоста); не задано — поле не выставляется вовсе, при том что `simulcast: true` (строка 94) относится к камере. Слой = {height, bitrate, framerate?} → VideoPreset(width = 16:9 от height, height, bitrate, framerate). У камеры слои по умолчанию [h180, h360] (строки 62-64).
Для kiotalk: подтверждает, что simulcast показа в LiveKit требует явных слоёв; схема «массив {height, bitrate}» — простой способ дать зрителям с разным каналом разные слои. Переносить осторожно: программное кодирование VP9 в 3 слоя съест CPU (сначала V8 — аппаратный кодировщик, или выборочная подписка). Наличие `screen_share_simulcast_layers` в Rust SDK 0.12 не проверено. Цена: дни.

### Настройки качества показа: конфиг хоста + скрытые dev-настройки, один сборщик [код]
src/room/InCallView.tsx:822-864 (`captureSettings`): показ — resolution {width = round(max_resolution*16/9), height = max_resolution, frameRate = max_framerate ?? 30}, maxBitrate, maxFramerate, codec — из dev-настроек (advancedScreenShare) или конфига `media_quality.screen_share.max_resolution` (InCallView.tsx:835-854). Всё качество собирается в одном месте и отдаётся SDK при входе.
Для kiotalk: эквивалент уже есть (share/capture.rs + env-переключатели). Отличие: частота кадров и битрейт задаются раздельно и независимо; динамического выбора кодика/разрешения «на лету» у них нет. Ничего нового.

### Против «рваного» качества у слабого зрителя: adaptiveStream + dynacast; для показа это не работает без слоёв [код]
sdk/src/media-backend/livekit/livekitOptions.ts:120-124: `adaptiveStream: true` (качество подписки снижается по размеру плитки), `dynacast: true` (сервер понижает ненужные слои). Оба работают только при наличии simulcast-слоёв; для показа по умолчанию слоёв нет → рваное качество у слабого зрителя остаётся и у Element Call.
Для kiotalk: подтверждение, что даже единственный крупный прод с E2EE не решил проблему качества показа для слабых каналов — kiotalk (один слой) не уникален. Возможный шаг вперёд для kiotalk: один служебный слой пониженного разрешения для показа. Уровень: гипотеза по архитектуре LiveKit (проверка на стенде).

## Стабильность подключения

### Машина состояний участия: reconnecting только после connected, с причиной [код]
sdk/src/participationState.ts:18-42: агрегация membership (Matrix) и media (LiveKit) в одно состояние: left → failed (поглощающее, не сбрасывается) → failed membership → ошибка медиа; `reconnecting` присваивается только если уже был `connected`, иначе `connecting`; причина: `"media"` если LiveKit не Connected, иначе причина membership. Комментарий: «connected» требует обеих связей (Matrix + медиа), «connected once» отслеживается здесь.
Для kiotalk: плоский `ConnectionStateChanged` стоит разделить на «ещё не подключились» и «потеряли после подключения» — ретраи и UI разные. Цена: день.

### «Притворяемся отключёнными»: заглушка вместо замороженного кадра, свой тост [код]
src/state/CallViewModel/CallViewModel.ts:694-695, 752: `reconnecting$` из состояния участия передаётся в медиа-вьюмодели как `pretendToBeDisconnected$`; src/state/media/RemoteUserMediaViewModel.ts:60-70: на время переподключения удалённое медиа прячется (заглушка «нет сигнала»); src/room/InCallView.tsx:523: у экрана звонка свой «reconnecting» тост, баннер homeserver-синхронизации на этом экране отключён. Кнопки «переподключиться» не найдено — переподключение полностью автоматическое.
Для kiotalk: kiotalk при обрыве показывает последний кадр/звук — паттерн «заглушка вместо заморозки» снижает путаницу «люди зависли». Цена: день-два.

### Два разных обрыва — два разных UI: homeserver sync vs медиа [код]
src/DisconnectedBanner.tsx:26-31 + src/ClientContext.tsx:346-387, 450: флаг `disconnected` баннера — отвалившийся sync-цикл Matrix с grace-периодом (src/config/ConfigOptions.ts:185: «Grace period in milliseconds to wait before reporting the sync loop as disconnected»); обрыв LiveKit-медиа показывается своим тостом (см. выше); баннер в шапке — src/Header.tsx:34-44, 56.
Для kiotalk: принцип «разные причины обрыва → разные сообщения» применим к kiotalk напрямую (например «связь с сервером потеряна» vs «восстанавливаем медиа»). Цена: часы.

### Классификация ошибок LiveKit при входе: 503 и 200(!) = «нет мест», 404 = «комнаты нет», таймаут отдельно [код]
sdk/src/media-backend/livekit/Connection.ts:345-371: коды ConnectionError → типы ошибок: 503, **200** и 429 → `InsufficientCapacityError` (комментарий: LiveKit отдаёт 503 при лимите треков — ссылка на pkg/service/rtcservice.go#L171, 200 «yes, really» при лимите участников, 429 в LiveKit Cloud); 404 → `SFURoomCreationRestrictedError` — «комнаты нет, и создание ограничено» (режим с auto_create off, комментарий 358-361: «Only authorized users can create rooms... done by the auth jwt service»); таймаут peer connection → `PeerConnectionTimeoutError`. Отдельно: Firefox за прокси ломает первый WebSocket через HTTP/2 — один повторный connect (Connection.ts:401-416).
Для kiotalk: готовая таблица «код → смысл → текст пользователю» для клиента; для сервиса ссылок — подтверждение модели «комнаты создаёт сервис, auto_create off» (у kiotalk так же). Цена: часы.

### Полный лог жизненного цикла треков — чтобы разбирать жалобы [код]
sdk/src/media-backend/livekit/Connection.ts:192-297: на каждое событие комнаты (участник вошёл/вышел; трек опубликован/отписан/подписан/приглушён; состояние потока; статус шифрования с `encrypted=`; ошибки шифрования) — однострочный info-лог с identity и trackSid. Комментарий 192-196: лог нужен, чтобы по жалобе (rageshake) восстановить, что плитка «должна была» показывать. Комментарий 200-204: «если публикует зашифрованно, а клиент считает трек незашифрованным — криптор обходится и декодер получает шифротекст (слышно как громкие щелчки)»; 256-262: ошибки шифрования = брошенные кадры (нет/неверный ключ).
Для kiotalk: дешёвый и очень ценный механизм для «почему я не вижу экран»: журнал сразу отвечает, дошёл ли трек до подписки и был ли зашифрован. В kiotalk события уже есть — цена: день на формат лога.

### Политика переподключения дефолтная; свой паттерн — желаемое состояние публикаций отдельно [код]
sdk/src/media-backend/livekit/livekitOptions.ts:136: `reconnectPolicy: new DefaultReconnectPolicy()` (параметры попыток — внутри livekit-client, в клоне чисел нет); 135-137: `stopLocalTrackOnUnpublish: true`, `disconnectOnPageLeave: true`. Ключевое: sdk/src/media-backend/livekit/Publisher.ts:34 — «What the host asked to publish, kept across publishers for a reconnection»: запросы на публикацию хранятся отдельно от publisher-а и переприменяются после пересоздания соединения; Publisher.ts:267-274: при возобновлении публикаций явно резюмятся приостановленные upstream-треки («Enabling a track does not resume an upstream that was paused while it was already enabled»).
Для kiotalk: прямой кандидат против «после переподключения подписки/публикации восстанавливаются не всегда»: хранить желаемое состояние (что публикую, какой экран смотрю) отдельно от фактического и сводить по событию `Reconnected`, а не таймером раз в 2 с. Цена: 1-2 дня.

### Ключи E2EE: три режима; per-participant ключи с ratchet-кольцом 256 [код]
sdk/src/media-backend/livekit/KeyProvider.ts:17-37: NONE → провайдера нет; SHARED_KEY (пароль из URL) → `ExternalE2EEKeyProvider`; PER_PARTICIPANT → `MatrixKeyProvider`. MatrixKeyProvider.ts:15-45: `BaseKeyProvider({ ratchetWindowSize: 10, keyringSize: 256 })`; ключи приходят потоком MediaKey {key, index, participantId} из Matrix, импортируются через HKDF и отдаются LiveKit с привязкой к participantId. Выбор режима: пароль в URL → SHARED_KEY; иначе если в комнате включено шифрование → PER_PARTICIPANT (src/e2ee/sharedKeyManagement.ts:102-113). Что происходит с ключом при уходе участника: ротация в EncryptionManager matrixrtc-sdk — в клоне не дочитано (см. «не удалось проверить»).
Для kiotalk: kiotalk — SHARED_KEY-эквивалент. Per-participant ключи сильнее по безопасности (уход участника → остальные ключи не утекают), но доставка через to-device Matrix для kiotalk недоступна (нет homeserver) — перенос возможен только через свой сервис/канал данных, недели; при доверенном сервере kiotalk выигрыш ограничен. Ratchet-параметры (ratchetWindowSize 10, keyringSize 256) выставляются в KeyProviderOptions Rust SDK за минуты, но при одном общем ключе без ротаций пользы мало.

### Delayed leave (MSC4140): «пропал» ≠ «ушёл» — отложенный выход через 8 с, продление каждые 5 с [код]
matrix-js-sdk (клон) src/matrixrtc/MembershipManager.ts:494-507: клиент заранее создаёт в homeserver отложенное событие выхода: `delayedLeaveEventDelayMs` по умолчанию **8 000 мс**, продление (RestartDelayedEvent) каждые `delayedLeaveEventRestartMs` **5 000 мс** с локальным таймаутом 2 000 мс (строки 506-507). Пока клиент жив — событие никогда не срабатывает; при падении без выхода homeserver сам через 8 с отправляет leave — участник не висит призраком. Осознанный уход — немедленное SendScheduledDelayedLeaveEvent (строки 535-541). Мембершип «sticky» 60 минут (строки 111-115). Схема-автомат — комментарии 66-109; сценарий «delay id пропал (сервер уже выполнил leave)» → повторный join с нуля (строки 134-142).
Для kiotalk: у kiotalk аналога нет — потерявший связь виден до истечения departure grace LiveKit. В модели kiotalk то же делает **свой сервис ссылок**: job на участника с TTL, клиент продлевает (heartbeat), сервис по истечении кикает участника из LiveKit через RoomService. Серверный образец — lk-jwt-service (см. «Прочее»). Цена: 2-4 дня.

## Реакция на события

### Всё событийно: rxjs-поведения поверх RoomEvent, таймерных свёрок подписок нет [код]
Логика треков/участников — sdk/src/media-backend/livekit/ (LivekitMediaTrack.ts, LivekitMemberMedia.ts, Publisher.ts, ConnectionMap.ts): BehaviorSubject-потоки от RoomEvent livekit-client, UI подписан на потоки; авто-подписка LiveKit включена (adaptiveStream). Периодических свёрок «свести подписки» не найдено.
Для kiotalk: свёрка подписок таймером раз в 2 с — причина «прежний экран идёт до 2 с». Паттерн Element Call: реагировать на TrackPublished/Unpublished немедленно, желаемое состояние держать декларативно; таймер оставить страховкой. Цена: день.

### Появление чужого показа: событие → звук + автоматическая раскладка со spotlight-плиткой [код]
src/room/CallEventAudioRenderer.tsx:80-88: `newScreenShare$` → звук; раскладки собираются из потоков медиа в state/CallViewModel (типы: grid | spotlight-landscape | spotlight-portrait | spotlight-expanded | one-on-one desktop/mobile — src/state/CallViewModel/CallViewModel.test.ts:114-203, spotlight — массив id плиток); показ экрана занимает spotlight-плитку автоматически (src/tile/SpotlightTile.tsx:146-165 — отдельные элементы для своего и чужого показа).
Для kiotalk: у kiotalk «Смотрю» ручной; минимальный перенос — «кто-то начал показ и никто не смотрит → авто-выбрать этот экран». Цена: часы.

### Устройства: выдёргивание — прогрессирующее смягчение ограничений вместо отказа [код]
sdk/src/LocalMedia.ts:165-222: при открытии устройств точный запрос к исчезнувшему устройству даст OverconstrainedError → попытки по цепочке: как просили → снять «exact» с камеры → снять с микрофона → снять с обоих (`attempts`, 195-207; `relaxed`: deviceId exact → ideal, 209-217) — «запомненный выбор оказался выдернут» открывается на другом устройстве, второе устройство сохраняется. Отдельно (src/state/MediaDevices.ts:180-190): временные списки enumerateDevices игнорируются — «keep the current device selected until we get a more accurate enumerateDevices»; виртуальный «дефолтный» выход добавляется для случаев «Bluetooth-гарнитура сменила профиль» (260-272). Тесты сценариев: «lets go of a device switch whose device is unplugged» (src/components/MediaMuteAndSwitchButton.test.tsx:622-650), «A camera that is unplugged and plugged back in during a call» (src/state/MuteStates.test.ts:207).
Для kiotalk: у kiotalk обновление устройств опросом раз в 5 с; при пропаже выбранного устройства поведение не определено. Переносимые идеи: (1) пропавшее устройство → открыть источник на другом, не роняя второй источник; (2) не мигать выбором на временных списках устройств (в Windows тоже бывают транзиентные списки WASAPI при переключении устройств). Цена: 1-2 дня.

## UX просмотра

### Индикатор статистики — только dev-пилюля, без порогов и цветов [код]
src/RTCConnectionStats.tsx:28-34 («This is only used in developer mode for debugging purposes»), 67-128: пилюля показывает аудио — jitter в мс; видео — fps, размер кадра (frameWidth×frameHeight), `qualityLimitationReason` (показывается, если != "none" — причина, по которой кодек режет качество), по клику — модалка с полным JSON RTC-статистики. Порогов/цветов нет. Пользовательского индикатора качества связи **не найдено** (обработчиков ConnectionQuality в src нет) — вместо него тост переподключения.
Для kiotalk: готовый набор «что показывать в дебаг-пилюле»: jitter / fps / размер кадра / qualityLimitationReason — перенос в debug-панель kiotalk: день.

### Горячие клавиши: m — микрофон, v — камера, space — push-to-talk, 1–9 — реакции, h — рука, escape — назад [код]
src/useCallViewKeyboardShortcuts.ts:75-81 (список в документации хука): toggleAudio на (m), toggleVideo на (v), push-to-talk на (space) — «setAudioEnabled», реакции на (1,2,3,...), рука на (h), escape — onBackButtonPressed (переход в PiP нативного приложения). Слушаются на корневом элементе, чтобы два звонка на одной странице не мешали друг другу; нажатия в диалогах и полях ввода игнорируются (`focusIsClaimed`, 29-51). Работает и в лобби (LobbyView.tsx:99), и в звонке (InCallView.tsx:404).
Для kiotalk: mute по клавише + push-to-talk по space (удержание) — дешёвый UX-выигрыш; фильтрация «не перехватывать, когда печатает» обязательна. Цена: часы-день.

### useWakeLock: экран не гаснет в звонке, с переподхватом при возврате видимости [код]
src/useWakeLock.ts:11-50: Screen Wake Lock запрашивается на входе и повторно на `visibilitychange → visible` («The lock is automatically released whenever the window goes invisible»), снимается на размонтировании; отсутствие API — молча.
Для kiotalk: эквивалент на Windows — `SetThreadExecutionState(ES_DISPLAY_REQUIRED)` при входе в комнату и сброс при выходе. Цена: часы.

## Прочее / за рамками

### lk-jwt-service (element-hq/lk-jwt-service): делегированный отложенный уход — готовый чертёж анти-призраков для сервиса ссылок kiotalk [код]
Клон: ...\lk-research\lk-jwt-service (Rust, axum; AGPL/коммерческая двойная — только идеи). Роуты: `/get_token`, `/sfu_webhook`, `/healthz`, `/_matrix/app/v1/ping` + CS-API варианты (src/handler.rs:1355-1367). Вебхуки SFU (livekit_api::webhooks::WebhookReceiver, handler.rs:22) маршрутизируются в job по ключу (room, identity) (delayed_event_manager.rs:121-135). На каждого участника — актор-FSM «DelayedEventJob» (delayed_event_manager.rs:6-8): состояния WaitingForInitialConnect → Connected → Disconnected/Aborted/Replaced; в Connected по входе запускается таймер отложенного события и ActionRestart при каждом продлении; в Disconnected по входе — выполнить leave и уведомить (UML-схема в комментариях 692-759). События: ParticipantConnected / ParticipantDisconnectedIntentionally / ParticipantConnectionAborted / DelayedEventReset / DelayedEventTimedOut / DelayedEventNotFound / **SfuParticipantGone** (85-97: «a Connected participant can no longer be found on the SFU — indicating a missed disconnect webhook»). Поиск участника pull-based (фаза 1) + периодический sanity check (фаза 2), отключаемый при интервале 0 (218-221, 280-290); интервал — `LIVEKIT_SANITY_CHECK_INTERVAL_SECONDS`, 0 = выключено (src/config.rs:23-28, 248-258). Также в конфиге: LIVEKIT_KEY[_FROM_FILE]/LIVEKIT_SECRET, redis_url, app-service токены, `can_update_own_metadata`, переопределения CS-API URL (config.rs:17-53).
Для kiotalk: модель та же — сервис ссылок держит job на каждого участника: подтверждение входа (participant_connected вебхук или pull-lookup), продление клиентом (heartbeat/перезапуск таймера), по истечении — кик из LiveKit от имени сервиса; sanity-сверка «участник ещё на SFU?» ловит пропущенные вебхуки. Сервер kiotalk с 1 vCPU потянет (актор = таймер + запись в SQLite). Цена: 2-4 дня.

### lk-jwt-service: комната должна существовать до входа (auto_create off) [код]
element-call sdk Connection.ts:355-362 (комментарий 358-361): 404 при connect означает режим «создавать комнаты может только авторизованный (JWT-сервис)» — случайные подключения не плодят комнаты. В lk-jwt-service тесты фиксируют expect_create_room (handler_tests.rs:2381+).
Для kiotalk: kiotalk уже создаёт комнаты сервисом ссылок (empty_timeout 300) — направление совпадает; ничего менять не надо, но полезно знать, что LiveKit без auto_create отдаёт именно 404, и клиент должен показать «комната недоступна», а не «ошибка». Цена: строки в обработке ошибок клиента.

### Реакции (эмодзи-анимации поверх сетки) [код]
src/reactions/ (ReactionsReader.ts:29 — привязка к RTCMember; ReactionsOverlay.tsx; ReactionAudioRenderer.tsx — звук реакции). Транспорт доставки не дочитан.
Для kiotalk: вне скоупа — упомянуто одной строкой по правилам БРИФА.

## Краткое резюме для kiotalk
- Желаемое состояние публикаций/просмотра хранится отдельно от publisher-а и переприменяется после реконнекта — лекарство от «восстанавливаются не всегда» — «Стабильность: Политика переподключения».
- Отложенный уход участника: клиент продлевает отложенное leave каждые 5 с, срабатывает через 8 с тишины; серверный аналог в lk-jwt-service (FSM + вебхуки + sanity check) — «Стабильность: Delayed leave», «Прочее: lk-jwt-service».
- Машина состояний: reconnecting только после connected, с причиной; failed поглощает — «Стабильность: Машина состояний».
- Во время reconnecting — заглушка вместо замороженного кадра + свой тост; homeserver-обрыв показывается другим баннером — «Стабильность: Притворяемся отключёнными», «Два разных обрыва».
- Лог жизненного цикла треков с identity+sid+encrypted для разбора жалоб; E2EE-рассинхрон слышен как щелчки — «Стабильность: Полный лог».
- Маппинг кодов LiveKit при входе: 503/200(!)/429 = нет мест, 404 = комнаты нет, таймаут отдельно — «Стабильность: Классификация ошибок».
- RED при E2EE выключен и у Element Call; замены нет → путь kiotalk (NACK в livekit 0.12.1) подтверждён продом — «Звук: RED отключён».
- Simulcast показа только при явных слоях {height, bitrate}; даже этот прод живёт с одним слоем по умолчанию — «Показ экрана: Simulcast», «adaptiveStream + dynacast».
- Устройства: при пропаже выбранного — прогрессирующее смягчение ограничений (exact → ideal) вместо отказа; транзиентные списки устройств игнорируются — «Реакция на события: Устройства».
- Мелочи UX: звук «экран начался» (TrackPublished), горячие клавиши m/v/space-PTT/h, wakeLock; dev-пилюля jitter/fps/кадр/qualityLimitationReason — «Звук: Звуковая индикация», «UX просмотра».
