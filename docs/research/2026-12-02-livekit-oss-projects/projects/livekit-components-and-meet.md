# LiveKit Components (components-js) и Meet (livekit-examples/meet)

**URL:** https://github.com/livekit/components-js; https://github.com/livekit-examples/meet
**Лицензия:** Apache-2.0 (обе, файл LICENSE в корне клонов) [код]
**Стек:** TypeScript/React (components-js: монорепа pnpm — пакеты `@livekit/components-react`, `@livekit/components-core`, `@livekit/components-styles`, shadcn-реестр); meet — Next.js 14 (App Router) + `@livekit/components-react` + Tailwind [код: package.json обоих клонов]
**Зрелость:** официальная UI-библиотека LiveKit, в проде у тысяч приложений; точные звёзды/даты релизов в клоне не видны (shallow clone без метаданных GitHub) — не найдено.
**Что это:** components-js — официальный набор React-хуков и готовых компонентов поверх livekit-client: состояние соединения, списки участников, сортировка плиток, выбор устройств, раскладки (сетка/карусель/сцена), PreJoin, индикаторы качества. meet — эталонное приложение «встречи» на этой библиотеке: предзвонная страница, комната с раскладкой, выдача токена через API-маршрут.
**Где клон:** `C:\Users\kiortir\AppData\Local\Temp\opencode\lk-research\components-js` (корень + packages/core, react, shadcn, styles); `...\lk-research\meet` (полный: app/, lib/, styles/)
**Чем интересен kiotalk:** это «референсное поведение клиента» от LiveKit — как они сортируют участников, хранят выбор устройств, управляют подписками по видимости плиток, что показывают при переподключении. Клиент kiotalk на egui — переносим логику, не код.

## Звук

### RoomAudioRenderer: отдельный невидимый слой воспроизведения удалённого звука [код]
Суть: звук — отдельный компонент вне раскладки: `RoomAudioRenderer` берёт через `useTracks([Microphone, ScreenShareAudio, Unknown], { onlySubscribed: true })` все **удалённые** аудиодорожки (локальные фильтруются) и для каждой рендерит невидимый `<div style="display:none">` с `AudioTrack` — элемент `<audio>`, подключённый к WebRTC-потоку. Ключевой комментарий в исходнике: компонент «takes care of handling remote participants' audio tracks and makes sure that microphones and screen share are audible». То есть воспроизведение не привязано к плиткам участника — плитки можно свободно создавать/удалять/перемещать, звук не рвётся. Есть общий `volume` (0.0–1.0) и `muted` (при true сервер перестаёт слать данные аудио — экономия канала, помечено @alpha).
Где: `components-js/packages/react/src/components/RoomAudioRenderer.tsx:23-57`; обработка элемента — `components/participant/AudioTrack.tsx`.
Для kiotalk: у kiotalk звук уже идёт мимо UI (медиадвижок SDK играет всё сам), так что прямого аналога не нужно. Полезна идея `muted` → серверная приостановка отправки аудио: если в egui-клиенте сделать «заглушить всех» через `setSubscribed(false)` на микрофонах, это и экономит канал, и убирает декодирование (1 vCPU серверу легче). Цена: часы. Блокеров нет (auto subscribe и так есть).

### Дефолты публикации звука в meet: dtx=false, red выключается при E2EE — выбор kiotalk подтверждён [код]
Суть: meet задаёт `TrackPublishDefaults { dtx: false, red: !e2eeEnabled }` — то же, что и kiotalk (DTX выключен из-за глухих середин слов; RED не работает при E2EE). Отдельно: при включённом E2EE и выбранном vp9/av1 meet сбрасывает кодек в дефолт (`videoCodec = undefined`) — обход несовместимости E2EE с этими кодеками в браузере.
Где: `meet/app/rooms/[roomName]/PageClientImpl.tsx:121-149` (roomOptions, строки 130-137 — dtx/red; 122-125 — кодек).
Для kiotalk: подтверждение правильности сделанных решений A2/RED — новых действий нет. Новая мысль: у kiotalk в `livekit 0.12.1` есть NACK-ретрансмиссия Opus при выключенном RED (см. болевую точку 1) — стоит просто обновить SDK, это самый дешёвый способ убрать «подводный звук» [гипотеза: эффект зависит от реализации в Rust SDK, поведение JS-SDK — код выше].

## Показ экрана

### VideoConference: авто-закрепление показа экрана и авто-снятие закрепления, когда экран закончился [код]
Суть: эталонное поведение «сцены». Если появился подписанный ScreenShare-трек и пользователь ничего не закрепил вручную — компонент сам делает `set_pin` на этот трек и запоминает его в ref (`lastAutoFocusedScreenShareTrack`). Когда этот трек исчезает из списка опубликованных/подписанных (сравнение по trackSid) — закрепление снимается (`clear_pin`), ref сбрасывается. Если пользователь закрепил вручную — автоповедение его не трогает (auto только когда ref ещё пуст). Отдельно: если закреплённая ссылка была заглушкой (плейсхолдером), она заменяется на реальный трек того же участника/источника.
Где: `components-js/packages/react/src/prefabs/VideoConference.tsx:68, 85-129` (условия авто-pin и авто-clear), раскладка: 142-157 (без закрепления — GridLayout; с закреплением — FocusLayout + CarouselLayout остальных).
Для kiotalk: прямо отвечает на болевую точку «нет отдельного "экран закончился" у зрителя» и «после переключения Смотрю прежний экран идёт до 2 с». Модель: у зрителя состояние `pinned: Option<(identity, TrackSource)>` + флаг `auto_pinned: bool`; при `TrackPublished/Unpublished` (screenshare) и `TrackUnsubscribed` — если `auto_pinned`, снять и показать заглушку «трансляция закончилась». Цена: 1–2 дня. Блокеров нет (события есть в Rust SDK).

### Раскладка «сцена»: закреплённый трек — большая область, остальные — карусель [код]
Суть: `VideoConference` имеет два состояния: без закрепления — `GridLayout` (сетка плиток с пагинацией), с закреплением — `FocusLayoutContainer`, где закреплённый трек рисуется крупно (`FocusLayout`), а остальные участники едут в `CarouselLayout` (горизонтальная карусель со стрелками/пагинацией, сама тоже использует useVisualStableUpdate). Список для карусели = все треки минус закреплённый.
Где: `components-js/packages/react/src/prefabs/VideoConference.tsx:89-90, 142-157`; `components/layout/FocusLayout.tsx`; `components/layout/CarouselLayout.tsx`.
Для kiotalk: у kiotalk просмотр уже «один большой экран» — это и есть FocusLayout. Из карусели польза минимальна (камер нет). Идея на будущее: панель остальных участников как «лента» с авто-подсветкой говорящего — в egui просто боковая панель. Цена: ноль сейчас, дни при расширении.

### useDataChannel: один канал, темы как фильтр, не как отдельные каналы [код]
Суть: хук отправки/приёма данных: «There is only one data channel. Passing a topic does not open a new data channel — it is only used to filter out messages». Возвращает `send(payload, options)`, последнее сообщение и флаг `isSending`. Темы — строковые метки на сообщениях.
Где: `components-js/packages/react/src/hooks/useDataChannel.ts:14-73`.
Для kiotalk: kiotalk уже использует reliable/lossy каналы с own routing (recording-анонсы, курсор). Подтверждение, что «темы — это просто фильтр поверх одного канала» — полезная конвенция именования: добавить строковый topic в сообщения (например `cursor`, `recording`, будущие). Ноль риска, часы.

### adaptiveStream + dynacast включены по умолчанию в meet, но бессмысленны без simulcast [код]
Суть: meet создаёт Room с `adaptiveStream: true, dynacast: true`. adaptiveStream — сервер присылает видео слоёв по видимости плитки (механика в client-sdk-js — см. ту заметку); dynacast — сервер сам понижает/приостанавливает неиспользуемые слои публикации. Обе механики работают на simulcast-слоях, которых у kiotalk нет (один слой VP9).
Где: `meet/app/rooms/[roomName]/PageClientImpl.tsx:144-145`.
Для kiotalk: сейчас не применимо (нет слоёв); станет актуальным, если когда-нибудь сделают V6 (SVC) для экрана. Тогда adaptiveStream-подобную логику придётся делать вручную в egui (видимость плитки в egui отслеживается легко). Не делать сейчас.

### useLowCPUOptimizer: понижение качества при нехватке CPU [код]
Суть: кастомный хук meet подписывается на событие `LocalTrackCpuConstrained` у локального участника: при событии включает `track.prioritizePerformance()` (издатель — приоритет производительности над качеством), опционально останавливает процессоры трека и понижает ВСЕ подписанные удалённые видео до `VideoQuality.LOW`; новые подписки после входа в low-power тоже понижаются. Флаг lowPowerMode возвращается наружу (в meet — только console.warn).
Где: `meet/lib/usePerfomanceOptimiser.ts:25-71`; подключение — `PageClientImpl.tsx:214`.
Для kiotalk: показ экрана в kiotalk кодируется программно и ест CPU (болевая точка 2). Полезна идея «каскадное понижение»: при перегрузе CPU сначала понижать публикацию (частота кадров/разрешение захвата), затем приём. Вопрос — есть ли `LocalTrackCpuConstrained` в Rust SDK 0.12 (не проверено; в JS-SDK есть). Если нет — триггером может быть собственная метрика загрузки кодировщика. Цена: спайк 1–2 дня + дни на реакцию.

## Стабильность подключения

### prepareConnection: прогрев DNS/TLS до входа в комнату [код]
Суть: в meet на странице лобби создаётся отдельный «пустой» `Room` и сразу вызывается `room.prepareConnection(serverUrl)`. Комментарий: «DNS and TLS state is cached by the browser, not the Room, so warming up on a separate Room speeds up the conference Room's connect» — прогрев делается на отдельном объекте, потому что кэш сети браузерный, а не комнатный; реальное подключение потом стартует быстрее.
Где: `meet/app/rooms/[roomName]/PageClientImpl.tsx:59-65`.
Для kiotalk: в Rust SDK нет прямого prepareConnection, но у kiotalk сервис ссылок отдаёт и ws-адрес: в лобби можно один раз открыть и закрыть ws-сигналинг (или просто резолвить DNS/TCP заранее) при выборе сервера — экономит заметную долю времени «входа». Цена: 1–2 дня, спайк. Блокер: проверять, что Rust SDK не держит лишний peer connection после разрыва.

### Жизненный цикл «лобби → комната»: токен берут только ПОСЛЕ PreJoin [код]
Суть: в meet предзвонная страница и комната — один маршрут: пока нет выбора пользователя, рендерится `PreJoin`; по submit запрашивается `/api/connection-details` (токен), и только потом создаётся `Room` с опциями и происходит `connect`. Токен живёт ttl=5m.Identity = имя + случайный суффикс из cookie (чтобы два вкладки/повторы не конфликтовали по identity).
Где: `meet/app/rooms/[roomName]/PageClientImpl.tsx:45-104`; токен: `meet/app/api/connection-details/route.ts:37-47, 69-81` (ttl 5m, grant roomJoin/canPublish/canPublishData/canSubscribe).
Для kiotalk: у kiotalk токен выдаёт сервис ссылок по своей схеме; переносить нечего. Полезен паттерн «identity = имя + случайный суффикс» против коллизий identity при повторном входе (у kiotalk identity от учётки — не актуально). Отметил для полноты.

### Порядок подключения: connect → setCameraEnabled/setMicrophoneEnabled [код]
Суть: публикацию включают строго после успешного `room.connect`, каждое отдельно с обработкой ошибок; плюс отдельно ловятся `RoomEvent.EncryptionError` и `RoomEvent.MediaDevicesError` с разными сообщениями пользователю (alert с текстом ошибки). При E2EE-неподдержке браузера — понятное сообщение «обновите браузер».
Где: `meet/app/rooms/[roomName]/PageClientImpl.tsx:181-212, 218-227, 154-173`.
Для kiotalk: у kiotalk публикация уже после подключения. Полезна отдельная ветка ошибки шифрования (EncryptionError) с человеческим сообщением — в egui показать модал «не удалось расшифровать — ключ встречи не совпал». Цена: часы.

### useConnectionState: статусы как в SDK, тосты с точными словами [код]
Суть: `useConnectionState` — обёртка над `connectionStateObserver(room)`, возвращает одно из `"connecting" | "connected" | "reconnecting" | "disconnected"` (прямо текстом в компоненте `ConnectionState`). Компонент `ConnectionStateToast` показывает уведомление-тост только в переходных состояниях, с такими словами: Reconnecting (со спиннером), Connecting (со спиннером), Disconnected; в состоянии Connected тост исчезает (`notification = undefined`). Отдельного тоста «восстановлено» нет — просто молчание.
Где: `components-js/packages/react/src/hooks/useConnectionStatus.ts:16-22`; `components-js/packages/react/src/components/ConnectionState.tsx:13-35` (докстринг с перечнем строк); `components-js/packages/react/src/components/ConnectionStateToast.tsx:22-46`.
Для kiotalk: у kiotalk есть событие `ConnectionStateChanged`, но видимого индикатора состояния нет. Перенять: показывать ненавязчивую плашку «Переподключение…» при reconnecting и «Соединение потеряно» при disconnected, молчать при норме — дешёво (часы), вписывается в egui как статусная строка окна. Точных формулировок цвета в коде нет (цвета живут в CSS-пакете styles, класс `lk-toast-connection-state`) [код: файл Toast.tsx, класс без цвета] — конкретные цвета не найдены.

### useConnectionQualityIndicator: качество как свойство участника, а не метрика [код]
Суть: индикатор качества — это `participant.connectionQuality` (значение из SDK: poor/good/excellent/lost/unknown), обновляемое по событию `ConnectionQualityChanged`; хук лишь подписывается на наблюдателя. Компонент ставит его в data-атрибут `data-lk-quality` и рисует иконку `getConnectionQualityIcon(quality)` — сам «счётчик» считает SDK, UI только отображает.
Где: `components-js/packages/react/src/hooks/useConnectionQualityIndicator.ts:22-33`; `components-js/packages/react/src/components/participant/ConnectionQualityIndicator.tsx:25-35`.
Для kiotalk: болевая точка kiotalk «нет индикатора качества связи» закрывается бесплатно: в Rust SDK у `Participant` есть `connection_quality()` и событие `ConnectionQualityChanged` (проверено в заметке по rust-sdks — см. одноимённую заметку). Достаточно кэшировать значение в модели участника и рисовать 3–4 состояния иконкой. Цена: часы. E2EE не мешает (качество считается по RTT/потерям транспорта).

## Реакция на события

### Сортировка плиток: каскад правил с приоритетом «кто говорит» [код]
Суть: дефолтная сортировка `sortTrackReferences` расставляет плитки так: 1) локальная камера; 2) чужой показ экрана; 3) свой показ экрана; 4) камеры удалённых — внутри по каскаду: говорящие первыми (среди двух говорящих — громче по audioLevel), затем «говорил недавно» (lastSpokeAt, убывание времени), затем реальные треки раньше заглушек, затем включённая камера раньше выключенной, наконец по времени входа (joinedAt). Итог: активный говорящий всплывает наверх, недавно говоривший держится выше, «никогда не говорившие» стабильны по порядку входа.
Где: `components-js/packages/core/src/sorting/sort-track-bundles.ts:13-47, 77-121`; примитивы — `sorting/base-sort-functions.ts:6-40`.
Для kiotalk: в kiotalk говорящий определяется по `ActiveSpeakersChanged`, но списка «последний раз говорил в t» нет. Перенять: хранить per-участник `last_spoke_at: Instant` и в панели участников сортировать: говорящий сейчас → по убыванию last_spoke_at → по времени входа. Дёшево (часы): в `session/run.rs` уже есть обработчик `ActiveSpeakersChanged`, надо только таймстемп записывать.

### useVisualStableUpdate: плитки не «прыгают» — страницы пересобираются точечными перестановками [код]
Суть: анти-прыжковый алгоритм. Пока элементов меньше, чем вмещается, список просто пересортировывается. Как только элементов больше, чем влезает на страницу (`maxItemsOnPage`), включается `updatePages`: новый отсортированный список не применяется целиком, а сравнивается со старым **по страницам**; изменения сводятся к минимальным операциям — swap (добавилось столько же, сколько убралось — пары меняются местами, остальные плитки стоят на месте), drop, add. Плюс `refreshList` сохраняет состояние плитки при замене заглушки реальным треком. Эффект: говорящий «перетекает» на первую страницу, а остальные плитки не мигают; идентичность плитки = participant identity + source.
Где: `components-js/packages/react/src/hooks/useVisualStableUpdate.ts:30-63`; алгоритм — `components-js/packages/core/src/sorting/tile-array-update.ts:81-167` (updatePages, swapItems, refreshList).
Для kiotalk: у kiotalk окно просмотра одно (один экран), но в egui-панели участников тот же принцип применим: при изменении списка не пересоздавать все строки, а обновлять по идентификатору — egui и так это делает по id виджетов; главное — **не сортировать список активнымspeaker-событием мгновенно вплотную к краю списка**. Ценность скорее для будущего мультиплиточного режима. Цена: дни при введении сетки плиток; сейчас — не нужно.

### useRemoteParticipants: список участников через один наблюдатель + «updateOnlyOn» для экономии перерисовок [код]
Суть: список удалённых участников собирается наблюдателем `connectedParticipantsObserver` ( ParticipantConnected/Disconnected + ConnectionStateChanged как минимальный набор событий). Хук принимает `updateOnlyOn` — список дополнительных событий, при которых можно обновлять массив: фильтрация событий снижает частоту перерисовок React-дерева. Тот же паттерн у `useTracks` (`trackReferencesObservable` с `additionalRoomEvents`).
Где: `components-js/packages/react/src/hooks/useRemoteParticipants.ts:7-44`; `useTracks.ts:67-82`.
Для kiotalk: kiotalk уже событие-управляем и сверяет список раз в 5 с (RECONCILE_INTERVAL) — это надёжнее, чем чисто событийный подход. Идея «какие события вообще триггерят пересборку списка» полезна как чек-лист: ParticipantConnected/Disconnected, ConnectionStateChanged, TrackPublished/Unpublished/Muted — у kiotalk покрыто; недостающее — атрибуты участника (см. useParticipantAttributes, не читал детально).

## UX просмотра

### PreJoin: предзвонная страница с настоящими локальными треками, без сервера [код]
Суть: PreJoin работает без соединения: `usePreviewTracks` создаёт реальные локальные аудио/видео треки (`createLocalTracks`) заранее, с мьютексом от гонок и остановкой треков при размонтировании; ошибки устройства отдаются наружу через onError. Выбор устройств — через `MediaDeviceMenu` (список из `useMediaDevices` — наблюдатель devicechange), включённость микрофона/камеры — тумблеры, имя — текстовое поле, кнопка Join активна только после валидации (по умолчанию «имя непустое»). По submit выбор передаётся наверх, и только тогда запрашивается токен. Проп `debug` рисует дамп выбора пользователя.
Чего в текущей версии НЕТ: отдельного теста динамика и видимого индикатора уровня микрофона в PreJoin — не найдено (grep по клону: `AudioVisualizer` существует как компонент визуализации громкости трека, но в PreJoin не подключён).
Где: `components-js/packages/react/src/prefabs/PreJoin.tsx:59-103 (usePreviewTracks), 222-441 (компонент)`, визуализатор — `components/participant/AudioVisualizer.tsx`.
Для kiotalk: болевая точка «в лобби только выбор устройств» — самый ценный перенос. В egui-лобби: открыть WASAPI-захват выбранного микрофона (тот же код, что в звонке — tract уже есть с гейтом/RNNoise), рисовать уровень после обработки, кнопка «проверить звук» играет тестовый тон/запись на выбранном устройстве вывода; выбор устройств сохранять между запусками. Цена: 2–4 дня. Windows-риски нет — тот же WASAPI-путь.

### Сохранение выбора устройств между сессиями: LocalUserChoices в localStorage [код]
Суть: структура `LocalUserChoices` = { username, audioEnabled, audioDeviceId, videoEnabled, videoDeviceId }, дефолты — enabled=true, deviceId='default'; хранится в localStorage под ключом с префиксом lk (`lk-user-choices`), при загрузке мержится с дефолтами (устойчиво к новым полям), есть preventSave/preventLoad. Контроль версий не делается — просто merge. Переключение устройства на живом треке — не в компонентах, а в SDK: `setActiveMediaDevice` → `room.switchActiveDevice(kind, id, exact)`.
Где: `components-js/packages/core/src/persistent-storage/user-choices.ts:4-100`; хук — `hooks/usePersistentUserChoices.ts:31-64`; переключение — `packages/core/src/components/mediaDeviceSelect.ts:31-45`.
Для kiotalk: у kiotalk выбор устройств не персистится (проверять нечем — «есть только выбор устройств» по брифу). Перенять формат: файл конфига (не реестр) { devices: { input, output }, … } + merge с дефолтами при загрузке, устойчивый к появлению новых полей. Смена микрофона на ходу — уже решается пересозданием `NativeAudioSource`. Цена: часы-день.

### RecordingIndicator (meet): красная рамка всего окна + разовый тост при старте записи [код]
Суть: свой компонент meet поверх `useIsRecording` (это `room.isRecording` из SDK — флаг серверной записи комнаты): при записи по всему окну inset-тень красным (`boxShadow var(--lk-danger3) inset`), при переходе false→true — тост «This meeting is being recorded» с 🎥 на 3 секунды. Постоянного баннера нет — рамка и есть постоянный сигнал.
Где: `meet/lib/RecordingIndicator.tsx:5-40`; источник флага — `components-js/packages/react/src/hooks/useIsRecording.ts:16-23`.
Для kiotalk: у kiotalk запись локальная, анонсируется сообщениями recording_started/stopped по каналу данных с повтором раз в 5 с — тот же флаг уже есть в модели. Перенять UI: тонкая постоянная красная рамка окна egui при активной записи + разовая плашка «Идёт запись встречи» при старте. Цена: часы.

### ParticipantTile: состав состояний на плитке участника [код]
Суть: дефолтная плитка показывает: видео/аудио трек или плейсхолдер-картинку при отсутствии; имя (`ParticipantName`); индикаторы мьюта микрофона/камеры (иконка перечёркнутого источника, атрибут data-lk-muted, режимы show: always/muted/unmuted); индикатор качества связи (иконка по connectionQuality, data-lk-quality); индикатор говорящего (рамка/подсветка через useParticipantTile, data-lk-speaking; отключается disableSpeakingIndicator); иконку замка при E2EE-шифровании участника (`useIsEncrypted`); клик по плитке — pin/unpin в layout context; при потере подписки у закреплённой плитки закрепление снимается (handleSubscribe → clear_pin).
Где: `components-js/packages/react/src/components/participant/ParticipantTile.tsx:94-160`; замок — `hooks/useIsEncrypted.ts`; индикаторы — `components/participant/TrackMutedIndicator.tsx:23-53`, `components/participant/ConnectionQualityIndicator.tsx:25-35`.
Для kiotalk: у kiotalk «плитка» — окно просмотра экрана + панель участников. Минимальный набор состояний для панели: имя, мьют микрофона, «говорит» (рамка), качество связи, замок E2EE (у kiotalk всё зашифровано — замок не нужен, но «индикатор шифрования активна» может быть полезен один на окно), статус «показывает экран». Плейсхолдер «трансляция закончилась» вместо чёрного кадра. Цена: 1–2 дня.

### Горячие клавиши: Ctrl/Cmd+Shift+A микрофон, Ctrl/Cmd+Shift+V камера [код]
Суть: свой мини-компонент meet: keydown-обработчик тогглит микрофон/камеру через useTrackToggle.
Где: `meet/lib/KeyboardShortcuts.tsx:7-31`.
Для kiotalk: добавить Ctrl+Shift+A — мьют микрофона (стандарт индустрии), Ctrl+Shift+S — старт/стоп показа экрана. Часы.

## Прочее / за рамками

### Отладка: DebugMode в meet — что показывает разработчику (useStats/StatsOverlay отсутствуют) [код]
Суть: хуки `useStats` и компонент `StatsOverlay` в текущей версии components-js НЕ найдены (grep по всему клону — 0 совпадений; судя по всему удалены после 0.x, проверить нечем). Отладку даёт: (а) `PreJoin debug` — дамп выбора устройств; (б) в meet свой `DebugMode` по Shift+D: room name+sid, опубликованные треки локального участника (sid, kind, размеры видео, текущий битрейт в kbps через track.currentBitrate), таблица permissions локального участника, все удалённые участники с их треками (sid, размеры, статус: unsubscribed / subscribed+enabled / subscribed+disabled, битрейт), переопределение уровня логов (`setLogLevel('debug')`) и пересылка логов SDK в Datadog через `setLogExtension`, комната кладётся в `window.__lk_room` для консоли, дропдаун `room.simulateScenario(...)` — имитация сценариев (signal-reconnect и др.).
Где: `meet/lib/Debug.tsx:10-53 (useDebugMode, Datadog, window.__lk_room), 55-243 (панель), 92-108 (simulateScenario)`.
Для kiotalk: готовый чек-лист debug-оверлея (по F12 в egui): мои треки + битрейт, статусы подписок на чужие треки (subscribed/enabled), качество каждого участника, sid комнаты. `simulateScenario` в Rust SDK — не проверено (в libwebrtc-обёртке может отсутствовать). Цена оверлея: 1–2 дня.

### E2EE: ключ в fragment URL, не на сервере; worker-поток расшифровки [код]
Суть: meet кладёт парольную фразу E2EE в URL-fragment (`/rooms/<id>#<encoded>`), фрагмент браузер на сервер не отправляет; ключ задаётся `ExternalE2EEKeyProvider.setKey` до `room.setE2EEEnabled(true)`; расшифровка идёт в Web Worker (`livekit-client/e2ee-worker`). При ошибке — отдельная ветка DeviceUnsupportedError с человеческим текстом.
Где: `meet/lib/useSetupE2EE.ts:5-15`; `meet/app/page.tsx:46-54` (encodePassphrase в fragment); `meet/app/rooms/[roomName]/PageClientImpl.tsx:115-173`.
Для kiotalk: подход другой (ключ приходит с токеном от сервиса ссылок) — менять не предлагать, но отметить: у meet ключ не покидает клиент вообще; у kiotalk сервис ссылок знает ключ. Улучшение вне текущего скоупа (одна строка).

### Чат, CarouselLayout-пагинация, useSwipe, GridLayout-пагинация [код]
Суть: чат — виджет Chat с состоянием widget (showChat, unreadMessages) в layout context (одной строкой — вне скоупа kiotalk). GridLayout: авторазмер сетки (useGridLayout считает maxTiles по размеру контейнера), пагинация (usePagination), свайп страниц (useSwipe). CarouselLayout: ориентация по пропорциям контейнера, min-размеры плитки 130×140, гистерезис ±0.5 плитки против дребезга пересчёта.
Где: `components/layout/GridLayout.tsx:33-62`; `components/layout/CarouselLayout.tsx:8-11, 48-64`.
Для kiotalk: не применимо сейчас (нет сетки плиток); гистерезис пересчёта — общий приём на будущее.

### MediaDeviceSelect: список устройств с наблюдателем devicechange [код]
Суть: `createMediaDeviceObserver(kind)` подписывается на событие `devicechange` браузера и держит актуальный список устройств; «выдёргивание» устройства обрабатывается на уровне SDK (переключение на дефолт). Параметр `requestPermissions` заставляет enumerateDevices вернуть имена устройств ценой возможного повторного запроса разрешений — в докстринге прямо не советуют включать его до получения превью-трека.
Где: `hooks/useMediaDeviceSelect.ts:11-31 (докстринг про разрешения), 45-85`; наблюдатель — `packages/core/src` (createMediaDeviceObserver).
Для kiotalk: kiotalk уже опрашивает устройства по таймеру раз в 5 с. Идея на Windows: слушать системные WM_DEVICECHANGE/IMMNotificationClient вместо опроса — но таймер 5 с достаточно хорош, менять не обязательно [гипотеза].

## Краткое резюме для kiotalk

1. **Авто-pin/авто-unpin показа экрана** (Показ экрана) — закрывает «нет события "экран закончился" у зрителя»; модель pinned+auto_pinned по trackSid. [код]
2. **Индикатор качества связи** (Стабильность подключения) — participant.connectionQuality из SDK, показывать 3–4 иконки в панели участников. [код]
3. **last_spoke_at-сортировка панели участников** (Реакция на события) — говорящий сейчас → недавние говорившие → по времени входа. [код]
4. **Плашки Reconnecting/Disconnected** (Стабильность подключения) — показывать только в переходных состояниях, молчать в норме. [код]
5. **Лобби с превью микрофона и уровнем** (UX просмотра, PreJoin) — реальный захват до входа + сохранение выбора устройств в конфиг с merge-дефолтами. [код]
6. **Красная рамка окна при записи + разовый тост** (UX просмотра, RecordingIndicator) — флаг у kiotalk уже есть. [код]
7. **Горячие клавиши Ctrl+Shift+A (мьют), Ctrl+Shift+S (показ экрана)** (UX просмотра). [код]
8. **Debug-оверлей по чек-листу meet DebugMode** (Прочее) — треки, битрейты, статусы подписок, room sid. [код]
9. **Прогрев соединения из лобби** (Стабильность подключения, prepareConnection) — спайк применимости к Rust SDK. [код]
10. **Подтверждение choices kiotalk**: dtx=false и red off при E2EE — ровно так же в meet; обновление до `livekit 0.12.1` (NACK-ретрансмиссия Opus) — кандидат №1 против «подводного звука». [код]+[гипотеза]
