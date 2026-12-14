//! Вместо внешнего процесса управляем его каналом. Таймеры не ждут реальные 120 секунд.

use super::*;
use std::sync::mpsc::SyncSender;

fn pipe() -> (SyncSender<Vec<u8>>, Channel<Vec<u8>>) {
    let (tx, output) = mpsc::sync_channel(4);
    (
        tx,
        Channel {
            input: Vec::new(),
            output,
        },
    )
}

fn track() -> io::Result<Track> {
    Ok(Track {
        track_id: "track".into(),
        account_id: "account".into(),
        offset_samples: 0,
        sample_count: 48_000,
        bytes: 0,
        sha256: String::new(),
        block_hashes: Vec::new(),
        audio: tempfile::tempfile()?,
    })
}

#[test]
fn unresponsive_worker_and_closed_pipe_have_different_errors() {
    let (tx, channel) = pipe();
    let flag = AtomicBool::new(false);
    assert!(matches!(
        channel.handshake(&flag, Duration::ZERO),
        Err(Error::Worker(Code::Timeout))
    ));
    drop(tx);
    assert!(matches!(channel.handshake(&flag, IDLE), Err(Error::Channel(_))));
    flag.store(true, Ordering::Relaxed);
    assert!(matches!(
        channel.handshake(&flag, IDLE),
        Err(Error::Worker(Code::Cancelled))
    ));
}

#[test]
fn corrupt_progress_foreign_attempt_and_unknown_errors_are_rejected() -> io::Result<()> {
    for line in [
        r#"{"type":"progress","protocol":1,"request_id":"old","track_id":"track","processed_ms":1}"#,
        r#"{"type":"progress","protocol":1,"request_id":"req","track_id":"track","processed_ms":1002}"#,
        r#"{"type":"error","protocol":1,"request_id":"req","code":"surprise"}"#,
        r#"{"type":"error","protocol":1,"request_id":"req","code":"internal","message":"bad"}"#,
        r#"{"type":"result","protocol":2,"request_id":"req"}"#,
        "broken",
    ] {
        let (tx, mut channel) = pipe();
        assert!(tx.send(line.as_bytes().to_vec()).is_ok());
        drop(tx);
        let result = channel.result("req", &track()?, || false, |_| {});
        assert!(matches!(result, Err(Error::Protocol)));
    }
    Ok(())
}

#[test]
fn cancellation_wins_over_a_late_result_and_is_sent_only_once() -> io::Result<()> {
    let (tx, mut channel) = pipe();
    let bytes = br#"{"type":"result","protocol":1,"request_id":"req","track_id":"track","language":"ru","parts":0,"segments":[]}"#;
    assert!(tx.send(bytes.to_vec()).is_ok());
    let result = channel.result("req", &track()?, || true, |_| {});
    assert!(matches!(result, Err(Error::Worker(Code::Cancelled))));
    let message: Command = serde_json::from_slice(&channel.input)?;
    assert!(matches!(message,Command::Cancel {protocol:1,request_id} if request_id=="req"));
    Ok(())
}
