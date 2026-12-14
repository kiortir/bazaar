use super::*;

#[test]
fn author_or_holder_can_select_a_local_clip_and_closing_the_card_cancels_it() {
    let text: Transcript = serde_json::from_slice(include_bytes!(
        "../../../../../../core/tests/fixtures/transcription/examples/transcript.json"
    ))
    .unwrap();
    assert!(Clip::selected(&text, 0, "outside", false).is_none());
    assert!(Clip::selected(&text, 0, "recipient", true).is_some());
    let author = &text.revision.author_id;
    assert!(Clip::selected(&text, text.segments.len(), author, false).is_none());
    let clip = Clip::selected(&text, 0, author, false).unwrap();
    assert_eq!(clip.track, text.segments[0].track_id);
    assert_eq!(clip.start, text.segments[0].start_ms);
    let (_tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::default());
    let player = Player {
        meeting: clip.meeting,
        revision: clip.revision,
        cancel: cancel.clone(),
        rx,
    };
    assert!(player.poll(Some(&text)).is_none());
    assert!(player.poll(None).is_some());
    drop(player);
    assert!(cancel.load(Ordering::Acquire));
}
