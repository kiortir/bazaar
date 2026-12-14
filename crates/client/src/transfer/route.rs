//! Проверяем именно выбранную пару единственного транспорта. Nominated без
//! selectedCandidatePairId недостаточно при смене сети.

use livekit::webrtc::stats::{
    DtlsTransportState, IceCandidatePairState, IceCandidateType, IceTransportState, RtcStats,
};

#[derive(PartialEq, Eq)]
pub struct Route {
    id: String,
    changes: u32,
    local_id: String,
    remote_id: String,
    pub local: IceCandidateType,
    pub remote: IceCandidateType,
}

fn unique<T>(mut entries: impl Iterator<Item = T>) -> Option<T> {
    let first = entries.next()?;
    entries.next().is_none().then_some(first)
}

fn direct(kind: Option<IceCandidateType>) -> Option<IceCandidateType> {
    match kind? {
        IceCandidateType::Relay => None,
        value @ (IceCandidateType::Host | IceCandidateType::Srflx | IceCandidateType::Prflx) => Some(value),
    }
}

#[must_use]
pub fn selected(report_entries: &[RtcStats]) -> Option<Route> {
    let transport = unique(report_entries.iter().filter_map(|stat| match stat {
        RtcStats::Transport(t) => Some(t),
        _ => None,
    }))?;
    let state = &transport.transport;
    if transport.rtc.id.is_empty()
        || state.selected_candidate_pair_id.is_empty()
        || state.dtls_state != Some(DtlsTransportState::Connected)
        || !matches!(
            state.ice_state,
            Some(IceTransportState::Connected | IceTransportState::Completed)
        )
    {
        return None;
    }
    let pair = unique(report_entries.iter().filter_map(|stat| match stat {
        RtcStats::CandidatePair(p) if p.rtc.id == state.selected_candidate_pair_id => Some(&p.candidate_pair),
        _ => None,
    }))?;
    if pair.transport_id != transport.rtc.id
        || pair.state != Some(IceCandidatePairState::Succeeded)
        || pair.local_candidate_id.is_empty()
        || pair.remote_candidate_id.is_empty()
    {
        return None;
    }
    let local = unique(report_entries.iter().filter_map(|stat| match stat {
        RtcStats::LocalCandidate(c) if c.rtc.id == pair.local_candidate_id => Some(&c.local_candidate),
        _ => None,
    }))?;
    let remote = unique(report_entries.iter().filter_map(|stat| match stat {
        RtcStats::RemoteCandidate(c) if c.rtc.id == pair.remote_candidate_id => Some(&c.remote_candidate),
        _ => None,
    }))?;
    if [local, remote]
        .iter()
        .any(|c| c.transport_id != transport.rtc.id || c.relay_protocol.is_some())
    {
        return None;
    }
    Some(Route {
        id: state.selected_candidate_pair_id.clone(),
        changes: state.selected_candidate_pair_changes,
        local_id: pair.local_candidate_id.clone(),
        remote_id: pair.remote_candidate_id.clone(),
        local: direct(local.candidate_type)?,
        remote: direct(remote.candidate_type)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn report(local: &str, remote: &str, changes: u32) -> Vec<RtcStats> {
        serde_json::from_value(json!([
            {"type":"transport","id":"t","dtlsState":"connected","iceState":"completed",
             "selectedCandidatePairId":"selected","selectedCandidatePairChanges":changes},
            {"type":"candidate-pair","id":"other","nominated":true,"state":"succeeded"},
            {"type":"candidate-pair","id":"selected","transportId":"t","localCandidateId":"l",
             "remoteCandidateId":"r","state":"succeeded"},
            {"type":"local-candidate","id":"l","transportId":"t","candidateType":local},
            {"type":"remote-candidate","id":"r","transportId":"t","candidateType":remote}
        ]))
        .unwrap()
    }

    #[test]
    fn both_ends_must_be_direct_and_unambiguous() {
        assert!(selected(&report("host", "srflx", 1)).is_some());
        assert!(selected(&report("relay", "host", 1)).is_none());
        assert!(selected(&report("prflx", "relay", 1)).is_none());
        let mut report_entries = report("prflx", "host", 1);
        report_entries.push(report_entries[0].clone());
        assert!(selected(&report_entries).is_none());
        report_entries.truncate(4);
        assert!(selected(&report_entries).is_none());
    }

    #[test]
    fn returning_to_the_same_pair_invalidates_the_previous_check() {
        assert!(selected(&report("host", "host", 1)) != selected(&report("host", "host", 3)));
        let mut report_entries = report("host", "host", 1);
        report_entries.remove(2);
        assert!(selected(&report_entries).is_none());
    }
}
