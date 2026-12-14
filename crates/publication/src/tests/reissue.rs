//! Получатель может выдать дополнительный конверт без участия исполнителя.
use super::*;

#[test]
fn libsodium_publication_opens_for_both_devices() -> Result {
    let independent: Publication = serde_json::from_slice(include_bytes!("../../tests/fixtures/libsodium.json"))?;
    let alice = Device::from_keys(
        "team-a".into(),
        "person-a".into(),
        "pc-a".into(),
        ed25519_dalek::SigningKey::from_bytes(&[1; 32]),
        crypto_box::SecretKey::from([2; 32]),
    );
    let bob = Device::from_keys(
        "team-a".into(),
        "person-b".into(),
        "pc-b".into(),
        ed25519_dalek::SigningKey::from_bytes(&[3; 32]),
        crypto_box::SecretKey::from([4; 32]),
    );
    let mut m = meeting()?;
    m.roster.active = vec![alice.public().clone(), bob.public().clone()];
    let mut header = serde_json::from_slice::<Publication>(HEADER)?.header;
    header.signing_key_id = bob.public().signing_key_id();
    let expected = Assignment {
        header,
        performer: bob.public().clone(),
        author_id: "person-a".into(),
    };
    independent.verify(&expected, &m.roster)?;
    for reader in [&alice, &bob] {
        let delivery = independent.for_device(&m.roster, reader.public())?;
        let body = reader.open(&expected, &delivery)?;
        assert_eq!(
            serde_json::to_value(body)?,
            serde_json::from_slice::<serde_json::Value>(TEXT)?
        );
    }
    Ok(())
}

#[test]
fn signed_reissue_keeps_the_original_ciphertext_and_authenticates_both_signatures() -> Result {
    let mut m = meeting()?;
    let mut stored = m.publish()?;
    let initial = stored.ciphertext.clone();
    let alice = stored.for_device(&m.roster, m.alice.public())?;
    let keys = registration::Keys::generate();
    let new = keys.for_team("team-a".into(), "person-a".into());
    let fingerprint = keys.public().fingerprint();
    let receiver = new.public();
    assert_eq!(receiver.fingerprint(), fingerprint);
    m.roster.active.push(receiver.clone());
    let issue = |checked: &str| {
        m.alice
            .reissue(&m.assignment, &alice, m.helper.public(), &m.roster, receiver, checked)
    };
    assert!(issue(&m.bob.public().fingerprint()).is_err());
    let grant = issue(&fingerprint)?;
    let mut forged = grant.clone();
    forged.sender_key_id = m.bob.public().signing_key_id();
    assert!(
        stored
            .add_envelope(&m.assignment, &m.roster, m.alice.public(), receiver, forged)
            .is_err()
    );
    for _ in 0..2 {
        stored.add_envelope(&m.assignment, &m.roster, m.alice.public(), receiver, grant.clone())?;
    }
    assert_eq!(stored.boxes.len(), 3);
    assert_eq!(stored.ciphertext, initial);
    let delivery = stored.for_device(&m.roster, receiver)?;
    assert!(new.open(&m.assignment, &delivery).is_err());
    assert!(new.open_from(&m.assignment, &delivery, m.bob.public()).is_err());
    assert_eq!(
        new.open_from(&m.assignment, &delivery, m.alice.public())?.segments[0].text,
        "Начинаем?"
    );
    assert!(
        stored
            .add_envelope(
                &m.assignment,
                &m.roster,
                m.alice.public(),
                receiver,
                issue(&fingerprint)?
            )
            .is_err()
    );
    Ok(())
}

#[test]
fn late_first_key_requires_current_membership_of_both_parties() -> Result {
    let mut m = meeting()?;
    m.roster.active.retain(|device| device != m.bob.public());
    let mut stored = m.publish()?;
    let delivery = stored.for_device(&m.roster, m.alice.public())?;
    let bob = m.bob.public();
    let issue = |roster: &Roster, target: &PublicDevice| {
        m.alice.reissue(
            &m.assignment,
            &delivery,
            m.helper.public(),
            roster,
            target,
            &target.fingerprint(),
        )
    };
    for target in [bob, m.outsider.public(), m.helper.public()] {
        assert!(issue(&m.roster, target).is_err());
    }
    m.roster.active.push(bob.clone());
    let grant = issue(&m.roster, bob)?;
    m.roster.members.remove("person-b");
    assert!(issue(&m.roster, bob).is_err());
    assert!(
        stored
            .add_envelope(&m.assignment, &m.roster, m.alice.public(), bob, grant.clone())
            .is_err()
    );
    m.roster.members.insert("person-b".into());
    m.roster.active.retain(|device| device != m.alice.public());
    assert!(
        stored
            .add_envelope(&m.assignment, &m.roster, m.alice.public(), bob, grant)
            .is_err()
    );
    Ok(())
}
