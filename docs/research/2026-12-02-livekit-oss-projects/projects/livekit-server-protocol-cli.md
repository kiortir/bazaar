# LiveKit Server + Protocol + CLI (livekit/livekit, livekit/protocol, livekit/livekit-cli)

**URL:** https://github.com/livekit/livekit, https://github.com/livekit/protocol, https://github.com/livekit/livekit-cli
**Лицензия:** Apache-2.0 (файлы LICENSE в корне всех трёх клонов)
**Стек:** Go (сервер и CLI), Protocol Buffers (протокол сигналинга)
**Зрелость:** upstream LiveKit, очень активен. Последний коммит в клоне livekit-server — 2026-12-02; последний релизный тег upstream — v1.13.11 (проверено по GitHub API 2026-12-02). Значит клоны main практически совпадают с линией v1.13.x, которая стоит на проде kiotalk — отличия только последние дни коммитов.
**Что это:** официальный self-hosted SFU LiveKit: сигналинг по WebSocket (protobuf), комната, маршрутизация RTP-пакетов между участниками, управление подписками и качеством. Протокол — набор .proto (модели, сигналинг, комнаты, вебхуки). CLI — утилита `lk` (livekit-cli): вход в комнату участником-ботом, публикация файлов, нагрузочные тесты, управление комнатами через RoomService.
**Где клон:** `C:\Users\kiortir\AppData\Local\Temp\opencode\lk-research\livekit-server` (корень + pkg, cmd, deploy, docs); `...\protocol` (корень + protobufs + livekit (сгенерированный Go) + signalling); `...\livekit-cli` (полный: pkg, cmd).
**Чем интересен kiotalk:** kiotalk работает на self-hosted LiveKit v1.13.x на слабом VPS (1 vCPU / 2 ГБ) за nginx. Настройки сервера, жизненный цикл участника, поведение SFU при нехватке канала, протокол подписок и диагностика через CLI — прямые рычаги качества звука/показа экрана и стабильности kiotalk.

Примечание к структуре: помимо пяти обязательных категорий ниже добавлены разделы «Настройки сервера», «Протокол», «SFU изнутри», «CLI и диагностика» — находки в них продублированы по смыслу в пяти категориях, чтобы другие агенты могли собирать итоги по своим заголовкам.

## Настройки сервера (config-sample.yaml + pkg/config + pkg/rtc/config.go)

### Дефолты, важные для слабого VPS [код]
Значения по умолчанию из кода (`pkg/config/config.go:628-729`, `pkg/rtc/config.go:84-92`, `pkg/sfu/receiver_base.go:60-66`, `pkg/sfu/streamallocator/streamallocator.go:201-212`):
- `packet_buffer_size_video: 500`, `packet_buffer_size_audio: 200` — размер буфера пакетов в SFU для NACK (видео/аудио). Аудио-буфер в packets: при 50 пкт/с это 4 секунды истории для ретрансмиссий.
- `pli_throttle`: low 500ms, mid 1s, high 1s — минимальная пауза между PLI/FIR к издателю. Конфиг kiotalk (100/200/200 мс) агрессивнее дефолта в 3–5 раз: быстрее восстанавливает картинку, но при потерях больше битрейта и CPU.
- `congestion_control`: enabled=true, allow_pause=**false** (в текущем main; комментарий в config-sample.yaml:132-146 описывает allow_pause как средство не давать SFU останавливать треки при congestion), use_send_side_bwe=false.
- `room`: auto_create=true, empty_timeout=300 с, departure_timeout=20 с, max_participants=0 (без предела).
- `rtc.tcp_port: 7881`, UDP `port_range_start/end: 50000/60000`, `use_external_ip: false` по умолчанию (kiotalk включил).
- `limit.num_tracks`: «defaults to 400 tracks in & out per CPU, up to 8000» (config-sample.yaml:460) — на 1 vCPU это 400 треков суммарно (публикация+подписка), для 10 участников с экранами хватает с запасом.
- Активность спикеров (`audio`): active_level 30, min_percentile 40, update_interval 500ms, smooth_intervals 4 (config-sample.yaml:343-357) — это то, что кормит `ActiveSpeakersChanged` в kiotalk: обновление раз в 500 мс, сглаживание по 4 отсчётам.
- `use_mdns: true` по умолчанию, и комментарий там же (config-sample.yaml:215-217): «when enabled, it will impact performance since each PeerConnection will process the same mDNS message independently» — на слабом VPS можно выключить (`use_mdns: false`), минусы только в приватности локальных имён хостов.
- `udp_port` (мукс) вместо диапазона: комментарий config-sample.yaml:91-95 — «To maximize system performance, we recommend using a range of ports greater or equal to the number of vCPUs». На 1 vCPU один-два порта мукса (`udp_port: 7882-7884`) уменьшают число сокетов и системных вызовов против диапазона 50000–60000, где у каждого PeerConnection свой сокет. Но batch_io (merge write-сисколлов) работает только с муксом (`pkg/service/roommanager.go:549-551` + mediatransportutil `webrtc_config.go`: `rtcConf.BatchIO.BatchSize > 0` добавляет batch write только при `UDPPort.Valid()`), то есть с диапазоном портов, как у kiotalk, эта оптимизация не включается.

Для kiotalk: самое дешёвое — вернуть pli_throttle к дефолту или mid/high 500мс–1с (меньше лишних keyframe-штормов на слабом CPU), выключить use_mdns; udp-мукс — вариант при профилировании CPU. Цена: правка yaml, минуты.

### TURN: встроенный и его квоты [код]
`turn:` в config-sample.yaml:359-416 и `pkg/config/config.go:699-705`: встроенный TURN/TLS, `tls_port` (по умолчанию 5349; «if not using a load balancer, this must be set to 443»), `udp_port` (3478; рекомендовано 443), relay-диапазон, TTL креденшелов 300 с (кап 24 ч), `per_user_relay_allocation_limit` (по умолчанию 12 — защита от исчерпания relay-портов одним участником), `external_tls` для L4-балансировщика, `proxy_protocol` для прокси, скрывающего адрес клиента. Также deny/allow CIDR-списки.

Для kiotalk: TURN уже поднят (tls 5349, udp 443, relay 30000–40000). Полезно знать: QUIC/HTTP3 перед 443/UDP не должен конфликтовать с TURN-UDP; `external_tls` не нужен (TLS терминируется самим LiveKit). Ничего менять не требуется.

### Node limits и защита от перегруза [код]
config-sample.yaml:457-488 + `pkg/config/config.go:682-695`: лимиты треков на CPU (см. выше), `bytes_per_sec` (~10 Гбит/с), `subscription_limit_video/audio` (сколько треков один участник может держать в подписке; превышение — подписки ждут), лимиты метаданных/атрибутов, `signal_message_size_limit` 2 МиБ, `max_api_request_body_size` 10 МиБ. Отдельно `node_selector` (config-sample.yaml:437-455): для одного узла не важен, но `sysload_limit 0.9` показывает, что сервер сам считает свою загрузку (обновление статов раз в 2 с, `pkg/config/config.go:622-626`).

Для kiotalk: при 3–10 участниках лимиты не задеваются (10 экранов по 1 слою + 10 аудио ≈ 100 треков подписки на комнату в пике). Настраивать нечего, но полезно для диагностики «почему подписка не создаётся» — смотреть `subscription_limit_*`.

## Звук

### RED на downtrack сервером (active_red_encoding) [код]
В config-sample.yaml:356-357 и `pkg/sfu/receiver_base.go:70-83`: настройка `audio.active_red_encoding` — «enable red encoding downtrack for opus only audio up track». То есть сервер может сам добавлять RED-повторы в аудио, которое отдаёт подписчикам, если издатель шлёт чистый opus. По умолчанию выключено (`DefaultAudioConfig` в receiver_base.go:79-83 не ставит ActiveREDEncoding).
Для kiotalk: при E2EE клиентский RED выключен (известная боль «подводного звука»). Серверный RED downtrack был бы частичным ответом, но взаимодействие RED с E2EE в клиенте не проверено: RED несёт избыточные копии payload, а при E2EE шифруется уровень кадров — как расшифровка уживается с RED-блоками, из кода сервера не следует [гипотеза]. Дешёвый спайк: включить `active_red_encoding: true` и послушать при потерях (искусственные потери на тестовом стенде — tc/netem; у сервера и CLI флага «потери» нет — не найдено). Цена: одна строка конфига + тест-часы.

### Активность спикеров — серверная, с порогом и сглаживанием [код]
`audio.active_level 30` (0–127, где 0 громче всего), `min_percentile 40`, `update_interval 500ms`, `smooth_intervals 4` (config-sample.yaml:343-357). Сервер сам вычисляет «кто говорит» по audio level из RTP и рассылает SpeakersChanged.
Для kiotalk: kiotalk уже использует `ActiveSpeakersChanged`. Если индикатор «говорящего» дёргается, можно поднять smooth_intervals/update_interval на сервере — без правок клиента. Цена: конфиг, минуты.

### Подавление перегруза звука на входе SFU не найдено
Серверной обработки аудио (шумодав/AEC) нет — она и невозможна с E2EE (см. BRIEF). Не найдено и не нужно.

### NACK для opus в SDP — серверная сторона уже готова [код]
Сервер в publisher-ответе всегда предлагает RTCP feedback NACK для аудио (`pkg/rtc/config.go:176-178, 209-212` — `{Type: TypeRTCPFBNACK}` в Audio RTCP feedback). То есть фикс «Negotiate NACK for Opus» из livekit 0.12.1 лежит в клиенте SDK: клиент должен запросить NACK в своём offer, потому что answer сервера не может добавить больше, чем было в offer. Серверные буферы для аудио-ретрансмиссий — 200 пакетов ≈ 4 с (см. SFU).
Для kiotalk: подтверждает, что путь «обновить Rust SDK до 0.12.1» — правильный для лечения «подводного» звука; сервер менять не нужно.

### Звук при E2EE: что может и что не может сервер [код+гипотеза]
SFU пересылает зашифрованные кадры без доступа к содержимому, поэтому серверные улучшения звука, требующие понимания payload (транскодинг, пересборка FEC), при E2EE невозможны. На уровне RTP сервер всё же может: пересылать NACK-ретрансмиссии из буфера (NACK работает с зашифрованными пакетами — это уровень RTP) и добавлять RED-кодировку на downtrack (`audio.active_red_encoding`, config-sample.yaml:356-357; audio/red по умолчанию в списке включённых кодеков, pkg/config/config.go:668). Взаимодействие серверного RED downtrack с E2EE-клиентом не проверено — при E2EE libwebrtc шифрует кадры до пакетизации, и как RED-избыточность ведёт себя с расшифровкой в клиенте kiotalk, из кода сервера не следует [гипотеза].
Для kiotalk: главный рычаг против «подводного звука» — обновление Rust SDK до 0.12.1 (NACK для opus); спайк серверного RED — опциональный эксперимент «одна строка конфига + тест с потерями».

## Показ экрана

### Выбор слоёв экранного шеринга по измеренным размерам [код]
Коммит в клоне от 2026-12-02: «rtc: pick screen share layers from the sizes measured in the video (#5127)» (git log livekit-server). Свежая доработка: слои для screenshare выбираются по фактически измеренным размерам видео.
Для kiotalk: сигнал, что upstream активно улучшает именно screenshare-путь; конкретные детали лучше смотреть после стабилизации. [код] (только заголовок коммита; код не разбирался).

### Динамическая пауза видео при congestion (для экранов это важно) [код]
`congestion_control.allow_pause` (config-sample.yaml:130-136): «in the unlikely event of highly congested networks, SFU may choose to pause some tracks in order to allow others to stream smoothly». В текущем main по умолчанию false (`pkg/config/config.go:646`). Когда включено, SFU может поставить трек на паузу (StreamState PAUSED), а клиенты получают `StreamStateUpdate` (livekit_rtc.proto:503-505: «used to notify when any of the streams were paused due to congestion»).
Для kiotalk: зритель с узким каналом сегодня получает «рваное» качество единственного слоя экрана. Пауза SFU решает конфликт канала между аудио и видео (см. «Как SFU защищает звук» в разделе SFU). kiotalk может использовать событие `StreamStateUpdate` (SDK должен пробрасывать) как «экран приостановлен из-за сети» — готовый сигнал для UX вместо собственных догадок. Цена: проверка поддержки в Rust SDK (событие track stream state), дни.

## Стабильность подключения

### Жизненный цикл участника: когда он «исчезает» из комнаты [код]
Состояния `ParticipantInfo.State` — JOINING/JOINED/ACTIVE/DISCONNECTED (protocol/protobufs/livekit_models.proto:142-152). При уходе сервер шлёт всем `ParticipantUpdate` со state=DISCONNECTED, и комната удаляет участника (`pkg/rtc/room.go:1290-1293`). Когда участник считается отвалившимся:
- Обрыв сигнального WS при живом ICE: участник НЕ закрывается — `HandleSignalSourceClose` закрывает его только если ICE так и не подключился (`pkg/rtc/participant.go:1100-1106`).
- Отказ транспорта: ICE-состояния по таймерам LiveKit — `iceDisconnectedTimeout = 10 s` (disconnected → failed), `iceFailedTimeout = 5 s`, суммарно 15 с от потери связи до констатации failure (`pkg/rtc/transport.go:82-84`; keepalive ICE раз в 2 с, :85). По событию `OnFailed` вызывается `onAnyTransportFailed` (`participant.go:2109-2111`): сервер шлёт клиенту leave-запрос с «resume»-семантикой, закрывает сигнальное соединение и запускает таймер `disconnectCleanupDuration = 5 s` (participant.go:80); по истечении — Close(true, PeerConnectionDisconnected) (participant.go:2926-2946). Для миграции таймер может ждать до 75 с (`disconnectMigrationWaitMax`, participant.go:81) — cloud-сценарий.
- Итого полный «льготный период» видимости отвалившегося участника в комнате ≈ 10+5+5 = ~20 с после фактической потери связи (10 с до ICE disconnected + 5 с до failed + 5 с cleanup) — цифра совпадает с наблюдением kiotalk «до 20 с», но механизм другой: не `departure_timeout` комнаты (это время жизни самой пустой комнаты, `pkg/rtc/room.go:770-804`), а ICE-таймеры + cleanup.
Для kiotalk: ускорить исчезновение участника клиентом нельзя (таймеры захардкожены). Можно ускорить UI: kiotalk сам знает о пропаже сигнала (ConnectionStateChanged) и может сразу помечать участника «связь потеряна», не дожидаясь серверного удаления. Проверить экспериментально: разорвать сеть у одного участника и засечь время до ParticipantUpdate.

### Сигнальный WS: ping/pong сервера [код]
Протокольный WS-ping: `pingFrequency = 10 s`, `pingTimeout = 2 s` (`pkg/service/wsprotocol.go:37-38, 219-229`). Прикладные пинги: `SignalRequest.ping`/`ping_req` отвечаются `pong`/`pong_resp` с метками времени (`pkg/service/rtcservice.go:661-686`; сообщения Ping/Pong в livekit_rtc.proto:622-632 — клиент шлёт и свой RTT).
Для kiotalk: nginx в цепочке wss должен не резать idle-таймауты: трафик пингов раз в 10 с (2 с таймаут) — этого достаточно, чтобы прокси не закрывал соединение, но `proxy_read_timeout` nginx должен быть больше 10 с (дефолт 60 с — ок). Признак проблем — частые разрывы ровно каждые N секунд.

### Session resume на сервере [код]
`SyncState` (livekit_rtc.proto:556-572): клиент при resume присылает последний SDP answer/offer, свои подписки (UpdateSubscription), опубликованные треки, инфо о дата-каналах, список треков с disabled-настройками (`track_sids_disabled`) и позиции получения по надёжному каналу (`DataChannelReceiveState`). Сервер: `HandleSyncState` (`pkg/rtc/signalling/signalhandler.go:112-119`). Reconnect различается на resume (reconnect=1) и полный reconnect (`LeaveRequest.Action`: DISCONNECT/RESUME/RECONNECT, livekit_rtc.proto:422-437). `ReconnectResponse` (livekit_rtc.proto:281) — ответ сервера на вход в resume.
Для kiotalk: «подписки восстанавливаются не всегда» — серверная сторона синхронизации подписок через SyncState существует и довольно полная; проблемы скорее на стороне Rust SDK/kiotalk-клиента (сверка раз в 2 с). При диагностике: сравнивать, что клиент объявил в SyncState и что сервер реально подписал (в логах сервера level=debug есть «handling signal request»).

### Подписка/отписка без ренеготиации [код]
`UpdateTrackSettings` (сигнальное сообщение `track_setting`, livekit_rtc.proto:382-409) обрабатывается без SDP-ренеготиации: `signalhandler.go:81-84` → `UpdateSubscribedTrackSettings` → обновляет настройки существующей подписки (`pkg/rtc/subscriptionmanager.go:404-418`). `disabled=true` — это «негативная подписка»: трек ставится на паузу (mute downtrack), подписка сохраняется; повторное включение — немедленное, а отключение — с дебаунсом 100 мс (`pkg/rtc/subscribedtrack.go:41, 344-363, 407-416`: unmute сразу, mute через debounce). Дополнительно: quality (или width/height/fps) выбирает слой из существующих — `GetQualityForDimension`/`GetTemporalLayerForSpatialFps` (subscribedtrack.go:385-397). `priority` — кто первым получит канал при нехватке (livekit_rtc.proto:393-400: при превышении лимита подписок и при congestion паузят низкоприоритетные).
Для kiotalk: переключение «Смотрю» можно делать чисто через `UpdateTrackSettings{disabled}` на оба трека (старый → disabled=true, новый → disabled=false) без отписки/подписки вообще — это именно тот механизм, который в Rust SDK может «не восстанавливать приём» после unsubscribe. Серверных пере-подписок не будет, задержка ~100 мс дебаунса. Это самый дешёвый путь ускорить переключение экранов с 2 с до <0,5 с [код+гипотеза: нужно проверить, пробрасывает ли livekit 0.12 Rust SDK disabled-настройки].

### Reconcile подписок на сервере [код]
Сервер сам сводит подписки: событийно (queueReconcile на каждый трек) + полный проход раз в 3 с (`reconcileInterval = 3 s`, `pkg/rtc/subscriptionmanager.go:40, 474-477, 732-769`). Если трек не найден — подписка не считается ошибкой до 60 с (`notFoundTimeout = 1 min`, :43), отменяется только тогда (:564-574). Отписки имеют приоритет: новая подписка ждёт до 1 с завершения отписок (`maxUnsubscribeWait = 1 s`, :46, и :530-538).
Для kiotalk: объясняет, почему «повторная подписка после отписки не восстанавливала приём» могла быть гонкой отписки/подписки на клиенте: сервер осознанно задерживает подписку до завершения отписок (до 1 с) и держит 3-секундный полный проход. Клиентская сверка раз в 2 с конкурирует с серверной — лучше перейти на disabled-переключение (см. выше).

## Реакция на события

### StreamStateUpdate — «трек поставлен на паузу» от SFU [код]
livekit_rtc.proto:492-505: `StreamState` ACTIVE/PAUSED, рассылается подписчикам при изменении состояния (пауза из-за congestion). Событие есть в SignalResponse (stream_state_update, :99).
Для kiotalk: готовый серверный сигнал «экран не идёт из-за сети» и «экран снова пошёл» — можно вешать индикатор качества/паузы у зрителя и точный «экран закончился/остановлен». Проверить проброс в Rust SDK 0.12.

### ConnectionQualityUpdate — оценка качества от сервера [код]
livekit_rtc.proto:482-490: `ConnectionQualityInfo{participant_sid, quality, score}`. Сервер считает качество по своим метрикам (см. раздел SFU, connectionquality) и рассылает всем; это источник для индикаторов «связь плохая» у любого участника.
Для kiotalk: если Rust SDK пробрасывает connection quality по участникам — индикатор качества в списке участников делается без своих измерений. Цена: часы в клиенте.

### SpeakersChanged и метаданные [код]
SpeakersChanged (livekit_rtc.proto:474-476), RoomUpdate (participant metadata/attributes, :478-480), UpdateParticipantMetadata (:446-462, клиент может менять свои имя/метаданные при разрешении). kiotalk всё это уже получает; ничего нового не требуется.

## UX просмотра

### «Кто смотрит мой экран» — готовых полей нет, но есть подсказки [код+гипотеза]
В протоколе нет события «трек смотрят N участников» и в ParticipantInfo издателя нет списка его зрителей (не найдено). Ближайший сигнал: `TrackSubscribed` (livekit_rtc.proto:680-682 — «notify to the publisher when a published track has been subscribed for the first time») — уведомление издателю только при ПЕРВОМ подписании на трек, без учёта отписок. Гипотеза: считать «смотрящих» можно через RoomService.ListParticipants на стороне сервиса kiotalk (у каждого участника есть поля subscribed-треков в комнатах с включённой телеметрией — точный путь не проверен) или своё поле метаданных комнаты, обновляемое сервисом.
Для kiotalk: механизм в LiveKit не найден; реализуемо своими средствами (metadata комнаты + учёт подписок в сервисе ссылок) — дни работы, ценность под вопросом.

### playout_delay сервера для видео [код]
`room.playout_delay` (config-sample.yaml:288-295): управление задержкой воспроизведения видео (и связанного аудио) min/max в мс; `sync_streams` улучшает A/V sync при задержке >200 мс, но «disables transceiver re-use — not recommended for rooms with frequent subscription changes».
Для kiotalk: kiotalk хочет минимальную задержку; трогать не нужно (дефолт — задержка не добавляется), но полезно знать как рычаг при «рваном» показе на слабой сети (поднять max — сгладить). [код]

## Прочее / за рамками

- `SimulateScenario` (livekit_rtc.proto:598-620): клиент может попросить сервер симулировать speaker-update, node failure, migration, server leave, переключение на TCP, лимит полосы подписчика (`subscriber_bandwidth`), обрыв сигнала на resume. Для kiotalk: отличный инструмент проверок (например `subscriber_bandwidth` для теста поведения при узком канале) — если Rust SDK пробрасывает simulate_scenario; в крайнем случае можно слать сигнал напрямую. [код]
- Webhooks (config-sample.yaml:297-305): сервер может уведомлять URL о событиях комнаты — вне скоупа kiotalk (сервис ссылок мог бы слушать, но не нужно).

## SFU изнутри

### Как SFU защищает звук при нехватке канала [код]
Стрим-аллокатор (`pkg/sfu/streamallocator/streamallocator.go`) управляет ТОЛЬКО видео: `AddTrack` сразу выходит для не-видео треков (строки 321-324). Аудио всегда пересылается как есть — его нельзя «ужать» при congestion, поэтому при нехватке канала SFU режет/паузит видео, а звук идёт. Дополнительно у видео есть приоритеты: экран по умолчанию — максимальный (255), камера — минимальный (1) (`streamallocator.go:43-46`, `track.go:86-102`); при распределении полосы высокоприоритетный трек получает канал первым (`track.go:220-223`), а при congestion первым жертвуют низкоприоритетным. Приоритет можно менять сообщением UpdateTrackSettings.priority (см. «Протокол»).
Для kiotalk: kiotalk публикует экран как единственный видеотрек — он уже в приоритетной группе «screenshare» относительно камер (камер в kiotalk нет). При двух конкурирующих экранах у разных участников зритель может задать приоритет через UpdateTrackSettings — SFU сам разрулит. Полезно знать: «подводный» звук при потерях SFU решить не может (это вопрос кодека/RED на клиенте), но конфликт «экран съел канал у звука» сервером уже решён архитектурно.

### Пауза видео при congestion и StreamState [код]
`congestion_control.allow_pause` разрешает SFU ставить видеотрек на паузу целиком при плохом канале; состояние доходит до клиентов как StreamStateUpdate ACTIVE/PAUSED (`streamallocator/streamstateupdate.go`, `maybeSendUpdate` streamallocator.go:1237). По умолчанию allow_pause=false в текущем main (`pkg/config/config.go:646`) — SFU не паузит, а только снижает слои (у kiotalk слой один, значит будет «рваться»).
Для kiotalk: на единственном слое экрана при congestion SFU ничего не может отдать зрителю, кроме полной передачи с потерями. Вариант: включить allow_pause=true — тогда при congestion экран будет останавливаться целиком (звук гарантированно чист), а kiotalk покажет «экран приостановлен» по StreamState. Это меняет UX («картинка замирает» вместо «рвётся») — решение за пользователем; проверить поведение именно на 1 vCPU.

### NACK: буфер пакетов сервера [код]
Буферы: `packet_buffer_size_video 500`, `packet_buffer_size_audio 200` пакетов (`pkg/config/config.go:638-640`, дефолт ставится в `pkg/rtc/config.go:84-92`). Хранение и выдача пакетов для ретрансмиссий — `pkg/sfu/buffer/buffer_base.go` (`GetPacket`/`GetPacketForStream`, строки 1636-1647). Аудио-буфер 200 пакетов ≈ 4 с opus при 50 пкт/с — запас для NACK-ретрансмиссий есть.
Для kiotalk: сервер пересылает NACK-запросы зрителей издателю и сам ретранслирует из буфера. При E2EE это работает (NACK — уровень RTP, не кадра), если NACK согласован в SDP (см. ниже про NACK для opus). Размер буферов трогать не нужно.

### PLI/keyframe у DownTrack [код]
Запросы keyframe сводятся в отдельный воркер `keyFrameRequester` (`pkg/sfu/downtrack.go:961-1024`): интервал повторных PLI — `min(max(2*RTT, 200 мс), 1000 мс)` (константы keyFrameIntervalMin/Max, downtrack.go:67-68). Троттлинг PLI к издателю по слоям: слой 0 → low_quality, слой 1 → mid, слой 2 → high, а не указанный слой → mid (`pkg/sfu/receiver_base.go:753-766`).
Для kiotalk: у экрана один слой = слой 0 = pli_throttle **low** = 100 мс в конфиге kiotalk. То есть при потерях издатель может получать PLI каждые 100 мс — на программном кодировщике это дорого (полный кадр на 2560×1440 каждые 100 мс). Дефолт сервера 500 мс — в 5 раз мягче. Рекомендация: поднять low_quality до 300–500 мс (или вернуть дефолт) — меньше пиков CPU на издателе, дольше «чёрный экран» у нового зрителя (компромисс из комментария config-sample.yaml:179-181). [код+гипотеза: влияние на CPU не измерялось]

### Параметры аудио в SDP: usedtx/stereo пишет сервер [код]
`pkg/rtc/participant_sdp.go:316-431`: сервер переписывает `a=fmtp` для opus в своём ANSWER по признакам трека из TrackInfo.AudioFeatures: DTX добавляет `usedtx=1` если НЕТ признака TF_NO_DTX; stereo → `stereo=1;maxaveragebitrate=510000`. Это место, где рождается известный конфликт kiotalk (single PC: stereo=1 от SDK против usedtx=1 от сервера) — сервер безусловно приводит fmtp к признакам трека при каждом answer.
Для kiotalk: конфликт объяснён точно. Так как kiotalk публикует с `dtx: false` (TrackInfo получает TF_NO_DTX), сервер не должен дописывать usedtx; значит конфликт стерео-фмтп возникал не из-за DTX-настроек, а из-за механики переписывания при ре-неготиации в single-PC (сервер rewrite не учитывает stereo от клиента, если признак TF_STEREO не выставлен — моно у kiotalk). Решение kiotalk (dual PC) корректно; альтернатива — выставлять `stereo: false` явно (уже так) и/или `disable_dtx: true` (уже так). Ничего нового менять не нужно; понимание зафиксировано.

### Оценка качества соединения (ConnectionQuality) [код]
`pkg/sfu/connectionquality/connectionstats.go:34` — обновление раз в 5 с; скор 30–100 (scorer.go:33-34): упрощённая E-модель по потерям/RTT/джиттеру + бонус/штраф за битрейт и за расстояние до нужного слоя (−35 за каждый недостающий пространственный слой, scorer.go:39). Переходы: GOOD=80, POOR=40, LOST=20 (scorer.go:50-55); падение быстрее подъёма (факторы 0.8 против 0.4, scorer.go:36-37). Вес потерь зависит от кодека: opus без FEC/RED — самый большой вес 8.0 (2.5% потерь → ниже GOOD, 7.5% → POOR); RED — 4.0; видео — 10.0 (`connectionstats.go:405-430`). Потери на «тихом» аудио и статичном экране дисконтируются по моде частоты пакетов (scorer.go:548+, cPPS…).
Для kiotalk: сервер сам шлёт ConnectionQualityUpdate каждому (см. «Реакция на события»); индикатор качества можно строить на нём. Замечание: пороги специально жёсткие для opus без FEC/RED — ровно случай kiotalk с E2EE; т. е. при 3–7% потерь зрители увидят POOR. Если индикатор будет «слишком красным» — это честные данные, а не ошибка.

### Pacer [код]
Без send-side BWE (дефолт) SFU не пейсит вообще: `pacer.NewPassThrough` (`pkg/rtc/transport.go:629-635`); пейсинг появляется только с `use_send_side_bwe: true` (NoQueue/PassThrough/LeakyBucket — leaky-bucket признан нерабочим с BWE и падает в NoQueue с предупреждением, transport.go:601-628; см. также config-sample.yaml:139-146 и livekit/livekit#4724).
Для kiotalk: на 1 vCPU пейсинг не нужен (лишняя работа); дефолт ок. Не включать use_send_side_bwe без явной надобности.

## Протокол

### SignalRequest / SignalResponse — полный список сообщений [код]
`protocol/protobufs/livekit_rtc.proto:26-140`: клиент шлёт offer/answer/trickle/add_track/mute/subscription/track_setting/leave/sync_state/simulate/ping/update_metadata/update_audio_track/update_video_track (и новые data track / data blob). Сервер отвечает join/answer/offer/trickle/update (участники)/track_published/leave/mute/speakers_changed/room_update/connection_quality/stream_state_update/subscribed_quality_update/refresh_token/track_unpublished/pong/reconnect/pong_resp/subscription_response/request_response/track_subscribed/room_moved/media_sections_requirement.
Для kiotalk: карта того, какие серверные события доступны Rust SDK. Прямо интересны: connection_quality, stream_state_update, speakers_changed (уже используется), track_subscribed («мой экран впервые кто-то смотрит» — только первое подписание), media_sections_requirement (число m-линий — актуально при Dual/Single PC режимах).

### UpdateTrackSettings — управление подпиской без ренеготиации [код]
livekit_rtc.proto:382-409: track_sids, disabled (пауза трека), quality (или width/height/fps), priority, fec. Комментарий прямо описывает семантику priority: при превышении лимита подписок и при congestion паузятся низкоприоритетные треки (строки 393-400).
Для kiotalk: главный инструмент для быстрого переключения «Смотрю» (см. «Стабильность подключения»).

### UpdateLocalAudioTrack / UpdateLocalVideoTrack [код]
livekit_rtc.proto:411-420: клиент сообщает серверу признаки аудио-трека (features, напр. TF_STEREO/TF_NO_DTX) и новые размеры видео. Это то, чем меняются usedtx/stereo в SDP при ре-публикации без пересоздания трека.
Для kiotalk: если kiotalk захочет переключать DTX на лету — путь есть (сигнальное сообщение, не переподключение). [код]

### SyncState / Reconnect [код]
livekit_rtc.proto:556-572, 281-289; LeaveRequest.Action DISCONNECT/RESUME/RECONNECT (422-437). Детали — в разделе «Стабильность подключения».

### SimulateScenario — тестовые рычаги от сервера [код]
livekit_rtc.proto:598-620: node_failure, migration, server_leave, switch_candidate_protocol (TCP), subscriber_bandwidth (искусственный лимит полосы подписчика), speaker_update, варианты обрыва на resume.
Для kiotalk: проверяемые сценарии деградации без правок сети: залить subscriber_bandwidth 300 кбит/с и посмотреть поведение экрана/звука; switch_candidate_protocol для теста TCP-fallback. Если Rust SDK не пробрасывает — можно послать сигнал напрямую из клиента (сообщение протокола).

### ParticipantInfo.state / DisconnectReason [код]
livekit_models.proto:142-152 (JOINING/JOINED/ACTIVE/DISCONNECTED), 714-748 (причины: CLIENT_INITIATED, DUPLICATE_IDENTITY, SERVER_SHUTDOWN, PARTICIPANT_REMOVED, ROOM_DELETED, STATE_MISMATCH, JOIN_FAILURE, SIGNAL_CLOSE, ROOM_CLOSED, CONNECTION_TIMEOUT, MEDIA_FAILURE…).
Для kiotalk: DisconnectReason приходит и второму подключению с тем же identity (DUPLICATE_IDENTITY) и при CONNECTION_TIMEOUT — kiotalk может показывать точную причину ухода участника вместо угадывания. Проверить, пробрасывает ли SDK причину в Disconnected-событии.

### RoomConfiguration (кратко) [код]
livekit_room.proto: CreateRoomRequest/RoomConfiguration с empty_timeout, departure_timeout, max_participants, enabled_codecs, playout_delay, sync_streams и др. (файл protobufs/livekit_room.proto; поля совпадают с room-секцией config-sample.yaml).
Для kiotalk: сервис ссылок уже задаёт empty_timeout 300. Потенциально полезно: задать max_participants (защита слабого VPS от толпы) и enabled_codecs (убрать лишние кодеки из согласования — меньше CPU на SDP/приём: например оставить opus+vp9/vp8/av1). [код+гипотеза: эффект на CPU не измерен]

### Webhook события [код]
`protocol/protobufs/livekit_webhook.proto:27-31`: WebhookEvent.event — одно из: room_started, room_finished, participant_joined, participant_left, participant_connection_aborted, track_published, track_unpublished, egress_started/updated/ended, ingress_started/ended, agent_job_pending/started/ended. Настраиваются в config-sample.yaml:297-305 (api_key + urls), доставка подписана.
Для kiotalk: вне скоупа; из интересного — `participant_connection_aborted` как отдельное от participant_left событие (сервер различает «оборвался» и «вышел»), но kiotalk сервису ссылок вебхуки не нужны.

## CLI и диагностика

### Актуальный набор команд livekit-cli; doctor/insp в текущем CLI не существует [код]
Клон livekit-cli (main, 2026-12-02, версия v2.x) проверен целиком: команд `doctor`, `loadtest` (как самостоятельной), `insp`/`inspekt` **не найдено**. Похоже, имена из постановки относятся к старым версиям CLI; в актуальной версии: `lk room` (create/delete/list/update/join/participants list|get|remove|mute-track/forward/move), `lk join-room` (вход участником с публикацией файлов .ogg/.h264/.ivf, --publish-demo, --auto-subscribe), `lk perf load-test` (см. ниже), `lk token create`, `lk simulate` (матрицы/health — про агентов), `lk console`/`lk debugger` (разговор с локальным агентом), `lk replay` (cloud). Источник: `cmd/lk/main.go:120-140` (список групп команд), `cmd/lk/room.go:47-320`, `cmd/lk/join.go:48-77`.
Для kiotalk: диагностика стендов без клиента kiotalk: `lk room join --publish-demo` (в комнате появляется бот с демо-видео — проверка, что зрители видят «чужой экран»), `lk room participants list` (увидеть зависших участников и их состояние), `lk room delete` (сброс комнаты после кривого теста). Цена: установить CLI, минуты.

### lk perf load-test — нагрузочный тест против своего сервера [код]
`cmd/lk/perf.go:19-89`: `lk perf load-test` с флагами: audio-publishers, video-publishers, subscribers, video-resolution (high/medium/low), video-codec (h264/vp8), layout (speaker/3x3/4x4/5x5), --no-simulcast, --simulate-speakers, num-per-second, duration. Библиотека `pkg/loadtester` публикует луп-видео и меняет качество подписок по размеру «сетки» (loadtester.go:336-378: HIGH до нескольких зрителей, LOW до 25 — как реальный грид).
Для kiotalk: на тестовом VPS того же класса можно воспроизвести профиль kiotalk: 10 audio-publishers + 1-2 video-publishers (экраны) + 10 subscribers, layout speaker, без simulcast — и мерить CPU сервера (top/htop) и Prometheus-метрики. Это прямой способ ответить «держит ли 1 vCPU 10 участников с экранами» вместо догадок. [код+док]

### Не нашлось
`lk doctor` (что проверяет) — не найдено ни в текущем клоне CLI, ни по коду livekit-server. Возможно, имелся в виду другой инструмент или устаревшая команда. Не выдумываю.

## Ресурсы и развёртывание

### Порты (официальный чек-лист) [док]
Документация self-hosting (https://docs.livekit.io/deploy/vm, снято 2026-12-02): открыть `443` (HTTPS и TURN/TLS), `80` (выдача TLS), `7881/TCP` (WebRTC over TCP), `3478/UDP` (TURN/UDP), `50000-60000/UDP` (WebRTC over UDP). Для Ingress — 1935 и 7885/UDP (kiotalk не нужен). Конфигурация kiotalk (7881 TCP, UDP 50000–60000, TURN tls 5349 + udp 443, relay 30000–40000, сигналинг через nginx) соответствует этому чек-листу с поправкой, что TURN/TLS слушает 5349, а не 443/TCP — проксировать TURN/TLS через nginx нельзя (это не HTTP); порт 5349 должен быть открыт напрямую [код: config-sample.yaml:369-371 «if not using a load balancer, this must be set to 443» — рекомендация сменить tls_port на 443, если 443/TCP не занят; у kiotalk занят nginx'ом].

### Требования к CPU/памяти [док]
ВREADME и docs клона явных цифр CPU/RAM нет (проверено — только ссылки на docs.livekit.io). Сторонние данные: Railway-шаблон LiveKit: минимум 1 vCPU / 512 МБ, рекомендуемое 4+ vCPU / 2 ГБ; «сервер упирается в полосу раньше, чем в CPU» (https://railway.com/deploy/livekit-server). Оценка по зеркалу реального использования: 6 участников ≈ 7 тыс. пакетов/с — «well under one vCPU» (https://github.com/george-vrancianu/aequate/issues/7 — экстраполяция, не официальные данные). Официальный бенчмарк LiveKit: 150 участников на 16 ядрах при 85% CPU (упоминается в https://noded.cloud/blog/livekit-server-self-hosted). Для kiotalk: 3–10 участников, экран 10 Мбит/с × до 9 зрителей ≈ до 90 Мбит/с пересылки — упор в полосу VPS и скорость пересылки пакетов на 1 vCPU; memory не является проблемой (SFU почти не хранит данных, буферы пакетов — килобайты). Числа сторонние, не проверены на стенде kiotalk.

### Метрики для наблюдения [код]
`prometheus: port 6789` (config-sample.yaml:237-242) — экспонирование метрик; Grafana-дашборд в клооне `deploy/grafana/livekit-server-overview.json`. Сервер сам считает загрузку CPU узла (обновление раз в 2 с, config.go:622-626) и выставляет метрики треков/байт/участников (детали в дашборде).
Для kiotalk: включить prometheus-порт (только на loopback/за firewall!) и снять профиль нагрузки при 10 участниках — данные вместо мнений. Цена: минуты.

## Краткое резюме для kiotalk

1. **Переключение «Смотрю» без отписки/подписки**: `UpdateTrackSettings{disabled=true/false}` ставит трек на паузу и снимает без ренеготиации; unmute немедленный, mute с дебаунсом 100 мс — путь убрать задержку ~2 с (см. «Стабильность подключения → Подписка/отписка без ренеготиации»). [код]
2. **PLI-шторм на единственном слое экрана**: у слоя 0 троттлинг = pli_throttle.low (у kiotalk 100 мс против дефолта 500 мс) — на программном кодировщике это дорого при потерях; стоит поднять до 300–500 мс (см. «SFU → PLI/keyframe у DownTrack»). [код+гипотеза]
3. **«Подводный» звук**: сервер всегда готов NACK для аудио в SDP — фикс целиком в Rust SDK 0.12.1; серверный RED downtrack (`active_red_encoding`) — дешёвый эксперимент, взаимодействие с E2EE не проверено (см. «Звук»). [код+гипотеза]
4. **Исчезновение отвалившегося участника ≈ 20 с и это константы сервера**: ICE 10 с (disconnected) + 5 с (failed) + 5 с cleanup; kiotalk может раньше помечать «связь потеряна» у себя (см. «Стабильность → Жизненный цикл»). [код]
5. **Защита звука при нехватке канала уже архитектурная**: streamallocator управляет только видео; экран имеет дефолтный максимальный приоритет — звук не заглушается экраном (см. «SFU → Как SFU защищает звук»). [код]
6. **Индикатор качества и «экран приостановлен» — готовые события сервера**: ConnectionQualityUpdate (GOOD/POOR/LOST, скор 30–100, обновление 5 с; opus без RED/FEC жёстко штрафуется) и StreamStateUpdate (ACTIVE/PAUSED при congestion с allow_pause=true) (см. «Реакция на события», «SFU → Оценка качества», «SFU → Пауза видео»). [код]
7. **Настройки слабого VPS**: вернуть pli_throttle к дефолту, `use_mdns: false`, опционально udp-мукс вместо диапазона (только с ним работает batch write); room-лимиты 400 треков/CPU не задеваются при 3–10 участниках (см. «Настройки сервера»). [код]
8. **Диагностика стендов**: `lk room join --publish-demo` (бот-издатель), `lk room participants list` (зависшие участники), `lk perf load-test` (10 аудио+2 видео+10 подписчиков = профиль kiotalk) (см. «CLI и диагностика»). [код]
9. **«Кто смотрит мой экран» в протоколе не найдено**; ближайшее — TrackSubscribed (только первое подписание); честная реализация — свои метаданные/учёт на стороне kiotalk (см. «UX просмотра»). [код+гипотеза]
10. **Обновление v1.13.x→свежий main не требуется ради серверных механизмов**: клон main от 2026-12-02 и тег v1.13.11 — одна линия; заметные новинки upstream (FlexFEC, rtx_budget, WARP) либо выключены по умолчанию, либо не про E2EE-случай kiotalk. [код]
