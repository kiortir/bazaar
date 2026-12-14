//! Оригинал передаётся по отдельному подписанному разрешению. В канале
//! только порядок дорожек, локальные имена выбирает получатель.
mod copy;
#[cfg(test)]
mod tests;

use super::{
    Binding, Error, Kind, Link, Permission, Position, Result, cancelled,
    disk::Disk,
    frame::{Frame, MAX_MAP, encode},
    protocol::{self, ROOT, Wire, chunks, expect, number, send_chunks},
};
pub(crate) use copy::{Pending, cleanup, location};
use kiotalk_core::recording::{
    manifest::Manifest,
    original::{self, BLOCK_BYTES},
    seal,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};
use zeroize::Zeroizing;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    manifest: Manifest,
    blocks: Vec<Vec<String>>,
}

fn hash(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
fn filename(index: usize) -> String {
    format!("track-{index:04}.wav")
}

impl Inventory {
    fn validate(&self, b: &Binding) -> Result<u64> {
        let m = &self.manifest;
        m.validate().map_err(|_| Error::Inventory)?;
        if b.purpose.processing()
            || m.recording_id != b.recording_id
            || m.duration_ms != b.duration_ms
            || self.blocks.len() != m.participants.len()
            || self.blocks.len() != b.tracks as usize
            || self.blocks.len() > usize::from(u16::MAX)
        {
            return Err(Error::Inventory);
        }
        let mut bytes = 0u64;
        let mut count = 0u64;
        for (i, (track, blocks)) in m.participants.iter().zip(&self.blocks).enumerate() {
            let length = 44 + track.sample_count * 2;
            if track.file != filename(i)
                || length > u64::from(u32::MAX) + 8
                || length.div_ceil(BLOCK_BYTES as u64) != blocks.len() as u64
                || blocks
                    .iter()
                    .any(|h| h.len() != 64 || !h.bytes().all(|c| c.is_ascii_hexdigit()))
            {
                return Err(Error::Inventory);
            }
            count += blocks.len() as u64;
            bytes = bytes.checked_add(length).ok_or(Error::Inventory)?;
        }
        if bytes != b.bytes {
            return Err(Error::Inventory);
        }
        Ok(2 * bytes + count * 16 + MAX_MAP as u64)
    }

    fn positions(&self) -> impl Iterator<Item = (Position, usize, &str)> {
        self.blocks.iter().enumerate().flat_map(|(i, track)| {
            let size = self.manifest.participants[i].sample_count * 2 + 44;
            track.iter().enumerate().map(move |(n, digest)| {
                let len = (size - n as u64 * BLOCK_BYTES as u64).min(BLOCK_BYTES as u64);
                let pos = Position {
                    track: u16::try_from(i).unwrap_or_default(),
                    block: u32::try_from(n).unwrap_or_default(),
                };
                (pos, usize::try_from(len).unwrap_or_default(), digest.as_str())
            })
        })
    }
}

pub(crate) struct Source {
    paths: Vec<PathBuf>,
    map: Inventory,
    description: Vec<u8>,
    expected: String,
}

impl Source {
    pub(crate) fn inspect(folder: &Path, recording: &str, expected: &str, cancel: &AtomicBool) -> Result<Self> {
        let mut blocks: Vec<Vec<String>> = Vec::new();
        let (mut manifest, fp) = original::inspect(folder, recording, cancel, |i, data| {
            if i == blocks.len() {
                blocks.push(Vec::new());
            }
            blocks[i].push(hash(data));
        })?;
        if fp.sha256 != expected {
            return Err(Error::Corrupt);
        }
        let paths = manifest
            .participants
            .iter_mut()
            .enumerate()
            .map(|(i, t)| {
                let path = folder.join(&t.file);
                t.file = filename(i);
                path
            })
            .collect();
        let map = Inventory { manifest, blocks };
        let description = serde_json::to_vec(&map).map_err(|_| Error::Inventory)?;
        if description.len() > MAX_MAP {
            return Err(Error::Inventory);
        }
        Ok(Self {
            paths,
            map,
            description,
            expected: fp.sha256,
        })
    }

    pub(crate) async fn send(&self, link: &mut Link, cancel: &AtomicBool) -> Result<()> {
        let binding = link.permission().binding();
        if binding.input_hash != self.expected {
            return Err(Error::Denied);
        }
        self.map.validate(binding)?;
        let proof = link.sign_inventory(&self.description).await?;
        tokio::select! {
            biased;
            ()=cancelled(cancel)=>Err(Error::Cancelled),
            result=self.write(link,&proof)=>result,
        }
    }

    async fn write(&self, wire: &mut impl Wire, proof: &[u8; 64]) -> Result<()> {
        wire.send(&encode(Kind::Start, ROOT, number(self.description.len())?, proof)?)
            .await?;
        send_chunks(wire, Kind::Map, ROOT, &self.description).await?;
        let resume = wire.receive().await?;
        let frame = Frame::parse(&resume)?;
        let skip = frame.offset as usize;
        if !frame.check(Kind::Credit, ROOT, frame.offset)?.is_empty() || skip > self.map.positions().count() {
            return Err(Error::Frame);
        }
        for (pos, size, expected) in self.map.positions().skip(skip) {
            expect(wire, Kind::Request, pos, 0).await?;
            let path = self.paths[usize::from(pos.track)].clone();
            let bytes = tokio::task::spawn_blocking(move || {
                let (mut file, _) = seal::open_pcm(&path)?;
                file.seek(SeekFrom::Start(u64::from(pos.block) * BLOCK_BYTES as u64))?;
                let mut bytes = Zeroizing::new(vec![0u8; size]);
                file.read_exact(&mut bytes)?;
                Ok::<_, Error>(bytes)
            })
            .await
            .map_err(|_| Error::Storage)??;
            if hash(&bytes) != expected {
                return Err(Error::Corrupt);
            }
            send_chunks(wire, Kind::Data, pos, &bytes).await?;
            expect(wire, Kind::Stored, pos, number(size)?).await?;
        }
        expect(wire, Kind::Complete, ROOT, 0).await?;
        wire.send(&encode(Kind::Receipt, ROOT, 0, &[])?).await?;
        Ok(())
    }
}

pub(crate) struct Resume {
    permission: Permission,
    description_hash: String,
    saved: usize,
    disk: Disk,
}

async fn receive(
    wire: &mut impl Wire,
    permission: &Permission,
    root: &Path,
    quota: u64,
    progress: &AtomicU64,
    partial: &mut Option<Resume>,
) -> Result<(Inventory, Disk)> {
    permission.check()?;
    let meta = protocol::receive_map(wire, permission).await?;
    let map: Inventory = serde_json::from_slice(&meta).map_err(|_| Error::Inventory)?;
    let need = map.validate(permission.binding())?;
    let description_hash = hash(&meta);
    let skip = if let Some(p) = partial {
        if !permission.binding().same_attempt(p.permission.binding())
            || p.description_hash != description_hash
            || p.permission.deadline()? <= std::time::Instant::now()
        {
            *partial = None;
            return Err(Error::Denied);
        }
        p.permission = permission.clone();
        p.saved
    } else {
        *partial = Some(Resume {
            permission: permission.clone(),
            description_hash,
            saved: 0,
            disk: Disk::sized(root, need, quota)?,
        });
        0
    };
    wire.send(&encode(Kind::Credit, ROOT, number(skip)?, &[])?).await?;
    for (pos, size, expected) in map.positions().skip(skip) {
        permission.check()?;
        wire.send(&encode(Kind::Request, pos, 0, &[])?).await?;
        let data = chunks(wire, Kind::Data, pos, size).await?;
        if hash(&data) != expected {
            return Err(Error::Corrupt);
        }
        permission.check()?;
        let mut state = partial.take().ok_or(Error::Storage)?;
        let state = tokio::task::spawn_blocking(move || {
            state.disk.write(pos, data)?;
            state.saved += 1;
            Ok::<_, Error>(state)
        })
        .await
        .map_err(|_| Error::Storage)??;
        progress.store(state.disk.bytes, Ordering::Release);
        *partial = Some(state);
        wire.send(&encode(Kind::Stored, pos, number(size)?, &[])?).await?;
    }
    permission.check()?;
    Ok((map, partial.take().ok_or(Error::Storage)?.disk))
}

pub(crate) async fn fetch(
    link: &mut Link,
    folder: &Path,
    cancel: &AtomicBool,
    progress: &AtomicU64,
    partial: &mut Option<Resume>,
) -> Result<copy::Staged> {
    link.check_target().await?;
    let root = link.root().to_owned();
    let permission = link.permission().clone();
    let (map, disk) = tokio::select! {
        biased;
        ()=cancelled(cancel)=>return Err(Error::Cancelled),
        result=receive(link,&permission,&root,u64::MAX,progress,partial)=>result?,
    };
    // Ожидание подтверждения ограничено таймером канала. Сборка и
    // окончательная проверка идут на диске, пока действуют полномочия.
    let copy = copy::assemble(folder, &permission, &map, disk, cancel)?;
    permission.check()?;
    Ok(copy)
}

pub(crate) async fn confirm(link: &mut Link) -> Result<()> {
    link.send(&encode(Kind::Complete, ROOT, 0, &[])?).await?;
    expect(link, Kind::Receipt, ROOT, 0).await
}
