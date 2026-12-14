//! Получатель запрашивает только недостающие блоки. Промежуточные
//! подтверждения окна ограничивают очередь и не означают сохранение блока.
use super::{
    Bundle, Download, Error, Frame, Kind, Link, Partial, Path, Permission, Position, Received, Result, Upload, frame,
    parse,
};
use frame::{MAX_MAP, PART, WINDOW, encode};
use zeroize::Zeroizing;

pub(super) trait Wire {
    fn send(&mut self, bytes: &[u8]) -> impl Future<Output = Result<()>> + Send;
    fn receive(&mut self) -> impl Future<Output = Result<Vec<u8>>> + Send;
}

impl Wire for Link {
    async fn send(&mut self, bytes: &[u8]) -> Result<()> {
        Ok(Link::send(self, bytes).await?)
    }
    async fn receive(&mut self) -> Result<Vec<u8>> {
        Ok(Link::receive(self).await?)
    }
}

pub(super) const ROOT: Position = Position { track: 0, block: 0 };

pub(super) fn number(value: usize) -> Result<u32> {
    u32::try_from(value).map_err(|_| Error::Frame)
}

pub(super) async fn expect(wire: &mut impl Wire, kind: Kind, pos: Position, offset: u32) -> Result<()> {
    let bytes = wire.receive().await?;
    let frame = Frame::parse(&bytes)?;
    if !frame.check(kind, pos, offset)?.is_empty() {
        return Err(Error::Frame);
    }
    Ok(())
}

pub(super) async fn send_chunks(wire: &mut impl Wire, kind: Kind, pos: Position, bytes: &[u8]) -> Result<()> {
    for (i, part) in bytes.chunks(PART).enumerate() {
        let start = i * PART;
        let packet = Zeroizing::new(encode(kind, pos, number(start)?, part)?);
        wire.send(&packet).await?;
        let end = start + part.len();
        if (i + 1) % WINDOW == 0 && end < bytes.len() {
            expect(wire, Kind::Credit, pos, number(end)?).await?;
        }
    }
    Ok(())
}

pub(super) async fn chunks(wire: &mut impl Wire, kind: Kind, pos: Position, size: usize) -> Result<Zeroizing<Vec<u8>>> {
    let mut data = Zeroizing::new(Vec::with_capacity(size));
    while data.len() < size {
        let packet = Zeroizing::new(wire.receive().await?);
        let frame = Frame::parse(&packet)?;
        let piece = frame.check(kind, pos, number(data.len())?)?;
        if piece.len() != PART.min(size - data.len()) {
            return Err(Error::Frame);
        }
        data.extend_from_slice(piece);
        if data.len() % (PART * WINDOW) == 0 && data.len() < size {
            wire.send(&encode(Kind::Credit, pos, number(data.len())?, &[])?).await?;
        }
    }
    Ok(data)
}

pub(super) async fn upload(
    wire: &mut impl Wire,
    source: &Upload,
    map: &Bundle<()>,
    signature: &[u8; 64],
    hash: &str,
) -> Result<()> {
    wire.send(&encode(
        Kind::Start,
        ROOT,
        number(source.description.len())?,
        signature,
    )?)
    .await?;
    send_chunks(wire, Kind::Map, ROOT, &source.description).await?;
    let mut last = None;
    loop {
        let bytes = wire.receive().await?;
        let request = Frame::parse(&bytes)?;
        if request.kind == Kind::Complete {
            if request.check(Kind::Complete, ROOT, 0)? != hash.as_bytes() {
                return Err(Error::Corrupt);
            }
            wire.send(&encode(Kind::Receipt, ROOT, 0, &[])?).await?;
            return Ok(());
        }
        let pos = request.pos;
        let index = usize::from(pos.track);
        if !request.check(Kind::Request, pos, 0)?.is_empty()
            || last.is_some_and(|p| p >= (pos.track, pos.block))
            || map.tracks.get(index).and_then(|t| t.block_length(pos.block)).is_none()
        {
            return Err(Error::Frame);
        }
        let audio = source.audio.clone();
        let data = tokio::task::spawn_blocking(move || {
            let mut bundle = audio.lock().map_err(|_| Error::Storage)?;
            let t = bundle.tracks.get_mut(index).ok_or(Error::Frame)?;
            t.read_block(pos.block).map(Zeroizing::new).map_err(|_| Error::Corrupt)
        })
        .await
        .map_err(|_| Error::Storage)??;
        send_chunks(wire, Kind::Data, pos, &data).await?;
        expect(wire, Kind::Stored, pos, number(data.len())?).await?;
        last = Some((pos.track, pos.block));
    }
}

async fn inventory(wire: &mut impl Wire, permission: &Permission) -> Result<Bundle<()>> {
    let map = receive_map(wire, permission).await?;
    parse(permission.binding(), &map)
}

pub(super) async fn receive_map(wire: &mut impl Wire, permission: &Permission) -> Result<Zeroizing<Vec<u8>>> {
    let bytes = wire.receive().await?;
    let start = Frame::parse(&bytes)?;
    let size = start.offset as usize;
    if !(1..=MAX_MAP).contains(&size) {
        return Err(Error::Inventory);
    }
    let signature = start
        .check(Kind::Start, ROOT, start.offset)?
        .try_into()
        .map_err(|_| Error::Frame)?;
    let map = chunks(wire, Kind::Map, ROOT, size).await?;
    let binding = permission.binding();
    binding
        .verify_inventory(&map, signature)
        .map_err(|_| Error::Inventory)?;
    Ok(map)
}

pub(super) async fn download(
    wire: &mut impl Wire,
    download: &mut Download,
    root: &Path,
    permission: &Permission,
    quota: u64,
) -> Result<Received> {
    let map = inventory(wire, permission).await?;
    match &download.partial {
        Some(partial) => partial.resume(permission)?,
        None => download.partial = Some(Partial::new(root, permission, map, quota).await?),
    }
    let partial = download.partial.as_ref().ok_or(Error::Storage)?;
    for (i, t) in partial.map.tracks.iter().enumerate() {
        let track = u16::try_from(i).map_err(|_| Error::Inventory)?;
        for n in 0..t.block_hashes.len() {
            let pos = Position {
                track,
                block: number(n)?,
            };
            if partial.has(pos)? {
                continue;
            }
            let size = t.block_length(pos.block).ok_or(Error::Inventory)?;
            wire.send(&encode(Kind::Request, pos, 0, &[])?).await?;
            let data = chunks(wire, Kind::Data, pos, size).await?;
            permission.check()?;
            partial.save(pos, data).await?;
            download
                .progress
                .store(partial.saved(), std::sync::atomic::Ordering::Release);
            wire.send(&encode(Kind::Stored, pos, number(size)?, &[])?).await?;
        }
    }
    let binding = permission.binding();
    partial.verify(binding).await?;
    permission.check()?;
    let hash = binding.input_hash.as_bytes();
    // До закрытия канала даём источнику прочитать Complete. Если он уже
    // отключился, назначение всё равно подтверждается отдельно у службы.
    let finish = async {
        wire.send(&encode(Kind::Complete, ROOT, 0, hash)?).await?;
        expect(wire, Kind::Receipt, ROOT, 0).await
    };
    match finish.await {
        Ok(()) | Err(Error::Interrupted) => (),
        Err(e) => return Err(e),
    }
    partial.check()?;
    Ok(Received(download.partial.take().ok_or(Error::Storage)?))
}
