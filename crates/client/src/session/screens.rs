//! Показ экрана на стороне сессии: подписка зрителя, сторож застоя кадров и конец показа.

use std::time::{Duration, Instant};

use livekit::prelude::*;
use tokio::sync::mpsc;

use crate::share::capture::ScreenShare;
use crate::share::view::Watch;

use super::{SUBSCRIPTION_SPACING, Sharing, UiEvent};

/// Можно ли слать разворот подписки: с прошлого сигнала прошло не меньше `spacing`.
pub(crate) fn subscription_signal_allowed(last_signal: Option<Duration>, spacing: Duration) -> bool {
    last_signal.is_none_or(|since| since >= spacing)
}

/// Подписка держится на весь показ: «Смотрю» управляет только приёмом, чужие экраны не
/// отписываются. Повторная подписка после отписки не восстанавливает приём (2026-11-24:
/// offer и answer здоровы, трек в клиент не приходит; лечат только переподключение или
/// републикация), поэтому надёжность показа дороже экономии канала.
pub(crate) fn sync_subscriptions(
    room: &Room,
    watch: &Watch,
    last_signal: &mut Option<Instant>,
) -> Option<RemoteVideoTrack> {
    let mut watched_track = None;
    for participant in room.remote_participants().values() {
        let watched = watch.identity() == Some(participant.identity().as_str());
        for publication in participant.track_publications().into_values() {
            if publication.source() != TrackSource::Screenshare {
                continue;
            }
            if !publication.is_desired() || publication.track().is_none() {
                let since = last_signal.map(|at| at.elapsed());
                if subscription_signal_allowed(since, SUBSCRIPTION_SPACING) {
                    log::debug!("сверка: экран {} → запрашиваю подписку", participant.identity());
                    publication.set_subscribed(true);
                    *last_signal = Some(Instant::now());
                }
            }
            if watched {
                if let Some(RemoteTrack::Video(track)) = publication.track() {
                    watched_track = Some(track);
                }
            }
        }
    }
    watched_track
}

/// Пора ли разворачивать подписку сторожем застоя: зритель смотрит живой показ, но кадры
/// не приходят дольше `stall`, а предыдущая развёртка (если была) отстояла дольше `cooldown`.
/// Пауза с начала ожидания первого кадра (`None`) — не застой: повтор запроса и повторение
/// ключевого кадра сами доводят приём.
/// Застой кадров приёма: зритель смотрит живой показ, а кадры не приходят дольше `stall`.
pub(crate) fn frames_stalled(idle: Option<Duration>, watching_live: bool, stall: Duration) -> bool {
    watching_live && idle.is_some_and(|idle| idle >= stall)
}

/// Публикует ли сам участник экран прямо сейчас.
pub(crate) fn local_shares_screen(local: &LocalParticipant) -> bool {
    local
        .track_publications()
        .values()
        .any(|publication| publication.source() == TrackSource::Screenshare)
}

/// Заканчивает показ и сообщает окну. Поколение — то, под которым показ
/// останавливался: поздний Idle не перезапишет новый старт (OW-13).
pub(crate) async fn stop_share(
    local: &LocalParticipant,
    share: ScreenShare,
    session: u64,
    generation: u64,
    tx: &mpsc::UnboundedSender<UiEvent>,
) {
    if let Err(error) = share.stop(local).await {
        log::warn!("показ экрана: {error}");
    }
    let _ = tx.send(UiEvent::Sharing {
        session,
        state: Sharing::Idle,
        generation,
    });
}
