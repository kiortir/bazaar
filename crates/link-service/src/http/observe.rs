//! Опрос сервера звонка. Комната может успеть закрыться и открыться с тем же именем.

use std::{sync::Arc, time::Duration};

use livekit_protocol::participant_info::State;
use tokio::time::{self, MissedTickBehavior};

use super::{
    AppState,
    gate::{Instance, RoomGate},
    v1::now_ms,
};
use crate::presence::{Participant, Snapshot};

pub(super) async fn sample(gate: &dyn RoomGate, instance: Instance) -> Option<Snapshot> {
    let requested_ms = i64::try_from(now_ms()).ok()?;
    let list = gate.participants(instance.name.clone()).await.ok()?;
    let received_ms = i64::try_from(now_ms()).ok()?;
    let after = gate.instances(vec![instance.name.clone()]).await.ok()?;
    if after.as_slice() != std::slice::from_ref(&instance) || received_ms < requested_ms {
        return None;
    }
    let present = list
        .into_iter()
        .filter(|p| p.state() == State::Active)
        .map(|p| Participant {
            account: p.identity,
            connection: p.sid,
        })
        .collect();
    Some(Snapshot {
        name: instance.name,
        sid: instance.sid,
        requested_ms,
        received_ms,
        present,
    })
}

pub(crate) async fn run(state: &AppState) {
    let mut timer = time::interval(Duration::from_secs(15));
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let timeout = Duration::from_secs(5);
    loop {
        timer.tick().await;
        let store = Arc::clone(&state.store);
        if let Ok(now) = i64::try_from(now_ms())
            && !matches!(
                tokio::task::spawn_blocking(move || store.expire_jobs(now)).await,
                Ok(Ok(()))
            )
        {
            log::warn!("Не удалось освободить просроченные задания");
        }
        if !state.cfg.rollout.registration {
            continue;
        }
        let Ok(Ok(rooms)) = time::timeout(timeout, state.gate.instances(Vec::new())).await else {
            continue;
        };
        for room in rooms {
            let Ok(Some(snapshot)) = time::timeout(timeout, sample(state.gate.as_ref(), room)).await else {
                continue;
            };
            if snapshot.present.is_empty() {
                continue;
            }
            let store = Arc::clone(&state.store);
            if !matches!(
                tokio::task::spawn_blocking(move || store.record_snapshot(&snapshot)).await,
                Ok(Ok(()))
            ) {
                log::warn!("Не удалось сохранить снимок подключений");
            }
        }
    }
}
