//! Одно описание и один ограниченный список кандидатов на сторону.
//! Для стенда из двух ПК stdin/stdout подключают к защищённому каналу.

use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::time::Duration;

use anyhow::{Result, anyhow, ensure};
use livekit::webrtc::{
    ice_candidate::IceCandidate,
    peer_connection::{AnswerOptions, IceGatheringState, OfferOptions, PeerConnection},
    session_description::{SdpType, SessionDescription},
};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

const DESCRIPTION: usize = 64 * 1024;
const LIMIT: usize = 64;
const CANDIDATE: usize = 2048;
/// С запасом под экранирование CRLF и обрамление JSON.
const LINE: u64 = 256 * 1024;
const INVALID: &str = "недопустимое описание прямого соединения";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Signal {
    description: String,
    candidates: Vec<String>,
}

fn data_only(sdp: &str) -> bool {
    let mut media = sdp.lines().filter(|line| line.starts_with("m="));
    sdp.len() <= DESCRIPTION
        && !sdp.contains('\0')
        && !sdp.to_ascii_lowercase().contains("candidate:")
        && media.next().is_some_and(|line| {
            let fields: Vec<_> = line.split_ascii_whitespace().collect();
            matches!(
                fields.as_slice(),
                ["m=application", _, "UDP/DTLS/SCTP", "webrtc-datachannel"]
            )
        })
        && media.next().is_none()
}

fn direct(candidate: &str) -> bool {
    if candidate.len() > CANDIDATE || candidate.contains(['\r', '\n', '\0']) {
        return false;
    }
    let fields: Vec<_> = candidate.split_ascii_whitespace().collect();
    matches!(fields.as_slice(), [foundation, "1", _, _, _, _, "typ", "host" | "srflx" | "prflx", ..]
        if foundation.starts_with("candidate:"))
        && fields
            .iter()
            .skip(8)
            .all(|s| !s.eq_ignore_ascii_case("typ") && !s.eq_ignore_ascii_case("relay"))
}

impl Signal {
    pub(super) async fn gather(pc: &PeerConnection, offer: bool) -> Result<Self> {
        let (tx, mut rx) = mpsc::channel(LIMIT + 1);
        pc.on_ice_candidate(Some(Box::new(move |candidate| {
            let _ = tx.try_send(candidate.candidate());
        })));
        let local = if offer {
            pc.create_offer(OfferOptions::default()).await?
        } else {
            pc.create_answer(AnswerOptions::default()).await?
        };
        let description = local.to_string();
        ensure!(data_only(&description), INVALID);
        pc.set_local_description(local).await?;
        while pc.ice_gathering_state() != IceGatheringState::Complete {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        pc.on_ice_candidate(None);
        let mut candidates = Vec::new();
        while let Ok(candidate) = rx.try_recv() {
            ensure!(direct(&candidate) && candidates.len() < LIMIT, INVALID);
            candidates.push(candidate);
        }
        Ok(Self {
            description,
            candidates,
        })
    }

    pub(super) async fn apply(self, pc: &PeerConnection, kind: SdpType, withhold: bool) -> Result<()> {
        ensure!(data_only(&self.description) && self.candidates.len() <= LIMIT, INVALID);
        let desc = SessionDescription::parse(&self.description, kind).map_err(|_| anyhow!(INVALID))?;
        ensure!(data_only(&desc.to_string()), INVALID);
        let candidates = self
            .candidates
            .iter()
            .map(|text| {
                ensure!(direct(text), INVALID);
                let parsed = IceCandidate::parse("0", 0, text).map_err(|_| anyhow!(INVALID))?;
                ensure!(direct(&parsed.candidate()), INVALID);
                Ok(parsed)
            })
            .collect::<Result<Vec<_>>>()?;
        pc.set_remote_description(desc).await.map_err(|_| anyhow!(INVALID))?;
        if !withhold {
            for candidate in candidates {
                pc.add_ice_candidate(candidate).await.map_err(|_| anyhow!(INVALID))?;
            }
        }
        Ok(())
    }

    pub(super) fn send(&self) -> Result<()> {
        ensure!(!io::stdout().is_terminal(), "подключите stdout к каналу сигнализации");
        let mut pipe = io::stdout().lock();
        serde_json::to_writer(&mut pipe, self)?;
        pipe.write_all(b"\n")?;
        pipe.flush()?;
        Ok(())
    }

    pub(super) async fn receive() -> Result<Self> {
        ensure!(!io::stdin().is_terminal(), "подключите stdin к каналу сигнализации");
        // Блокирующее чтение из внешнего канала не должно задерживать выход по тайм-ауту.
        let (tx, rx) = oneshot::channel();
        std::thread::Builder::new().spawn(move || {
            let mut line = Vec::new();
            let read = io::stdin().lock().take(LINE).read_until(b'\n', &mut line);
            let _ = tx.send(read.map(|_| line));
        })?;
        let line = rx.await??;
        ensure!(line.last() == Some(&b'\n'), INVALID);
        serde_json::from_slice(&line).map_err(|_| anyhow!(INVALID))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opaque_or_relay_candidates_and_media_are_rejected() {
        let host = "candidate:1 1 udp 1 192.0.2.1 4567 typ host";
        assert!(direct(host));
        for kind in ["relay", "RELAY", "unknown", "host typ relay", "host\na=candidate:2"] {
            assert!(!direct(&host.replace("host", kind)));
        }
        let data = "m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n";
        assert!(data_only(data));
        assert!(!data_only(&format!("{data}a={host}")));
        assert!(!data_only(&format!("{data}m=audio 9 RTP/AVP 0")));
    }
}
