//! По одному предложению и ответу на попытку. Адреса храним только в
//! оперативной памяти. Служба не принимает и не пересылает кадры файлов.
use super::v1::Code;
use crate::jobs::Grant;
use kiotalk_publication::transfer::{Binding, Operation, Reply, Side, Signal};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Default)]
pub(super) struct Hub(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    exchanges: HashMap<String, Exchange>,
    usage: HashMap<String, (Instant, u16)>,
}

impl State {
    fn charge(&mut self, grant: &Grant, now: Instant) -> Result<(), Code> {
        let account = match grant.side {
            Side::Source => &grant.binding.source.account_id,
            Side::Target => &grant.binding.target.account_id,
        };
        self.usage.retain(|_, (end, _)| *end > now);
        if self.usage.len() >= 1024 && !self.usage.contains_key(account) {
            return Err(Code::RateLimited);
        }
        let (_, count) = self
            .usage
            .entry(account.clone())
            .or_insert((now + Duration::from_secs(60), 0));
        if *count >= 240 {
            return Err(Code::RateLimited);
        }
        *count += 1;
        Ok(())
    }
}

struct Exchange {
    binding: Binding,
    until: Instant,
    created: Instant,
    offer: Option<Signal>,
    answer: Option<Signal>,
}

fn incoming(op: &Operation, body: &[u8]) -> Result<Option<Signal>, Code> {
    Ok(match op {
        Operation::Send { body_sha256, .. }
            if !body.is_empty() && format!("{:x}", Sha256::digest(body)) == *body_sha256 =>
        {
            Some(serde_json::from_slice::<Signal>(body).map_err(|_| Code::BadRequest)?)
        }
        Operation::Send { .. } => return Err(Code::BadRequest),
        _ if body.is_empty() => None,
        _ => return Err(Code::BadRequest),
    })
}

fn channel_key(binding: &Binding) -> String {
    match &binding.purpose {
        kiotalk_publication::transfer::Purpose::Processing => binding.job_id.clone(),
        kiotalk_publication::transfer::Purpose::Original { download_id, .. } => format!("wav:{download_id}"),
    }
}

impl Hub {
    pub(super) fn handle(&self, mut grant: Grant, op: &Operation, body: &[u8]) -> Result<Reply, Code> {
        let incoming = incoming(op, body)?;
        let mut state = self.0.lock().map_err(|_| Code::Unavailable)?;
        let now = Instant::now();
        state.charge(&grant, now)?;
        let all = &mut state.exchanges;
        all.retain(|_, e| e.until > now);
        let job = channel_key(&grant.binding);
        let until = now + Duration::from_millis(grant.remaining_ms);
        if matches!(op, Operation::Open) {
            self.open(all, &grant.binding, now, until)?;
        }
        let exchange = all.get_mut(&job).ok_or(Code::NotFound)?;
        if now.duration_since(exchange.created) >= Duration::from_secs(60) {
            exchange.offer = None;
            exchange.answer = None;
        }
        let binding = &exchange.binding;
        grant.binding.transfer_id.clone_from(&binding.transfer_id);
        grant.binding.challenge.clone_from(&binding.challenge);
        if *binding != grant.binding {
            return Err(Code::Forbidden);
        }
        let mut reply = Reply {
            binding: grant.binding,
            remaining_ms: grant.remaining_ms,
            sequence: 0,
            signal: None,
        };
        match op {
            Operation::Open => exchange.until = until,
            Operation::Read { transfer_id, after_seq } if transfer_id == &binding.transfer_id && *after_seq <= 2 => {
                let (seq, remote) = match grant.side {
                    Side::Source => (2, &exchange.answer),
                    Side::Target => (1, &exchange.offer),
                };
                if *after_seq < seq && remote.is_some() {
                    reply.sequence = seq;
                    reply.signal.clone_from(remote);
                } else {
                    reply.sequence = *after_seq;
                }
            }
            Operation::Send { transfer_id, .. } if transfer_id == &binding.transfer_id => {
                let signal = incoming.ok_or(Code::BadRequest)?;
                if now.duration_since(exchange.created) >= Duration::from_secs(60) {
                    return Err(Code::Conflict);
                }
                let offer = match grant.side {
                    Side::Source => None,
                    Side::Target => exchange.offer.as_ref(),
                };
                binding
                    .verify(grant.side, &signal, offer)
                    .map_err(|_| Code::Forbidden)?;
                let (seq, slot) = match grant.side {
                    Side::Source => (1, &mut exchange.offer),
                    Side::Target => (2, &mut exchange.answer),
                };
                if slot.as_ref().is_some_and(|prev| prev.signature != signal.signature) {
                    return Err(Code::Conflict);
                }
                *slot = Some(signal);
                reply.sequence = seq;
            }
            Operation::Close { transfer_id } if transfer_id == &binding.transfer_id => {
                all.remove(&job);
                reply.remaining_ms = 0;
            }
            _ => return Err(Code::NotFound),
        }
        Ok(reply)
    }

    fn open(
        &self,
        all: &mut HashMap<String, Exchange>,
        binding: &Binding,
        now: Instant,
        until: Instant,
    ) -> Result<(), Code> {
        let job = &channel_key(binding);
        if let Some(previous) = all.get(job) {
            if previous.binding.fence > binding.fence {
                return Err(Code::StaleFence);
            }
            if previous.binding.fence == binding.fence {
                return Ok(());
            }
            all.remove(job);
        }
        if all.len() >= 256
            || [&binding.source, &binding.target].iter().any(|p| {
                all.values()
                    .filter(|e| {
                        e.binding.source.account_id == p.account_id || e.binding.target.account_id == p.account_id
                    })
                    .count()
                    >= 4
            })
        {
            return Err(Code::RateLimited);
        }
        all.insert(
            job.clone(),
            Exchange {
                binding: binding.clone(),
                until,
                created: now,
                offer: None,
                answer: None,
            },
        );
        self.expire(job.clone(), binding.transfer_id.clone());
        Ok(())
    }

    fn expire(&self, job: String, id: String) {
        let weak = Arc::downgrade(&self.0);
        tokio::spawn(async move {
            loop {
                let deadline = {
                    let Some(hub) = weak.upgrade() else { return };
                    let Ok(mut state) = hub.lock() else { return };
                    let all = &mut state.exchanges;
                    let Some(entry) = all.get_mut(&job).filter(|e| e.binding.transfer_id == id) else {
                        return;
                    };
                    let now = Instant::now();
                    if entry.until <= now {
                        all.remove(&job);
                        return;
                    }
                    let clear_at = entry.created + Duration::from_secs(60);
                    if clear_at <= now {
                        entry.offer = None;
                        entry.answer = None;
                        entry.until
                    } else {
                        entry.until.min(clear_at)
                    }
                };
                tokio::time::sleep_until(deadline.into()).await;
            }
        });
    }
}
