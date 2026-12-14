//! Нарушенный диапазон, смена раздачи и обрывы. Сеть в тестах не используется.
use super::super::super::Asset;
use super::*;
use std::cell::RefCell;
use std::collections::VecDeque;

struct Replies {
    queue: RefCell<VecDeque<Response>>,
    ranges: RefCell<Vec<Option<u64>>>,
}

impl Replies {
    fn new(list: Vec<Response>) -> Self {
        Self {
            queue: RefCell::new(list.into()),
            ranges: RefCell::default(),
        }
    }
}

impl Source for Replies {
    fn get(&self, _url: &str, range: Option<(u64, &str)>) -> Result<Response> {
        if let Some((_, tag)) = range {
            assert_eq!(tag, r#""first""#);
        }
        self.ranges.borrow_mut().push(range.map(|r| r.0));
        self.queue.borrow_mut().pop_front().ok_or(Failure::Network)
    }
}

fn sample() -> Asset {
    Asset {
        name: "test.dll".into(),
        url: "https://github.com/a/test.dll".into(),
        bytes: 4,
        sha256: update::sha256_hex(b"demo"),
    }
}

fn part() -> Response {
    let mut reply = response(Cursor::new(b"mo"));
    reply.status = 206;
    reply.range = Some("bytes 2-3/4".into());
    reply.length = Some(2);
    reply
}

fn get(source: &Replies, root: &Path, version: &str) -> Result<()> {
    download::obtain(
        source,
        &sample(),
        version,
        root,
        &root.join("file"),
        &Monitor::default(),
    )
}

#[test]
fn valid_strong_etag_appends_only_the_missing_bytes() {
    let root = tempfile::tempdir().unwrap();
    let src = Replies::new(vec![response(Cursor::new(b"de")), part()]);
    assert_eq!(get(&src, root.path(), "1"), Err(Failure::Network));
    assert_eq!(download::resumable(root.path(), &sample(), "1").unwrap(), 2);
    assert_eq!(download::resumable(root.path(), &sample(), "2").unwrap(), 0);
    get(&src, root.path(), "1").unwrap();
    assert_eq!(fs::read(root.path().join("file")).unwrap(), b"demo");
    assert_eq!(*src.ranges.borrow(), [None, Some(2)]);
}

#[test]
fn a_completed_partial_file_is_verified_without_downloading_it_again() {
    let root = tempfile::tempdir().unwrap();
    let src = Replies::new(vec![response(Cursor::new(b"de"))]);
    assert_eq!(get(&src, root.path(), "1"), Err(Failure::Network));
    fs::write(root.path().join(format!("{}.part", sample().sha256)), b"demo").unwrap();
    get(&src, root.path(), "1").unwrap();
    assert_eq!(fs::read(root.path().join("file")).unwrap(), b"demo");
    assert_eq!(*src.ranges.borrow(), [None]);
}

#[test]
fn changed_etag_wrong_range_or_refusal_requires_a_fresh_download() {
    for code in [206, 412, 416, 200, 999] {
        let root = tempfile::tempdir().unwrap();
        let mut mismatch = part();
        if code == 999 {
            mismatch.range = Some("bytes 1-2/4".into());
        } else if code == 200 {
            mismatch = response(Cursor::new(b"demo"));
        } else {
            mismatch.status = code;
            mismatch.tag = Some(r#""other""#.into());
        }
        let src = Replies::new(vec![
            response(Cursor::new(b"de")),
            mismatch,
            response(Cursor::new(b"demo")),
        ]);
        assert_eq!(get(&src, root.path(), "1"), Err(Failure::Network));
        get(&src, root.path(), "1").unwrap();
        assert_eq!(fs::read(root.path().join("file")).unwrap(), b"demo");
        let mut expected = vec![None, Some(2)];
        if code != 200 {
            expected.push(None);
        }
        assert_eq!(*src.ranges.borrow(), expected);
    }
}

#[test]
fn new_version_or_weak_validator_discards_an_incomplete_download() {
    for weak in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let mut start = response(Cursor::new(b"de"));
        if weak {
            start.tag = Some("W/\"first\"".into());
        }
        let src = Replies::new(vec![start, response(Cursor::new(b"demo"))]);
        assert_eq!(get(&src, root.path(), "1"), Err(Failure::Network));
        get(&src, root.path(), if weak { "1" } else { "2" }).unwrap();
        assert_eq!(*src.ranges.borrow(), [None, None]);
    }
}

#[test]
fn wrong_hash_or_oversized_body_leaves_no_installed_file() {
    for bytes in [b"evil".as_slice(), b"demo-extra".as_slice()] {
        let root = tempfile::tempdir().unwrap();
        let src = Replies::new(vec![response(Cursor::new(bytes))]);
        assert_eq!(get(&src, root.path(), "1"), Err(Failure::Corrupt));
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }
}

#[test]
fn a_hard_link_to_an_unrelated_file_is_not_an_append_target() {
    let root = tempfile::tempdir().unwrap();
    let src = Replies::new(vec![response(Cursor::new(b"de")), part()]);
    assert_eq!(get(&src, root.path(), "1"), Err(Failure::Network));
    let note = root.path().join("note");
    fs::hard_link(root.path().join(format!("{}.part", sample().sha256)), &note).unwrap();
    assert_eq!(get(&src, root.path(), "1"), Err(Failure::UnsafePath));
    assert_eq!(fs::read(note).unwrap(), b"de");
}
