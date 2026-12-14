//! Запросы без сессии встречи. Для продолжения нужен сильный `ETag` исходного
//! файла и ровно тот диапазон, который отсутствует на диске.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::atomic::Ordering,
    time::Duration,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT};

use super::super::Asset;
use super::{Failure, Monitor, Result, Signed, files};

const INDEX: &str = "https://github.com/kiortir/bazaar/releases/download/asr-catalog/index.json";

pub(super) struct Response {
    pub status: u16,
    pub tag: Option<String>,
    pub range: Option<String>,
    pub length: Option<u64>,
    pub body: Box<dyn Read>,
}
pub(super) trait Source {
    fn get(&self, url: &str, partial: Option<(u64, &str)>) -> Result<Response>;
}

pub(super) struct Web(ureq::Agent);

impl Web {
    pub fn new() -> Self {
        Self(
            ureq::AgentBuilder::new()
                .redirects(0)
                .timeout_connect(Duration::from_secs(10))
                .timeout_read(Duration::from_secs(20))
                .timeout_write(Duration::from_secs(10))
                .build(),
        )
    }
}

fn approved(url: &url::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.fragment().is_none()
        && matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "objects.githubusercontent.com"
                    | "release-assets.githubusercontent.com"
                    | "github-releases.githubusercontent.com"
            )
        )
}

impl Source for Web {
    fn get(&self, url: &str, partial: Option<(u64, &str)>) -> Result<Response> {
        let mut location = url::Url::parse(url).map_err(|_| Failure::Source)?;
        for _ in 0..5 {
            if !approved(&location) {
                return Err(Failure::Source);
            }
            let mut req = self.0.get(location.as_str()).set("Accept-Encoding", "identity");
            if let Some((pos, etag)) = partial {
                req = req.set("Range", &format!("bytes={pos}-")).set("If-Range", etag);
            }
            let res = match req.call() {
                Ok(r) | Err(ureq::Error::Status(412 | 416, r)) => r,
                Err(ureq::Error::Status(404, _)) => return Err(Failure::Unpublished),
                Err(_) => return Err(Failure::Network),
            };
            if matches!(res.status(), 301 | 302 | 303 | 307 | 308) {
                location = location
                    .join(res.header("Location").ok_or(Failure::Source)?)
                    .map_err(|_| Failure::Source)?;
                continue;
            }
            if res.header("Content-Encoding").is_some_and(|s| s != "identity") {
                return Err(Failure::Source);
            }
            return Ok(Response {
                status: res.status(),
                tag: res.header("ETag").map(str::to_owned),
                length: res.header("Content-Length").and_then(|v| v.parse().ok()),
                range: res.header("Content-Range").map(str::to_owned),
                body: res.into_reader(),
            });
        }
        Err(Failure::Source)
    }
}

fn document(source: &dyn Source, url: &str, limit: u64) -> Result<String> {
    let response = source.get(url, None)?;
    if response.status != 200 || response.length.is_some_and(|n| n > limit) {
        return Err(Failure::Source);
    }
    let mut text = String::new();
    response
        .body
        .take(limit + 1)
        .read_to_string(&mut text)
        .map_err(|_| Failure::Network)?;
    if text.len() as u64 > limit {
        return Err(Failure::Source);
    }
    Ok(text)
}

pub(super) fn catalog(source: &dyn Source, monitor: &Monitor) -> Result<Signed> {
    let index = document(source, INDEX, 1024 * 1024)?;
    monitor.check()?;
    let signature = document(source, &format!("{INDEX}.minisig"), 8192)?;
    Ok(Signed { index, signature })
}

#[derive(Serialize, Deserialize)]
struct Resume {
    version: String,
    url: String,
    bytes: u64,
    sha256: String,
    etag: String,
}

fn strong(tag: &str) -> bool {
    (3..=512).contains(&tag.len())
        && tag.starts_with('"')
        && tag.ends_with('"')
        && tag.as_bytes()[1..tag.len() - 1]
            .iter()
            .all(|b| (0x21..=0x7e).contains(b) && *b != b'"')
}

fn matching(path: &Path, asset: &Asset, version: &str) -> Result<Option<String>> {
    let info = match files::read_json::<Resume>(path, 4096) {
        Ok(Some(info)) => info,
        Ok(None) | Err(Failure::Corrupt) => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok((info.bytes == asset.bytes
        && info.url == asset.url
        && info.version == version
        && info.sha256 == asset.sha256
        && strong(&info.etag))
    .then_some(info.etag))
}

fn fetch(source: &dyn Source, asset: &Asset, pos: u64, tag: Option<&str>) -> Result<(Response, u64)> {
    if let Some(tag) = tag
        && pos > 0
        && pos < asset.bytes
    {
        let res = source.get(&asset.url, Some((pos, tag)))?;
        if res.status == 206
            && res.tag.as_deref() == Some(tag)
            && res.range == Some(format!("bytes {pos}-{}/{}", asset.bytes - 1, asset.bytes))
            && res.length == Some(asset.bytes - pos)
        {
            return Ok((res, pos));
        }
        if res.status == 200 {
            return Ok((res, 0));
        }
    }
    Ok((source.get(&asset.url, None)?, 0))
}

pub(super) fn verify(path: &Path, asset: &Asset, monitor: &Monitor) -> Result<()> {
    let mut input = files::read_file(path, false)?;
    if input.metadata()?.len() != asset.bytes {
        return Err(Failure::Corrupt);
    }
    let mut hash = Sha256::new();
    let mut buf = vec![0; 256 * 1024];
    loop {
        monitor.check()?;
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    if format!("{:x}", hash.finalize()) != asset.sha256 {
        return Err(Failure::Corrupt);
    }
    Ok(())
}

fn transfer(mut res: Response, path: &Path, asset: &Asset, start: u64, monitor: &Monitor) -> Result<()> {
    let mut output = OpenOptions::new()
        .append(true)
        .create_new(start == 0)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = output.metadata()?;
    if !meta.is_file()
        || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || files::links(&output)? != 1
        || meta.len() != start
    {
        return Err(Failure::UnsafePath);
    }
    monitor.done.fetch_add(start, Ordering::Relaxed);
    let mut rest = asset.bytes - start;
    let mut buf = vec![0; 256 * 1024];
    loop {
        monitor.check()?;
        let n = res.body.read(&mut buf).map_err(|_| Failure::Network)?;
        if n == 0 {
            break;
        }
        if n as u64 > rest {
            return Err(Failure::Corrupt);
        }
        output.write_all(&buf[..n])?;
        rest -= n as u64;
        monitor.done.fetch_add(n as u64, Ordering::Relaxed);
    }
    if rest != 0 {
        return Err(Failure::Network);
    }
    output.sync_all()?;
    Ok(())
}

pub(super) fn resumable(dir: &Path, asset: &Asset, version: &str) -> Result<u64> {
    let part = dir.join(format!("{}.part", asset.sha256));
    let len = files::regular(&part)?.unwrap_or(0);
    if len <= asset.bytes && matching(&part.with_extension("json"), asset, version)?.is_some() {
        Ok(len)
    } else {
        Ok(0)
    }
}

pub(super) fn obtain(
    source: &dyn Source,
    asset: &Asset,
    version: &str,
    partial: &Path,
    dest: &Path,
    monitor: &Monitor,
) -> Result<()> {
    monitor.check()?;
    if files::regular(dest)?.is_some() {
        match verify(dest, asset, monitor) {
            Ok(()) => {
                monitor.done.fetch_add(asset.bytes, Ordering::Relaxed);
                return Ok(());
            }
            Err(Failure::Corrupt) => files::remove_file(dest)?,
            Err(e) => return Err(e),
        }
    }
    let part = partial.join(format!("{}.part", asset.sha256));
    let meta = part.with_extension("json");
    let pos = files::regular(&part)?.unwrap_or(0);
    let tag = matching(&meta, asset, version)?;
    // Закрытие клиента могло случиться между последним блоком и проверкой.
    if pos == asset.bytes && tag.is_some() {
        let file = files::read_file(&part, false)?;
        if files::links(&file)? != 1 {
            return Err(Failure::UnsafePath);
        }
        drop(file);
        match verify(&part, asset, monitor) {
            Ok(()) => {
                fs::rename(&part, dest)?;
                files::remove_file(&meta)?;
                monitor.done.fetch_add(asset.bytes, Ordering::Relaxed);
                return Ok(());
            }
            Err(Failure::Corrupt) => {}
            Err(e) => return Err(e),
        }
    }
    let (res, start) = fetch(source, asset, pos, tag.as_deref())?;
    monitor.check()?;
    if start == 0 {
        if res.status != 200 || res.range.is_some() || res.length.is_some_and(|n| n != asset.bytes) {
            return Err(Failure::Source);
        }
        files::remove_file(&part)?;
        files::remove_file(&meta)?;
        if let Some(etag) = res.tag.as_ref().filter(|s| strong(s)) {
            files::write_json(
                &meta,
                &Resume {
                    version: version.into(),
                    url: asset.url.clone(),
                    bytes: asset.bytes,
                    sha256: asset.sha256.clone(),
                    etag: etag.clone(),
                },
            )?;
        }
    }
    let result = transfer(res, &part, asset, start, monitor).and_then(|()| verify(&part, asset, monitor));
    if matches!(result, Err(Failure::Corrupt)) {
        files::remove_file(&part)?;
        files::remove_file(&meta)?;
    }
    result?;
    fs::rename(part, dest)?;
    files::remove_file(&meta)?;
    Ok(())
}
