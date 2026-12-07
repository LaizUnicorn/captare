use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use super::*;

/// Both with a password of their own, and tar, whose formats are all locked the same way
/// (age makes every try slow on purpose).
const PASSWORD_FORMATS: [ArchiveFormat; 4] = [ArchiveFormat::SevenZ, ArchiveFormat::Zip, ArchiveFormat::TarZst, ArchiveFormat::TarGz];
const DAY: Duration = Duration::from_secs(86_400);

fn file(path: &Path, data: &[u8], age: Duration) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
    let f = fs::File::options().write(true).open(path).unwrap();
    f.set_modified(SystemTime::now() - age).unwrap();
}

/// Shots in month folders: an old month, a new month, a week folder, loose files.
fn tree(root: &Path) {
    file(&root.join("2020-01/a.png"), b"first old shot", 400 * DAY);
    file(&root.join("2020-01/b.png"), &vec![7u8; 300_000], 399 * DAY);
    file(&root.join("2020-01/desktop.ini"), b"[x]", 10 * DAY);
    file(&root.join("new/c.png"), b"recent", DAY);
    file(&root.join("new/d.png"), b"older", 200 * DAY);
    file(&root.join("2020-02/Week 6/e.png"), b"week shot", 380 * DAY);
    file(&root.join("loose.png"), b"loose and old", 500 * DAY);
    file(&root.join("fresh.png"), b"loose and new", DAY);
    file(&root.join("old.7z"), b"an archive already", 900 * DAY);
}

#[test]
fn plan_follows_the_folders() {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let groups = plan(&[dir.path().to_path_buf()], 90);
    let mut names: Vec<_> = groups.iter().map(|g| (g.stem.clone(), g.members.iter().map(|m| m.name.clone()).collect::<Vec<_>>())).collect();
    names.sort();
    let loose_month = {
        let d: chrono::DateTime<Local> = (SystemTime::now() - 500 * DAY).into();
        format!("{}-{:02}", d.year(), d.month())
    };
    // "new" spans months, so it isn't one period: its old month is packed inside it.
    let d_month = {
        let d: chrono::DateTime<Local> = (SystemTime::now() - 200 * DAY).into();
        format!("{}-{:02}", d.year(), d.month())
    };
    let mut want = vec![
        ("2020-01".to_string(), vec!["a.png".to_string(), "b.png".to_string()]),
        (d_month, vec!["d.png".to_string()]),
        ("Week 6".to_string(), vec!["e.png".to_string()]),
        (loose_month, vec!["loose.png".to_string()]),
    ];
    want.sort();
    // The existing archive is left alone.
    assert_eq!(names, want);
    let week = groups.iter().find(|g| g.stem == "Week 6").unwrap();
    // The paths are the ones given, not canonical ones.
    assert_eq!(week.dir, dir.path().join("2020-02"));
    // A root inside another root is walked once.
    let twice = plan(&[dir.path().to_path_buf(), dir.path().join("2020-02")], 90);
    assert_eq!(twice.len(), groups.len());
}

fn roundtrip(format: ArchiveFormat, lock: Lock, unlock: Unlock) -> (Archived, Locked, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let groups = plan(&[dir.path().to_path_buf()], 90);
    let g = groups.iter().find(|g| g.stem == "2020-01").unwrap();
    let out = make(g, &Options { format, level: ArchiveLevel::Fast, lock }, &AtomicBool::new(false)).unwrap();
    assert!(out.path.exists());
    assert!(!with_suffix(&out.path, ".partial").exists());
    let lock_kind = locked(&out.path).unwrap();
    let scratch = dir.path().join("scratch");
    let mut listed = list(&out.path, &unlock, &scratch).unwrap();
    listed.sort();
    assert_eq!(listed, vec![("a.png".to_string(), 14), ("b.png".to_string(), 300_000)]);
    let dest = dir.path().join("out");
    fs::create_dir_all(&dest).unwrap();
    let got = extract(&out.path, "b.png", &unlock, &scratch, &dest).unwrap();
    assert_eq!(fs::read(&got).unwrap(), vec![7u8; 300_000]);
    let (folder, n) = extract_all(&out.path, &unlock, &scratch, &dest).unwrap();
    assert_eq!((folder.file_name().unwrap().to_str().unwrap(), n), ("2020-01", 2));
    assert_eq!(fs::read(folder.join("a.png")).unwrap(), b"first old shot");
    // A second copy goes beside it, not over it.
    assert!(extract_all(&out.path, &unlock, &scratch, &dest).unwrap().0.ends_with("2020-01 (2)"));
    // Originals go only now, and the emptied folder (desktop.ini aside) with them.
    assert_eq!(remove_originals(g), Removed { files: 2, kept: 0, failed: 0 });
    assert!(!dir.path().join("2020-01").exists());
    (out, lock_kind, dir)
}

#[test]
fn every_format_round_trips_unlocked() {
    for f in ArchiveFormat::ALL {
        let (a, l, _dir) = roundtrip(f, Lock::None, Unlock::default());
        assert!(a.path.to_string_lossy().ends_with(&format!("2020-01.{}", f.extension())), "{}", a.path.display());
        assert_eq!(l, Locked::No);
    }
}

#[test]
fn every_level_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let g = plan(&[dir.path().to_path_buf()], 90).into_iter().find(|g| g.stem == "2020-01").unwrap();
    for format in ArchiveFormat::ALL {
        for level in [ArchiveLevel::Normal, ArchiveLevel::Best] {
            // `make` reads every file back before it returns.
            let a = make(&g, &Options { format, level, lock: Lock::None }, &AtomicBool::new(false)).unwrap_or_else(|e| panic!("{format:?} {level:?}: {e:#}"));
            assert_eq!(a.size < 300_000, format != ArchiveFormat::Tar, "{format:?} {level:?}: {}", a.size);
        }
    }
}

#[test]
fn a_cut_off_archive_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut n = 1u32;
    let noise: Vec<u8> = std::iter::repeat_with(|| { n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223); (n >> 24) as u8 }).take(400_000).collect();
    file(&dir.path().join("2020-01/a.png"), &noise, 400 * DAY);
    let g = plan(&[dir.path().to_path_buf()], 90).remove(0);
    for format in ArchiveFormat::ALL {
        let a = make(&g, &Options { format, level: ArchiveLevel::Fast, lock: Lock::None }, &AtomicBool::new(false)).unwrap();
        fs::File::options().write(true).open(&a.path).unwrap().set_len(a.size / 2).unwrap();
        assert!(list(&a.path, &Unlock::default(), &dir.path().join("s")).is_err(), "{format:?} read as if it were whole");
    }
}

#[test]
fn every_format_round_trips_with_a_password() {
    let pw = || SecretString::from("correct horse".to_string());
    for f in PASSWORD_FORMATS {
        let (a, l, _dir) = roundtrip(f, Lock::Password(pw()), Unlock { password: Some(pw()), key_file: None });
        assert_eq!(l, Locked::Password, "{f:?}");
        assert_eq!(a.path.to_string_lossy().ends_with(".age"), f.is_tar());
    }
}

#[test]
fn wrong_or_missing_password_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let g = plan(&[dir.path().to_path_buf()], 90).into_iter().find(|g| g.stem == "2020-01").unwrap();
    for f in PASSWORD_FORMATS {
        let a = make(&g, &Options { format: f, level: ArchiveLevel::Fast, lock: Lock::Password(SecretString::from("right".to_string())) }, &AtomicBool::new(false)).unwrap();
        let scratch = dir.path().join("s");
        assert!(list(&a.path, &Unlock::default(), &scratch).is_err(), "{f:?} opened without a password");
        let wrong = Unlock { password: Some(SecretString::from("wrong".to_string())), key_file: None };
        assert!(list(&a.path, &wrong, &scratch).is_err(), "{f:?} opened with a wrong password");
    }
}

#[test]
fn post_quantum_keys_lock_every_format() {
    let dir = tempfile::tempdir().unwrap();
    let pair = keys::KeyPair::generate(KeyKind::PostQuantum);
    let key_file = dir.path().join("key.txt");
    fs::write(&key_file, pair.identity_file_text()).unwrap();
    let other = keys::KeyPair::generate(KeyKind::PostQuantum);
    let other_file = dir.path().join("other.txt");
    fs::write(&other_file, other.identity_file_text()).unwrap();
    for f in ArchiveFormat::ALL {
        let lock = Lock::Keys { keys: vec![pair.public.clone()], preferred: KeyKind::PostQuantum };
        let (a, l, _dir) = roundtrip(f, lock, Unlock { password: None, key_file: Some(key_file.clone()) });
        assert_eq!(l, Locked::Key);
        assert_eq!(a.key_kind, Some(KeyKind::PostQuantum));
        assert!(a.path.to_string_lossy().ends_with(".age"));
        // The header names the hybrid post-quantum recipient type.
        let head = fs::read(&a.path).unwrap();
        assert!(head.windows(14).any(|w| w == b"mlkem768x25519"));
        let scratch = a.path.parent().unwrap().join("s2");
        assert!(list(&a.path, &Unlock { password: None, key_file: Some(other_file.clone()) }, &scratch).is_err());
        assert!(list(&a.path, &Unlock::default(), &scratch).is_err());
    }
}

#[test]
fn classic_keys_work_when_chosen() {
    let dir = tempfile::tempdir().unwrap();
    let pair = keys::KeyPair::generate(KeyKind::Classic);
    let key_file = dir.path().join("key.txt");
    fs::write(&key_file, pair.identity_file_text()).unwrap();
    let lock = Lock::Keys { keys: vec![pair.public.clone()], preferred: KeyKind::Classic };
    let (a, l, _dir) = roundtrip(ArchiveFormat::TarZst, lock, Unlock { password: None, key_file: Some(key_file) });
    assert_eq!((l, a.key_kind), (Locked::Key, Some(KeyKind::Classic)));
}

#[test]
fn changed_files_are_kept_and_names_never_clash() {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let g = plan(&[dir.path().to_path_buf()], 90).into_iter().find(|g| g.stem == "2020-01").unwrap();
    let opts = Options { format: ArchiveFormat::Zip, level: ArchiveLevel::Fast, lock: Lock::None };
    let a1 = make(&g, &opts, &AtomicBool::new(false)).unwrap();
    let a2 = make(&g, &opts, &AtomicBool::new(false)).unwrap();
    assert_ne!(a1.path, a2.path);
    assert!(a2.path.to_string_lossy().ends_with("2020-01 (2).zip"));
    // a.png changes after packing: it stays, and so does its folder.
    file(&g.members[0].path, b"edited since", Duration::from_secs(1));
    assert_eq!(remove_originals(&g), Removed { files: 1, kept: 1, failed: 0 });
    assert!(g.members[0].path.exists());
}

#[test]
fn cancel_leaves_no_partial_files() {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let g = plan(&[dir.path().to_path_buf()], 90).into_iter().find(|g| g.stem == "2020-01").unwrap();
    let err = make(&g, &Options { format: ArchiveFormat::SevenZ, level: ArchiveLevel::Fast, lock: Lock::None }, &AtomicBool::new(true));
    assert!(err.is_err());
    let left: Vec<_> = fs::read_dir(&g.dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert!(!left.iter().any(|n| n.contains("partial") || n.starts_with("2020-01.")), "{left:?}");
}

#[test]
fn private_keys_are_never_packed() {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    for (name, kind) in [("2020-01/captare-archive-key.txt", KeyKind::PostQuantum), ("my key", KeyKind::Classic)] {
        file(&dir.path().join(name), keys::KeyPair::generate(kind).identity_file_text().as_bytes(), 500 * DAY);
    }
    let groups = plan(&[dir.path().to_path_buf()], 90);
    assert!(groups.iter().flat_map(|g| &g.members).all(|m| !m.name.contains("key")));
    // The folder's captures are still packed; the key stays, and its folder with it.
    let g = groups.iter().find(|g| g.stem == "2020-01").unwrap();
    assert_eq!(remove_originals(g).files, 2);
    assert!(dir.path().join("2020-01/captare-archive-key.txt").exists());
}

#[test]
fn leftovers_of_an_interrupted_run_go() {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let root = [dir.path().to_path_buf()];
    let plain = dir.path().join("2020-02/Week 6.7z.age.inner.partial");
    let part = dir.path().join("2020-01.7z.age.partial");
    let other = dir.path().join("notes.inner.partial");
    for p in [&plain, &part, &other] {
        file(p, b"cut short", DAY);
    }
    remove_leftovers(&root);
    assert!(!plain.exists() && other.exists());
    // The name is used, not "2020-01 (2)", and the partial file is gone.
    let g = plan(&root, 90).into_iter().find(|g| g.stem == "2020-01").unwrap();
    let pair = keys::KeyPair::generate(KeyKind::PostQuantum);
    let lock = Lock::Keys { keys: vec![pair.public.clone()], preferred: KeyKind::PostQuantum };
    let a = make(&g, &Options { format: ArchiveFormat::SevenZ, level: ArchiveLevel::Fast, lock }, &AtomicBool::new(false)).unwrap();
    assert_eq!(a.path, dir.path().join("2020-01.7z.age"));
    assert!(!part.exists());
}

#[test]
fn archive_names_belong_to_their_period() {
    for n in ["2026-05.7z", "2026-05 (2).tar.zst.age", "2026-05 (12).zip"] {
        assert!(is_named_for(n, "2026-05"), "{n}");
    }
    for n in ["2026-05b.7z", "2026-05 (x).7z", "2026-05", "2026-05.txt", "2026-06.7z"] {
        assert!(!is_named_for(n, "2026-05"), "{n}");
    }
}
