//! Размер кадра включает заголовок. В канале используются только номера
//! дорожек из подписанного списка, номера блоков и байтовые смещения.
use super::{Error, Result};
use crate::transfer::direct::FRAME;

const HEADER: usize = 16;
pub(super) const PART: usize = FRAME - HEADER;
pub(super) const WINDOW: usize = 16;
pub(super) const MAX_MAP: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum Kind {
    Start = 1,
    Map = 2,
    Request = 3,
    Data = 4,
    Credit = 5,
    Stored = 6,
    Complete = 7,
    Receipt = 8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Position {
    pub track: u16,
    pub block: u32,
}

impl Position {
    pub fn aad(self) -> [u8; 6] {
        let mut data = [0; 6];
        data[..2].copy_from_slice(&self.track.to_be_bytes());
        data[2..].copy_from_slice(&self.block.to_be_bytes());
        data
    }
}

pub(super) struct Frame<'a> {
    pub kind: Kind,
    pub pos: Position,
    pub offset: u32,
    pub payload: &'a [u8],
}

impl<'a> Frame<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        if !(HEADER..=FRAME).contains(&bytes.len()) || bytes[..3] != *b"KT1" {
            return Err(Error::Frame);
        }
        let kind = match bytes[3] {
            1 => Kind::Start,
            2 => Kind::Map,
            3 => Kind::Request,
            4 => Kind::Data,
            5 => Kind::Credit,
            6 => Kind::Stored,
            7 => Kind::Complete,
            8 => Kind::Receipt,
            _ => return Err(Error::Frame),
        };
        let track = u16::from_be_bytes([bytes[4], bytes[5]]);
        let block = u32::from_be_bytes(bytes[6..10].try_into().map_err(|_| Error::Frame)?);
        let offset = u32::from_be_bytes(bytes[10..14].try_into().map_err(|_| Error::Frame)?);
        let length = usize::from(u16::from_be_bytes([bytes[14], bytes[15]]));
        if bytes.len() != HEADER + length {
            return Err(Error::Frame);
        }
        let payload = &bytes[HEADER..];
        Ok(Self {
            kind,
            pos: Position { track, block },
            offset,
            payload,
        })
    }
    pub fn check(&self, kind: Kind, pos: Position, offset: u32) -> Result<&'a [u8]> {
        if self.kind != kind || self.pos != pos || self.offset != offset {
            return Err(Error::Frame);
        }
        Ok(self.payload)
    }
}

pub(super) fn encode(kind: Kind, pos: Position, offset: u32, data: &[u8]) -> Result<Vec<u8>> {
    if data.len() > PART {
        return Err(Error::Frame);
    }
    let mut out = Vec::with_capacity(HEADER + data.len());
    out.extend_from_slice(b"KT1");
    out.push(kind as u8);
    out.extend_from_slice(&pos.track.to_be_bytes());
    out.extend_from_slice(&pos.block.to_be_bytes());
    out.extend_from_slice(&offset.to_be_bytes());
    out.extend_from_slice(&u16::try_from(data.len()).map_err(|_| Error::Frame)?.to_be_bytes());
    out.extend_from_slice(data);
    Ok(out)
}
