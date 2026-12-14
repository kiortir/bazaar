//! Отзыв закрывает оба дескриптора. Отсчёт от начала запроса к службе
//! исключает увеличение срока на время ожидания ответа.
use super::{Arc, DataChannel, Duration, Failure, PeerConnection};
use kiotalk_publication::transfer::{Binding, TTL_MS};
use std::{sync::Mutex, time::Instant};
use tokio::sync::Notify;

struct State {
    until: Instant,
    channel: Option<(PeerConnection, DataChannel)>,
    closed: bool,
}

#[derive(Clone)]
pub struct Permission {
    binding: Arc<Binding>,
    state: Arc<Mutex<State>>,
    pub(crate) changed: Arc<Notify>,
}

fn until(start: Instant, ms: u64) -> Result<Instant, Failure> {
    let now = Instant::now();
    if start > now || !(1..=TTL_MS).contains(&ms) {
        return Err(Failure::Denied);
    }
    let end = start + Duration::from_millis(ms);
    if end <= now {
        return Err(Failure::Denied);
    }
    Ok(end)
}

impl Permission {
    /// # Errors
    /// Недопустимая привязка или срок подтверждённого службой разрешения.
    pub fn new(binding: Binding, requested: Instant, remaining_ms: u64) -> Result<Self, Failure> {
        binding.validate().map_err(|_| Failure::Denied)?;
        let state = State {
            until: until(requested, remaining_ms)?,
            channel: None,
            closed: false,
        };
        Ok(Self {
            binding: Arc::new(binding),
            state: Arc::new(Mutex::new(state)),
            changed: Arc::new(Notify::new()),
        })
    }

    /// # Errors
    /// Продлевать можно только действующий канал с тем же назначением.
    pub fn renew(&self, binding: &Binding, requested: Instant, remaining_ms: u64) -> Result<(), Failure> {
        if self.binding() != binding {
            self.revoke();
            return Err(Failure::Denied);
        }
        let end = until(requested, remaining_ms)?;
        let mut state = self.state.lock().map_err(|_| Failure::Closed)?;
        if state.closed || state.until <= Instant::now() {
            return Err(Failure::Denied);
        }
        state.until = end;
        self.changed.notify_one();
        Ok(())
    }

    pub fn revoke(&self) {
        self.close(true);
    }

    /// Обрыв прямого канала сам по себе не отзывает назначение.
    pub(crate) fn disconnect(&self) {
        self.close(false);
    }

    fn close(&self, revoke: bool) {
        let handles = self.state.lock().ok().and_then(|mut s| {
            s.closed = true;
            if revoke {
                s.until = Instant::now();
            }
            s.channel.take()
        });
        self.changed.notify_one();
        if let Some((pc, dc)) = handles {
            dc.close();
            pc.close();
        }
    }

    pub(crate) fn binding(&self) -> &Binding {
        &self.binding
    }

    pub(crate) fn deadline(&self) -> Result<Instant, Failure> {
        self.state.lock().map(|s| s.until).map_err(|_| Failure::Closed)
    }

    pub(crate) fn check(&self) -> Result<(), Failure> {
        let state = self.state.lock().map_err(|_| Failure::Closed)?;
        if state.closed || state.until <= Instant::now() {
            return Err(Failure::Denied);
        }
        Ok(())
    }

    pub(super) fn send(&self, bytes: &[u8]) -> Result<(), Failure> {
        let state = self.state.lock().map_err(|_| Failure::Closed)?;
        if state.closed || state.until <= Instant::now() {
            return Err(Failure::Denied);
        }
        let (_, dc) = state.channel.as_ref().ok_or(Failure::Closed)?;
        dc.send(bytes, true).map_err(|_| Failure::Closed)
    }

    pub(super) fn attach(&self, pc: &PeerConnection, dc: &DataChannel) -> Result<(), Failure> {
        {
            let mut state = self.state.lock().map_err(|_| Failure::Closed)?;
            if state.closed || state.channel.is_some() || state.until <= Instant::now() {
                return Err(Failure::Denied);
            }
            state.channel = Some((pc.clone(), dc.clone()));
        }
        let guard = self.clone();
        tokio::spawn(async move {
            loop {
                let deadline = match guard.state.lock() {
                    Ok(s) if !s.closed => s.until,
                    _ => return,
                };
                tokio::time::sleep_until(deadline.into()).await;
                if guard.check().is_err() {
                    guard.revoke();
                    return;
                }
            }
        });
        Ok(())
    }
}
