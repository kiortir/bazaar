# Каталог изученных проектов

Дата среза исходников: 2 декабря 2026 (свежие копии репозиториев на этот день).
Каждому проекту соответствует заметка с доказательствами в папке `projects/`.

## Как отбирали

Искали открытые проекты голосовых чатов и показа экрана, которые построены на
LiveKit, плюс несколько крупных проектов на других серверах — по просьбе
задачи стек не важен, важны приёмы, которые переносятся на любой WebRTC-стек
(и помечены в заметках, переносится ли приём на LiveKit).

Критерии отбора:

- исходники открыты и доступны для чтения (не только демо и сайт);
- сценарий близок к нашему: голос + показ экрана + комнаты;
- проект живой (свежие коммиты) либо заметно повлиял на экосистему;
- лицензия зафиксирована, чтобы понимать, что можно брать как код, а что только как идею.

## Проекты на LiveKit

| Проект | Что это | Стек клиента | Сервер | Лицензия | Коммит | Заметка |
|---|---|---|---|---|---|---|
| [gethopp/hopp](https://github.com/gethopp/hopp) | Парное программирование и показ экрана с общей мышью, аннотациями и удалённым управлением | Rust `hopp_core` (захват экрана + WebRTC/LiveKit, нативные окна на winit/iced/wgpu) внутри Tauri-приложения | Go (Echo) + Postgres + Redis, свой LiveKit в selfhost | AGPL-3.0 | 2026-11-09 | `projects/hopp.md` |
| [gethopp/rust-sdks](https://github.com/gethopp/rust-sdks) (ветка `hopp`) | Форк официального LiveKit Rust SDK: свой libwebrtc, задержка буфера, кодеки для показа экрана | Rust | — | Apache-2.0 | 2026-08-03 (ветка `hopp`) | `projects/hopp-rust-sdks-fork.md` |
| [livekit/client-sdk-js](https://github.com/livekit/client-sdk-js) | Официальный JavaScript-клиент LiveKit: переподключение, качество связи, подписки, звук | TypeScript | — | Apache-2.0 | 2026-12-02 | `projects/livekit-client-sdk-js.md` |
| [livekit/components-js](https://github.com/livekit/components-js) + [livekit-examples/meet](https://github.com/livekit-examples/meet) | Готовые React-компоненты (PreJoin, плитки, индикаторы качества) и эталонное приложение «встречи» на них | React / Next.js | Next.js API | Apache-2.0 | 2026-12-01 / 2026-11-23 | `projects/livekit-components-and-meet.md` |
| [livekit/rust-sdks](https://github.com/livekit/rust-sdks) | Официальный Rust SDK — тот, на котором собран kiotalk (заперт на 0.12.0) | Rust | — | Apache-2.0 | 2026-12-02 | `projects/livekit-rust-sdk.md` |
| [livekit/livekit](https://github.com/livekit/livekit) + [livekit/protocol](https://github.com/livekit/protocol) + [livekit/livekit-cli](https://github.com/livekit/livekit-cli) | Сервер LiveKit (SFU), протокол и утилита `lk` | — | Go | Apache-2.0 | 2026-12-02 / 2026-12-01 | `projects/livekit-server-protocol-cli.md` |
| [element-hq/element-call](https://github.com/element-hq/element-call) + [element-hq/lk-jwt-service](https://github.com/element-hq/lk-jwt-service) | Звонки и встречи в Matrix поверх LiveKit с обязательным E2EE — единственный крупный прод с E2EE на LiveKit | React (логика LiveKit в `matrix-js-sdk`) | lk-jwt-service (Rust) + вебхуки | AGPL-3.0 | 2026-12-02 | `projects/element-call.md` |
| [stoatchat/stoatchat](https://github.com/stoatchat/stoatchat) + [stoatchat/for-web](https://github.com/stoatchat/for-web) | Stoat (бывший Revolt) — командный чат с голосовыми каналами на LiveKit | Solid (for-web) | Rust | AGPL-3.0 (отдельные крейты со своей лицензией); компоненты LiveKit для Solid — MIT | 2026-11-28 / 2026-11-30 | `projects/discord-like-voice.md` |
| [rafaelcg/pqp](https://github.com/rafaelcg/pqp) | Открытая альтернатива Discord: мелкие звонки идут напрямую между участниками, крупные — через LiveKit | TS | Go | AGPL-3.0 | 2026-11-30 | `projects/discord-like-voice.md` |
| [Pedrom2002/rushtalk](https://github.com/Pedrom2002/rushtalk) | Голосовой чат для игроков: Tauri, собственный звуковой движок на Rust, LiveKit | Rust (Tauri) + Svelte | Go | MIT | 2026-04-20 (без коммитов 7+ месяцев) | `projects/discord-like-voice.md` |
| [Warcryer/client](https://github.com/Warcryer/client) | Клиент голосового чата на Tauri + LiveKit для Windows | Rust (Tauri) | — | MIT | 2026-11-26 | `projects/discord-like-voice.md` |
| [suitenumerique/meet](https://github.com/suitenumerique/meet) (La Suite Meet) | Видеовстречи французской государственной «La Suite», на LiveKit | React | Django (Python) | MIT | 2026-12-01 | `projects/lasuite-meet.md` |
| [OpenVidu/openvidu](https://github.com/OpenVidu/openvidu) + [OpenVidu/openvidu-livekit](https://github.com/OpenVidu/openvidu-livekit) + [OpenVidu/client-sdk-js](https://github.com/OpenVidu/client-sdk-js) | Платформа видеозвонков поверх LiveKit с готовыми Angular-компонентами и панелью управления; сервер и JS-клиент — их форки официальных репозиториев LiveKit | Angular (готовой React-библиотеки нет) | Go (форк LiveKit) / Docker Community | Apache-2.0 | 2026-12-02 / 2026-12-01 | `projects/openvidu.md` |
| [DaccordProject/accordserver](https://github.com/DaccordProject/accordserver) | Discord-подобный чат (Daccord) со звуковыми комнатами на LiveKit | Flutter | Rust | **лицензии нет** — код открыт для чтения, но не является open source | 2026-11-20 | `projects/discord-like-voice.md` |

## Проекты не на LiveKit — изучены как источник общих приёмов

| Проект | Что это | Сервер | Лицензия | Коммит | Заметка |
|---|---|---|---|---|---|
| [jitsi/jitsi-meet](https://github.com/jitsi/jitsi-meet) | Крупнейший открытый видеочат; десятки лет обкатки слабых сетей, больших комнат и ошибок устройств | Jitsi Videobridge | Apache-2.0 | 2026-12-02 | `projects/jitsi-meet.md` |
| [miroslavpejic85/mirotalksfu](https://github.com/miroslavpejic85/mirotalksfu) | Лёгкий видеочат через браузер с множеством настроек качества и экрана | mediasoup | AGPL-3.0 | 2026-12-02 | `projects/mirotalksfu.md` |

В заметках этих двух проектов приёмы, завязанные на «чужой» сервер, помечены
отдельно — переносится ли приём на LiveKit и наш клиент.

## Служебная заметка

Помимо заметок по проектам есть ещё одна, не привязанная к проекту:
`projects/rust-sdk-api-check.md` — сверка того, какие из найденных в чужих
проектах механизмов **уже есть** в той версии LiveKit Rust SDK, на которой
собран kiotalk (0.12.0). Проверка сделана поиском по локальной копии исходников
крейтов тех же версий, что записаны в нашем `Cargo.lock`; это не сборка и не
прогон. Заметка нужна, чтобы отличать «надо дописать» от «надо только включить».

## Лицензии: что это значит для kiotalk

- **Apache-2.0 и MIT** (все официальные репозитории LiveKit, La Suite Meet, Rushtalk,
  Warcryer, Jitsi) — можно смотреть код и переносить решения в наш код, сохраняя
  уведомление об авторстве при прямом копировании.
- **AGPL-3.0** (Hopp, Element Call, lk-jwt-service, Stoat, for-web, pqp, MirotalkSFU) —
  берём только механики и идеи; код не копируем, чтобы не создавать обязательств
  по открытию нашего кода.
- **Без лицензии** (Daccord) — по правам это не open source: смотрим только как
  пользователь (документация, поведение), код не цитируем и не опираемся на него.

## Что осталось неподтверждённым

- Число звёзд и размер сообщества по большинству проектов не сверялись —
  в каталог не включены, чтобы не давать непроверенных цифр.
- Существование открытого кода у Warcryer подтверждено только наличием репозитория
  `Warcryer/client`; насколько он рабочий — см. заметку.
- У OpenVidu отдельные репозитории `openvidu-browser` и `openvidu-components-react`
  не существуют: SDK второй версии и старые компоненты лежат в ветке `v2` монорепозитория
  `OpenVidu/openvidu`; выводы по ним в заметке сделаны только там, где код совпал
  с основной веткой.
