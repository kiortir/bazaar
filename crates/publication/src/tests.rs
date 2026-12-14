//! Только искусственная встреча. Проверки не читают хранилище пользователя и не используют сеть.

use super::*;
mod reissue;
use std::collections::HashSet;

const HEADER: &[u8] = include_bytes!("../../core/tests/fixtures/transcription/examples/publication.json");
const TEXT: &[u8] = include_bytes!("../../core/tests/fixtures/transcription/examples/transcript.json");

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Meeting {
    alice: Device,
    bob: Device,
    helper: Device,
    outsider: Device,
    roster: Roster,
    assignment: Assignment,
    text: Transcript,
}

fn device(account: &str, id: &str) -> Device {
    Device::generate("team-a".into(), account.into(), id.into())
}

fn meeting() -> Result<Meeting> {
    let alice = device("person-a", "pc-a");
    let bob = device("person-b", "pc-b");
    let helper = device("helper", "pc-h");
    let outsider = device("admin", "pc-admin");
    let mut header = serde_json::from_slice::<Publication>(HEADER)?.header;
    header.performer_id = "helper".into();
    header.device_id = "pc-h".into();
    header.signing_key_id = helper.public().signing_key_id();
    let assignment = Assignment {
        header,
        performer: helper.public().clone(),
        author_id: "person-a".into(),
    };
    let mut text: Transcript = serde_json::from_slice(TEXT)?;
    text.revision.performer_id = "helper".into();
    let roster = Roster {
        server_id: "team-a".into(),
        meeting_id: "meeting-1".into(),
        version: 1,
        present: HashSet::from(["person-a".into(), "person-b".into()]),
        members: HashSet::from(["person-a".into(), "person-b".into(), "admin".into(), "helper".into()]),
        active: [&alice, &bob, &helper, &outsider].map(|d| d.public().clone()).into(),
    };
    Ok(Meeting {
        alice,
        bob,
        helper,
        outsider,
        roster,
        assignment,
        text,
    })
}

impl Meeting {
    fn publish(&self) -> Result<Publication> {
        Ok(self.helper.publish(&self.assignment, &self.roster, &self.text)?)
    }
}

#[test]
fn header_hash_matches_published_contract() -> Result {
    let sample: Publication = serde_json::from_slice(HEADER)?;
    assert_eq!(digest(&canonical(&sample.header)?), sample.boxes[0].header_hash);
    Ok(())
}

#[test]
fn participant_returns_offline_while_admin_and_helper_cannot_read_from_database_copy() -> Result {
    let m = meeting()?;
    let database = serde_json::to_vec(&m.publish()?)?;
    let stored = std::str::from_utf8(&database)?;
    assert!(!stored.contains("Начинаем") && !stored.contains("Анна") && !stored.contains("segments"));
    let copy: Publication = serde_json::from_slice(&database)?;
    copy.verify(&m.assignment, &m.roster)?;
    assert_eq!(copy.boxes.len(), 2);
    let delivery = copy.for_device(&m.roster, m.bob.public())?;
    assert_eq!(delivery.boxes.len(), 1);
    assert_eq!(m.bob.open(&m.assignment, &delivery)?.segments[0].text, "Начинаем?");
    for user in [&m.helper, &m.outsider] {
        assert!(matches!(
            copy.for_device(&m.roster, user.public()),
            Err(Error::Unavailable)
        ));
        assert!(user.open(&m.assignment, &delivery).is_err());
    }
    assert!(m.alice.open(&m.assignment, &delivery).is_err());
    let alice = copy.for_device(&m.roster, m.alice.public())?;
    m.alice.open(&m.assignment, &alice)?;
    Ok(())
}

#[test]
fn lost_private_key_does_not_return_with_same_account_or_device_name() -> Result {
    let mut m = meeting()?;
    let stored = m.publish()?;
    let impostor = device("person-b", "pc-b");
    let delivery = stored.for_device(&m.roster, m.bob.public())?;
    assert!(impostor.open(&m.assignment, &delivery).is_err());
    assert!(matches!(
        stored.for_device(&m.roster, impostor.public()),
        Err(Error::Unavailable)
    ));
    m.roster.active.retain(|d| d != m.bob.public());
    m.roster.active.push(impostor.public().clone());
    assert!(matches!(
        stored.for_device(&m.roster, impostor.public()),
        Err(Error::KeyPending)
    ));
    assert!(matches!(
        stored.for_device(&m.roster, m.bob.public()),
        Err(Error::Unavailable)
    ));
    Ok(())
}

#[test]
fn every_approved_device_gets_its_own_box_and_membership_is_rechecked() -> Result {
    let mut m = meeting()?;
    let other = device("person-b", "pc-b2");
    let old = m.publish()?;
    m.roster.active.push(other.public().clone());
    assert!(matches!(
        old.verify(&m.assignment, &m.roster),
        Err(Error::RecipientsChanged)
    ));
    let stored = m.publish()?;
    assert_eq!(stored.boxes.len(), 3);
    let delivery = stored.for_device(&m.roster, other.public())?;
    other.open(&m.assignment, &delivery)?;
    m.roster.members.remove("person-b");
    assert!(matches!(
        stored.for_device(&m.roster, other.public()),
        Err(Error::Unavailable)
    ));
    m.roster.server_id = "another".into();
    assert!(matches!(
        stored.for_device(&m.roster, m.alice.public()),
        Err(Error::Unavailable)
    ));
    Ok(())
}

#[test]
fn tampering_with_assignment_ciphertext_signature_or_recipient_fails_closed() -> Result {
    let m = meeting()?;
    let stored = m.publish()?;
    let delivery = stored.for_device(&m.roster, m.bob.public())?;
    let change: [fn(&mut Publication); 9] = [
        |p| p.header.fence += 1,
        |p| p.header.revision += 1,
        |p| p.header.server_id.push('x'),
        |p| p.nonce = STANDARD.encode([1; 24]),
        |p| p.signature = STANDARD.encode([1; 64]),
        |p| p.ciphertext = STANDARD.encode([1; 128]),
        |p| p.boxes[0].key_id.push('x'),
        |p| p.boxes[0].sealed_key = STANDARD.encode([0; 112]),
        |p| p.boxes[0].signature = STANDARD.encode([1; 64]),
    ];
    for mutate in change {
        let mut changed = delivery.clone();
        mutate(&mut changed);
        assert!(m.bob.open(&m.assignment, &changed).is_err());
    }
    let fresh = m.publish()?;
    assert_ne!(fresh.nonce, stored.nonce);
    assert_ne!(fresh.ciphertext, stored.ciphertext);
    let mut swapped = delivery;
    swapped.boxes = fresh.for_device(&m.roster, m.bob.public())?.boxes;
    assert!(m.bob.open(&m.assignment, &swapped).is_err());
    Ok(())
}

#[test]
fn no_key_holds_publication_and_no_invalid_body_is_signed() -> Result {
    let mut m = meeting()?;
    m.text.segments[0].end_ms = 12_000;
    assert!(matches!(
        m.helper.publish(&m.assignment, &m.roster, &m.text),
        Err(Error::Invalid)
    ));
    m.roster.active.retain(|d| d == m.helper.public());
    assert!(matches!(
        m.helper.publish(&m.assignment, &m.roster, &m.text),
        Err(Error::KeyPending)
    ));
    Ok(())
}

#[test]
fn unknown_or_duplicate_fields_after_decryption_are_rejected() -> Result {
    let text = std::str::from_utf8(TEXT)?;
    for field in [r#""extra":1,"#, r#""revision":2,"#, r#""meeting_id":"other","#] {
        let changed = text.replacen('{', &format!("{{{field}"), 1);
        assert!(serde_json::from_str::<Transcript>(&changed).is_err());
    }
    Ok(())
}
