//! Подтверждение и возобновление опираются только на таблицу сохранённых
//! блоков получателя. Незавершённый буфер кадра в таблицу не попадает.
use super::{Arc, Binding, Bundle, Error, Mutex, Path, Permission, Position, Result, disk::Disk};
use sha2::{Digest, Sha256};
use std::time::Instant;
use zeroize::Zeroizing;

pub(super) struct Partial {
    pub map: Arc<Bundle<()>>,
    inner: Arc<Mutex<State>>,
}

struct State {
    permission: Permission,
    processing_until: Option<Instant>,
    disk: Option<Disk>,
}

impl State {
    fn deadline(&mut self) -> Result<Instant> {
        let until = match self.processing_until {
            Some(end) => end,
            None => self.permission.deadline()?,
        };
        if self.disk.is_none() || Instant::now() >= until {
            self.disk = None;
            return Err(Error::Denied);
        }
        Ok(until)
    }

    fn active(&mut self) -> Result<&mut Disk> {
        self.deadline()?;
        self.disk.as_mut().ok_or(Error::Denied)
    }
}

impl Partial {
    pub async fn new(root: &Path, permission: &Permission, map: Bundle<()>, quota: u64) -> Result<Self> {
        permission.check()?;
        let path = root.to_owned();
        let (disk, map) = tokio::task::spawn_blocking(move || Disk::create(&path, &map, quota).map(|disk| (disk, map)))
            .await
            .map_err(|_| Error::Storage)??;
        permission.check()?;
        let inner = Arc::new(Mutex::new(State {
            permission: permission.clone(),
            processing_until: None,
            disk: Some(disk),
        }));
        let weak = Arc::downgrade(&inner);
        tokio::spawn(async move {
            loop {
                let (deadline, changed) = {
                    let Some(inner) = weak.upgrade() else { return };
                    let Ok(mut state) = inner.lock() else { return };
                    let Ok(until) = state.deadline() else { return };
                    (until, state.permission.changed.clone())
                };
                tokio::select! {
                    () = tokio::time::sleep_until(deadline.into()) => (),
                    () = changed.notified() => (),
                }
            }
        });
        Ok(Self {
            map: Arc::new(map),
            inner,
        })
    }

    pub fn resume(&self, permission: &Permission) -> Result<()> {
        permission.check()?;
        let mut state = self.inner.lock().map_err(|_| Error::Storage)?;
        state.deadline()?;
        if !state.permission.binding().same_attempt(permission.binding()) {
            state.disk = None;
            return Err(Error::Denied);
        }
        state.permission.changed.notify_one();
        state.permission = permission.clone();
        Ok(())
    }

    pub fn check(&self) -> Result<()> {
        self.inner.lock().map_err(|_| Error::Storage)?.deadline().map(|_| ())
    }

    pub fn binding(&self) -> Result<Binding> {
        let mut state = self.inner.lock().map_err(|_| Error::Storage)?;
        state.deadline()?;
        Ok(state.permission.binding().clone())
    }

    // После подтверждения загрузки сроком управляет только ответ на
    // heartbeat попытки. Продлевать уже удалённую копию нельзя.
    pub fn renew(&self, until: Instant) -> Result<()> {
        let mut state = self.inner.lock().map_err(|_| Error::Storage)?;
        state.deadline()?;
        state.processing_until = Some(until);
        state.permission.changed.notify_one();
        state.deadline().map(|_| ())
    }

    pub fn saved(&self) -> u64 {
        self.inner
            .lock()
            .ok()
            .and_then(|mut state| state.active().ok().map(|disk| disk.bytes))
            .unwrap_or_default()
    }

    pub fn erase(&self) {
        if let Ok(mut state) = self.inner.lock() {
            state.disk = None;
            state.permission.changed.notify_one();
        }
    }

    pub fn has(&self, pos: Position) -> Result<bool> {
        Ok(self.inner.lock().map_err(|_| Error::Storage)?.active()?.has(pos))
    }

    fn read(&self, pos: Position) -> Result<Zeroizing<Vec<u8>>> {
        self.inner.lock().map_err(|_| Error::Storage)?.active()?.read(pos)
    }

    pub fn stream(
        &self,
        track: u16,
        out: &mut dyn std::io::Write,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<()> {
        let t = self.map.tracks.get(usize::from(track)).ok_or(Error::Inventory)?;
        for n in 0..t.block_hashes.len() {
            let block = u32::try_from(n).map_err(|_| Error::Inventory)?;
            let bytes = self.read(Position { track, block })?;
            for part in bytes.chunks(64 * 1024) {
                if cancel.load(std::sync::atomic::Ordering::Acquire) {
                    return Err(Error::Cancelled);
                }
                self.check()?;
                out.write_all(part)?;
            }
        }
        Ok(())
    }

    pub async fn save(&self, pos: Position, bytes: Zeroizing<Vec<u8>>) -> Result<()> {
        let map = self.map.clone();
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let track = map.tracks.get(usize::from(pos.track)).ok_or(Error::Frame)?;
            if !track.valid_block(pos.block, &bytes) {
                return Err(Error::Corrupt);
            }
            let mut state = inner.lock().map_err(|_| Error::Storage)?;
            state.active()?.write(pos, bytes)?;
            state.deadline()?;
            Ok(())
        })
        .await
        .map_err(|_| Error::Storage)?
    }

    pub async fn verify(&self, binding: &Binding) -> Result<()> {
        let map = self.map.clone();
        let inner = self.inner.clone();
        let expected = binding.input_hash.clone();
        tokio::task::spawn_blocking(move || {
            if map.input_hash().map_err(|_| Error::Inventory)? != expected {
                return Err(Error::Corrupt);
            }
            for (index, t) in map.tracks.iter().enumerate() {
                let track = u16::try_from(index).map_err(|_| Error::Inventory)?;
                let mut hash = Sha256::new();
                let mut len = 0;
                for number in 0..t.block_hashes.len() {
                    let block = u32::try_from(number).map_err(|_| Error::Inventory)?;
                    let bytes = inner
                        .lock()
                        .map_err(|_| Error::Storage)?
                        .active()?
                        .read(Position { track, block })?;
                    hash.update(&*bytes);
                    len += bytes.len() as u64;
                }
                if len != t.bytes || format!("{:x}", hash.finalize()) != t.sha256 {
                    return Err(Error::Corrupt);
                }
            }
            Ok(())
        })
        .await
        .map_err(|_| Error::Storage)??;
        self.check()
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        self.erase();
    }
}
