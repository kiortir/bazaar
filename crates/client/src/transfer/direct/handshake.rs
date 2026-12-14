use super::{Duration, Failure, PeerConnection, Side, Signal, mpsc, sleep};
use kiotalk_publication::transfer::{CANDIDATES, Description};
use livekit::webrtc::{
    ice_candidate::IceCandidate,
    peer_connection::{AnswerOptions, IceGatheringState, OfferOptions},
    session_description::{SdpType, SessionDescription},
};

pub(super) async fn gather(pc: &PeerConnection, side: Side) -> Result<Description, Failure> {
    let (tx, mut rx) = mpsc::channel(CANDIDATES + 1);
    pc.on_ice_candidate(Some(Box::new(move |c| {
        let _ = tx.try_send(c.candidate());
    })));
    let local = match side {
        Side::Source => pc.create_offer(OfferOptions::default()).await,
        Side::Target => pc.create_answer(AnswerOptions::default()).await,
    }
    .map_err(|_| Failure::WaitingDirect)?;
    let mut desc = Description {
        sdp: local.to_string(),
        candidates: Vec::new(),
    };
    desc.validate(side).map_err(|_| Failure::Invalid)?;
    pc.set_local_description(local).await.map_err(|_| Failure::Invalid)?;
    while pc.ice_gathering_state() != IceGatheringState::Complete {
        sleep(Duration::from_millis(10)).await;
    }
    pc.on_ice_candidate(None);
    while let Ok(candidate) = rx.try_recv() {
        desc.candidates.push(candidate);
    }
    desc.validate(side).map_err(|_| Failure::Invalid)?;
    Ok(desc)
}

pub(super) async fn apply(pc: &PeerConnection, signal: &Signal) -> Result<(), Failure> {
    let kind = match signal.side {
        Side::Source => SdpType::Offer,
        Side::Target => SdpType::Answer,
    };
    let description = SessionDescription::parse(&signal.description.sdp, kind).map_err(|_| Failure::Invalid)?;
    let candidates = signal
        .description
        .candidates
        .iter()
        .map(|c| IceCandidate::parse("0", 0, c).map_err(|_| Failure::Invalid))
        .collect::<Result<Vec<_>, _>>()?;
    Description {
        sdp: description.to_string(),
        candidates: candidates.iter().map(IceCandidate::candidate).collect(),
    }
    .validate(signal.side)
    .map_err(|_| Failure::Invalid)?;
    pc.set_remote_description(description)
        .await
        .map_err(|_| Failure::Invalid)?;
    for candidate in candidates {
        pc.add_ice_candidate(candidate).await.map_err(|_| Failure::Invalid)?;
    }
    Ok(())
}
