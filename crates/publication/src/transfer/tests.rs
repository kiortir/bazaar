use super::*;

fn description(answer: bool) -> Description {
    let fp = vec!["AA"; 32].join(":");
    let role = if answer { "active" } else { "actpass" };
    Description {
        sdp: format!(
            "v=0\r\no=- 12 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\nc=IN IP4 0.0.0.0\r\na=mid:0\r\na=setup:{role}\r\na=fingerprint:sha-256 {fp}\r\na=ice-ufrag:a123\r\na=ice-pwd:abcdefghijklmnopqrstuvwxyz\r\na=sctp-port:5000\r\n"
        ),
        candidates: vec!["candidate:1 1 udp 1 192.0.2.1 4567 typ host".into()],
    }
}

#[test]
fn no_relay_opaque_fields_extra_candidates_or_media() {
    let mut desc = description(false);
    assert!(desc.validate(Side::Source).is_ok());
    for s in [
        "a=candidate:2",
        "m=audio 9 RTP/AVP 0",
        "a=x-data:test",
        "a=mid:1",
        "a=setup:active",
    ] {
        let mut invalid = desc.clone();
        invalid.sdp.push_str(s);
        assert!(invalid.validate(Side::Source).is_err());
    }
    for kind in [
        "relay",
        "host typ relay",
        "srflx extension unknown",
        "prflx\na=candidate:2",
    ] {
        let mut invalid = desc.clone();
        invalid.candidates[0] = desc.candidates[0].replace("host", kind);
        assert!(invalid.validate(Side::Source).is_err());
    }
    desc.candidates = vec![desc.candidates[0].clone(); 65];
    assert!(desc.validate(Side::Source).is_err());
}

#[test]
fn answer_is_bound_to_the_exact_offer_attempt_devices_and_challenge() -> Result<(), Error> {
    let a = Keys::generate();
    let b = Keys::generate();
    let binding = Binding {
        purpose: Purpose::Processing,
        service: "https://service".into(),
        server_id: "s".into(),
        meeting_id: "m".into(),
        transfer_id: "x".into(),
        challenge: "d".repeat(64),
        job_id: "job".into(),
        fence: 7,
        revision: 1,
        input_hash: "a".repeat(64),
        recording_id: "r".into(),
        duration_ms: 1000,
        bytes: 512,
        tracks: 1,
        source: Party {
            account_id: "a".into(),
            keys: a.public(),
        },
        target: Party {
            account_id: "b".into(),
            keys: b.public(),
        },
    };
    let offer = binding.sign(&a, Side::Source, description(false), None)?;
    let answer = binding.sign(&b, Side::Target, description(true), Some(&offer))?;
    binding.verify(Side::Target, &answer, Some(&offer))?;
    assert!(binding.sign(&a, Side::Target, description(true), Some(&offer)).is_err());
    let mut changed = description(false);
    changed.sdp = changed.sdp.replace("AA:AA", "AA:AB");
    let second = binding.sign(&a, Side::Source, changed.clone(), None)?;
    assert!(binding.verify(Side::Target, &answer, Some(&second)).is_err());
    let mut forged = offer.clone();
    forged.description = changed;
    assert!(binding.verify(Side::Source, &forged, None).is_err());
    for stale in [
        Binding {
            fence: 8,
            ..binding.clone()
        },
        Binding {
            revision: 2,
            ..binding.clone()
        },
        Binding {
            challenge: "e".repeat(64),
            ..binding.clone()
        },
        Binding {
            target: Party {
                account_id: "c".into(),
                keys: Keys::generate().public(),
            },
            ..binding.clone()
        },
    ] {
        assert!(stale.verify(Side::Source, &offer, None).is_err());
    }
    Ok(())
}
