//! Needs a real server. Set QUIOA_TEST_ENDPOINT, QUIOA_TEST_BUCKET, QUIOA_TEST_KEY and
//! QUIOA_TEST_SECRET (QUIOA_TEST_REGION optional). Everything is written under
//! `quioa-test/` and removed again.

use std::{
    env, fs,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use quioa_core::{
    config::Connection,
    preview,
    s3::{Cancel, Client},
    transfer::{Job, Manager, State, Work, plan_download, plan_upload},
};

const ROOT: &str = "quioa-test/";

fn connection() -> Option<Connection> {
    let get = |name| env::var(name).ok();
    Some(Connection {
        endpoint: get("QUIOA_TEST_ENDPOINT")?,
        bucket: get("QUIOA_TEST_BUCKET")?,
        access_key: get("QUIOA_TEST_KEY")?,
        secret_key: get("QUIOA_TEST_SECRET")?,
        region: get("QUIOA_TEST_REGION").unwrap_or_default(),
        path_style: true,
        ..Default::default()
    })
}

fn wait(job: &Arc<Job>) -> State {
    let start = Instant::now();
    while job.is_active() {
        assert!(start.elapsed() < Duration::from_secs(300), "transfer hung");
        std::thread::sleep(Duration::from_millis(5));
    }
    job.state()
}

fn put(client: &Client, key: &str, data: &[u8]) {
    client
        .put(key, &mut &data[..], data.len() as u64, "text/plain")
        .unwrap();
}

/// Removes the test's own folder, also when an assertion fails.
struct Cleanup(Client, String);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let cancel = Cancel::default();
        if let Ok(keys) = self.0.expand(std::slice::from_ref(&self.1), &cancel) {
            let _ = self.0.delete_many(&keys, &cancel, &|_, _| {});
        }
    }
}

fn setup(name: &str) -> Option<(Client, String, Cleanup)> {
    let Some(connection) = connection() else {
        eprintln!("skipped: QUIOA_TEST_* not set");
        return None;
    };
    let client = Client::new(&connection).unwrap();
    let root = format!("{ROOT}{name}-{}/", std::process::id());
    Some((client.clone(), root.clone(), Cleanup(client, root)))
}

#[test]
fn browse_rename_delete() {
    let Some((c, root, _cleanup)) = setup("browse") else {
        return;
    };
    let none = Cancel::default();
    c.test().unwrap();
    for key in ["a b+c é.txt", "sub/x.txt", "sub/deep/y&z.txt"] {
        put(&c, &format!("{root}{key}"), key.as_bytes());
    }
    c.create_folder(&format!("{root}empty/")).unwrap();

    let page = c.list(&root, None).unwrap();
    let names: Vec<_> = page.entries.iter().map(|e| (&*e.name, e.is_dir)).collect();
    assert_eq!(
        names,
        [("empty", true), ("sub", true), ("a b+c é.txt", false)]
    );
    assert!(page.entries[2].modified > 202_000_000_000);

    let file = format!("{root}a b+c é.txt");
    let renamed = format!("{root}new name+é.txt");
    c.rename(&[(file.clone(), renamed.clone())], &none, &|_, _| {})
        .unwrap();
    assert_eq!(c.head(&file).unwrap(), None);
    assert_eq!(c.head(&renamed).unwrap(), Some(12));

    let (sub, moved) = (format!("{root}sub/"), format!("{root}moved/"));
    c.rename(&[(sub.clone(), moved.clone())], &none, &|_, _| {})
        .unwrap();
    assert!(!c.prefix_exists(&sub).unwrap());
    assert_eq!(c.list_all(&moved, &none).unwrap().len(), 2);

    // A folder's marker moves and goes without touching a file of that name.
    // (The local test server keeps objects as files, so it can't hold both.)
    let (marker, inner) = (format!("{root}m/"), format!("{root}n/"));
    c.create_folder(&marker).unwrap();
    c.rename(&[(marker.clone(), inner.clone())], &none, &|_, _| {})
        .unwrap();
    assert!(!c.prefix_exists(&marker).unwrap());
    assert!(c.prefix_exists(&inner).unwrap());
    let same = format!("{root}n");
    if c.put(&same, &mut &b"file"[..], 4, "text/plain").is_ok() {
        c.delete(&inner).unwrap();
        assert_eq!(c.head(&same).unwrap(), Some(4));
    }

    // Existing targets and moves into itself are refused.
    for target in [format!("{root}empty/"), format!("{moved}inner/")] {
        assert!(
            c.rename(&[(moved.clone(), target)], &none, &|_, _| {})
                .is_err()
        );
    }
    assert_eq!(c.list_all(&moved, &none).unwrap().len(), 2);

    let keys = c.expand(std::slice::from_ref(&moved), &none).unwrap();
    c.delete_many(&keys, &none, &|_, _| {}).unwrap();
    assert!(!c.prefix_exists(&moved).unwrap());
}

#[test]
fn transfers_round_trip() {
    let Some((c, root, _cleanup)) = setup("transfer") else {
        return;
    };
    let none = Cancel::default();
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("data");
    fs::create_dir_all(source.join("nested")).unwrap();
    let big: Vec<u8> = (0..20_000_003u64)
        .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
        .collect();
    fs::write(source.join("big.bin"), &big).unwrap();
    fs::write(source.join("empty.txt"), b"").unwrap();
    fs::write(source.join("nested/small.md"), b"# hello").unwrap();

    let (manager, _wake) = Manager::new();
    let plan = plan_upload(&c, &root, std::slice::from_ref(&source), &none).unwrap();
    assert_eq!((plan.items.len(), plan.conflicts()), (3, 0));
    for (work, _) in plan.items {
        assert_eq!(wait(&manager.add(&c, work)), State::Done);
    }
    let again = plan_upload(&c, &root, std::slice::from_ref(&source), &none).unwrap();
    assert_eq!(again.conflicts(), 3);

    let out = dir.path().join("out");
    let key = format!("{root}data/");
    let plan = plan_download(&c, &root, std::slice::from_ref(&key), &out, &none).unwrap();
    for (work, _) in plan.items {
        assert_eq!(wait(&manager.add(&c, work)), State::Done);
    }
    assert!(fs::read(out.join("data/big.bin")).unwrap() == big);
    assert_eq!(fs::read(out.join("data/empty.txt")).unwrap(), b"");
    assert_eq!(
        fs::read(out.join("data/nested/small.md")).unwrap(),
        b"# hello"
    );

    // Not allowed to replace: the existing file survives, no part file stays.
    let dest = out.join("data/empty.txt");
    fs::write(&dest, b"mine").unwrap();
    let job = manager.add(
        &c,
        Work::Download {
            key: format!("{key}empty.txt"),
            dest: dest.clone(),
            replace: false,
        },
    );
    assert!(matches!(wait(&job), State::Failed(_)));
    assert_eq!(fs::read(&dest).unwrap(), b"mine");

    // Cancelled uploads leave no object, cancelled downloads no file.
    let job = manager.add(
        &c,
        Work::Upload {
            path: source.join("big.bin"),
            key: format!("{root}cancelled.bin"),
        },
    );
    while job.progress().0 == 0 && job.is_active() {
        std::thread::yield_now();
    }
    manager.cancel(&job);
    assert_eq!(wait(&job), State::Cancelled);
    assert_eq!(c.head(&format!("{root}cancelled.bin")).unwrap(), None);

    let dest = out.join("cancelled.bin");
    let job = manager.add(
        &c,
        Work::Download {
            key: format!("{key}big.bin"),
            dest: dest.clone(),
            replace: false,
        },
    );
    manager.cancel(&job);
    assert_eq!(wait(&job), State::Cancelled);
    assert!(!dest.exists());
    assert!(no_parts(&out) && no_parts(&out.join("data")));

    // Previews, including the range request on an empty object.
    for (name, kind) in [
        ("empty.txt", preview::Kind::Text),
        ("nested/small.md", preview::Kind::Markdown),
    ] {
        preview::load(&c, &format!("{key}{name}"), kind, &none).unwrap();
    }
    let p = preview::load(&c, &format!("{key}big.bin"), preview::Kind::Text, &none).unwrap();
    assert!(p.truncated);
}

fn no_parts(dir: &Path) -> bool {
    fs::read_dir(dir)
        .unwrap()
        .all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".part"))
}

#[test]
fn pages_and_errors() {
    let Some((c, root, _cleanup)) = setup("pages") else {
        return;
    };
    if env::var("QUIOA_TEST_MANY").is_ok() {
        for i in 0..1005 {
            put(&c, &format!("{root}{i:05}"), b"x");
        }
        let first = c.list(&root, None).unwrap();
        assert_eq!(first.entries.len(), 1000);
        let second = c.list(&root, first.next.as_deref()).unwrap();
        assert_eq!((second.entries.len(), second.next), (5, None));
        assert_eq!(c.list_all(&root, &Cancel::default()).unwrap().len(), 1005);
    }
    let good = connection().unwrap();
    let wrong = Client::new(&Connection {
        secret_key: "wrong".into(),
        ..good.clone()
    })
    .unwrap();
    assert_eq!(wrong.test().unwrap_err().status(), Some(403));
}

/// QUIOA_TEST_PUBLIC_BUCKET names a bucket on the same endpoint anyone can read.
#[test]
fn anonymous_access() {
    let (Some(connection), Ok(bucket)) = (connection(), env::var("QUIOA_TEST_PUBLIC_BUCKET"))
    else {
        return;
    };
    let client = Client::new(&Connection {
        bucket,
        anonymous: true,
        ..connection
    })
    .unwrap();
    assert!(!client.can_write());
    client.test().unwrap();
}
