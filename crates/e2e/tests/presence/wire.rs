//! Только для изолированного стенда. Считаем байты на обоих направлениях
//! локального HTTP и ищем контрольные значения без сохранения содержимого.
use std::{
    io::{self, Write},
    net::{Ipv4Addr, SocketAddrV4},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
};

pub(super) const CANARY: &str = "Тестовая реплика KioTalk-7d3af6";

#[derive(Default)]
struct Totals {
    up: AtomicU64,
    down: AtomicU64,
    found: AtomicBool,
    failed: AtomicBool,
}

pub(super) struct Meter {
    worker: JoinHandle<()>,
    totals: Arc<Totals>,
}

impl Drop for Meter {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

fn forbidden(bytes: &[u8], directory: &[u8]) -> bool {
    [
        CANARY.as_bytes(),
        directory,
        b"fLaC\x80\x00\x00\x22",
        b"ZkxhQ4AAAC",
        b"fLaC\x00\x00\x00\x22",
        b"ZkxhQwAAAC",
    ]
    .iter()
    .any(|pattern| bytes.windows(pattern.len()).any(|part| part == *pattern))
        || bytes
            .windows(12)
            .any(|part| part.starts_with(b"RIFF") && part.ends_with(b"WAVE"))
        || bytes
            .windows(16)
            .any(|part| part.starts_with(b"UklGR") && part.ends_with(b"XQVZF"))
}

async fn forward(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    count: &AtomicU64,
    found: &AtomicBool,
    directory: &[u8],
) -> io::Result<()> {
    let mut buffer = vec![0; 16_384];
    let mut retained = 0;
    loop {
        let n = from.read(&mut buffer[retained..]).await?;
        if n == 0 {
            return to.shutdown().await;
        }
        let end = retained + n;
        // Для диагностики долгого прогона достаточно кода ответа. Не пишем
        // адреса, заголовки, тело сообщения или текст сетевой ошибки.
        for line in buffer[..end].windows(12).skip(retained.saturating_sub(11)) {
            if line.starts_with(b"HTTP/1.1 ")
                && matches!(&line[9..], b"408" | b"429" | [b'5', _, _])
                && line[9..].iter().all(u8::is_ascii_digit)
            {
                writeln!(
                    io::stdout(),
                    "coordinator_http_error={}",
                    String::from_utf8_lossy(&line[9..])
                )?;
            }
        }
        if forbidden(&buffer[..end], directory) {
            found.store(true, Relaxed);
        }
        count.fetch_add(u64::try_from(n).unwrap(), Relaxed);
        to.write_all(&buffer[retained..end]).await?;
        // Контрольная строка может пересекать границу двух чтений.
        retained = end.min(directory.len().max(CANARY.len()).max(16) - 1);
        buffer.copy_within(end - retained..end, 0);
    }
}

async fn connection(mut client: TcpStream, addr: SocketAddrV4, folder: &str, totals: &Totals) -> io::Result<()> {
    let mut service = TcpStream::connect(addr).await?;
    client.set_nodelay(true)?;
    service.set_nodelay(true)?;
    let (a, b) = client.split();
    let (c, d) = service.split();
    tokio::try_join!(
        forward(a, d, &totals.up, &totals.found, folder.as_bytes()),
        forward(c, b, &totals.down, &totals.found, folder.as_bytes()),
    )?;
    Ok(())
}

impl Meter {
    pub(super) async fn start(stack: &mut kiotalk_e2e::stack::Stack, root: &Path) -> Self {
        let addr: SocketAddrV4 = stack.base.strip_prefix("http://").unwrap().parse().unwrap();
        assert_eq!(*addr.ip(), Ipv4Addr::LOCALHOST);
        let directory = root.file_name().unwrap().to_str().unwrap().to_owned();
        assert!((5..=255).contains(&directory.len()));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        stack.base = format!("http://{}", listener.local_addr().unwrap());
        let path = stack.db_path().to_owned();
        stack.restart(&path, None).await.unwrap();
        let totals = Arc::new(Totals::default());
        let counters = totals.clone();
        let worker = tokio::spawn(async move {
            let mut tasks = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let (client, _) = accepted.unwrap();
                        let folder = directory.clone();
                        let counts = counters.clone();
                        tasks.spawn(async move { connection(client, addr, &folder, &counts).await });
                    }
                    result = tasks.join_next(), if !tasks.is_empty() => {
                        match result {
                            Some(Ok(Ok(()))) => (),
                            Some(Ok(Err(e))) if matches!(e.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted) => (),
                            Some(Ok(Err(e))) => {
                                let _ = writeln!(io::stdout(), "meter_error={:?}", e.kind());
                                counters.failed.store(true, Relaxed);
                            }
                            _ => counters.failed.store(true, Relaxed),
                        }
                    }
                }
            }
        });
        Self { worker, totals }
    }

    pub(super) fn verify(&self) -> io::Result<()> {
        let up = self.totals.up.load(Relaxed);
        let down = self.totals.down.load(Relaxed);
        assert!(up > 0 && down > 0 && !self.worker.is_finished());
        assert!(!self.totals.failed.load(Relaxed));
        assert!(!self.totals.found.load(Relaxed));
        writeln!(
            io::stdout(),
            "coordinator_http_sent_bytes={up} coordinator_http_received_bytes={down}"
        )
    }

    pub(super) fn check_file(path: &Path, root: &Path) {
        let bytes = std::fs::read(path).unwrap();
        let directory = root.file_name().unwrap().to_str().unwrap().as_bytes();
        assert!(!forbidden(&bytes, directory));
    }
}

#[tokio::test]
async fn detects_a_split_marker_without_altering_the_payload_or_counting_it_twice() {
    let pattern = CANARY.as_bytes();
    let data = [vec![0; 16_380], pattern.to_vec()].concat();
    let count = AtomicU64::new(0);
    let found = AtomicBool::new(false);
    let mut output = Vec::new();
    forward(&data[..], &mut output, &count, &found, b"folder")
        .await
        .unwrap();
    assert!(found.load(Relaxed));
    assert_eq!(count.load(Relaxed), u64::try_from(data.len()).unwrap());
    assert_eq!(output, data);
    assert!(forbidden(b"RIFF1234WAVE", b"folder"));
    assert!(forbidden(b"fLaC\x80\x00\x00\x22", b"folder"));
    assert!(forbidden(b"UklGRjEyMzRXQVZF", b"folder"));
    assert!(forbidden(b"ZkxhQ4AAACI=", b"folder"));
    assert!(forbidden(b"ZkxhQwAAACI=", b"folder"));
    assert!(forbidden(br"C:\\temp\\folder\\x", b"folder"));
    assert!(!forbidden(b"RIFF1234DATA", b"folder"));
}
