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

/// [`plan_known`] with every file known.
fn plan(roots: &[PathBuf], older_than_days: u32) -> Vec<Group> {
    plan_known(roots, older_than_days, &|_| true)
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
    assert_eq!(remove_originals(g, &out.hashes), Removed { files: 2, kept: 0, failed: 0 });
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
fn archive_member_and_decompressed_size_limits() {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let g = plan(&[dir.path().to_path_buf()], 90).into_iter().find(|g| g.stem == "2020-01").unwrap();
    let a = make(&g, &Options { format: ArchiveFormat::Zip, level: ArchiveLevel::Fast, lock: Lock::None }, &AtomicBool::new(false)).unwrap();
    let scratch = dir.path().join("limited-scratch");
    let e = each_file_with_limits(&a.path, &Unlock::default(), &scratch, Limits { members: 1, bytes: u64::MAX }, &mut |_, _| Ok(true)).unwrap_err();
    assert!(format!("{e:#}").contains("too many files"), "{e:#}");
    let e = each_file_with_limits(
        &a.path,
        &Unlock::default(),
        &scratch,
        Limits { members: 10, bytes: 4 },
        &mut |_, data| {
            std::io::copy(data, &mut std::io::sink())?;
            Ok(true)
        },
    )
    .unwrap_err();
    assert!(format!("{e:#}").contains("size limit"), "{e:#}");
}

#[test]
fn encrypted_scratch_copy_has_a_size_limit() {
    let dir = tempfile::tempdir().unwrap();
    file(&dir.path().join("2020-01/a.png"), b"AAAA", 400 * DAY);
    let g = plan(&[dir.path().to_path_buf()], 90).remove(0);
    let pair = keys::KeyPair::generate(KeyKind::Classic);
    let key_file = dir.path().join("key.txt");
    fs::write(&key_file, pair.identity_file_text()).unwrap();
    let lock = Lock::Keys { keys: vec![pair.public.clone()], preferred: KeyKind::Classic, key_file: None };
    let a = make(&g, &Options { format: ArchiveFormat::Zip, level: ArchiveLevel::Fast, lock }, &AtomicBool::new(false)).unwrap();
    let unlock = Unlock { password: None, key_file: Some(key_file) };
    let e = plain_archive(&a.path, &unlock, &dir.path().join("scratch"), Limits { members: 10, bytes: 4 }).unwrap_err();
    assert!(format!("{e:#}").contains("size limit"), "{e:#}");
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
        // Nothing taken out leaves no empty folder behind.
        let dest = dir.path().join("out");
        fs::create_dir_all(&dest).unwrap();
        assert!(extract_all(&a.path, &wrong, &scratch, &dest).is_err());
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0, "{f:?} left a folder");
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
        let lock = Lock::Keys { keys: vec![pair.public.clone()], preferred: KeyKind::PostQuantum, key_file: None };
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
    let lock = Lock::Keys { keys: vec![pair.public.clone()], preferred: KeyKind::Classic, key_file: None };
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
    assert_eq!(remove_originals(&g, &a1.hashes), Removed { files: 1, kept: 1, failed: 0 });
    assert!(g.members[0].path.exists());
}

#[test]
fn same_size_same_age_replacement_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    file(&dir.path().join("2020-01/a.png"), b"AAAA", 400 * DAY);
    let g = plan(&[dir.path().to_path_buf()], 90).remove(0);
    let a = make(&g, &Options { format: ArchiveFormat::Zip, level: ArchiveLevel::Fast, lock: Lock::None }, &AtomicBool::new(false)).unwrap();
    let path = g.members[0].path.clone();
    let modified = g.members[0].modified;
    fs::write(&path, b"BBBB").unwrap();
    fs::File::options().write(true).open(&path).unwrap().set_modified(modified).unwrap();
    assert_eq!(remove_originals(&g, &a.hashes), Removed { files: 0, kept: 1, failed: 0 });
    assert_eq!(fs::read(path).unwrap(), b"BBBB", "different content must never be deleted");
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
    let a = make(g, &Options { format: ArchiveFormat::Zip, level: ArchiveLevel::Fast, lock: Lock::None }, &AtomicBool::new(false)).unwrap();
    assert_eq!(remove_originals(g, &a.hashes).files, 2);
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
    let lock = Lock::Keys { keys: vec![pair.public.clone()], preferred: KeyKind::PostQuantum, key_file: None };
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

#[test]
fn long_folder_names_keep_the_extension_and_end() {
    let dir = tempfile::tempdir().unwrap();
    for ext in ["7z", "tar.zst.age"] {
        for n in 170..=215 {
            let stem = "s".repeat(n);
            // The folder itself, and then what was made before, are in the way.
            let mut taken = std::collections::HashSet::from([stem.clone()]);
            for _ in 0..3 {
                let p = free_name(dir.path(), &stem, ext);
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                assert!(name.ends_with(&format!(".{ext}")) && name.len() <= 200, "{n}: {name}");
                assert!(is_named_for(&name, &stem), "{n}: {name}");
                assert!(taken.insert(name));
                fs::write(&p, b"x").unwrap();
            }
            for f in fs::read_dir(dir.path()).unwrap().flatten() {
                fs::remove_file(f.path()).unwrap();
            }
        }
    }
}

#[test]
fn a_long_name_comes_out_with_its_extension() {
    let dir = tempfile::tempdir().unwrap();
    let name = format!("{}.png", "n".repeat(206));
    let src = dir.path().join("src");
    file(&src, b"long", 400 * DAY);
    let m = fs::metadata(&src).unwrap();
    let g = Group { dir: dir.path().to_path_buf(), stem: "a".into(), members: vec![Member { path: src, name: name.clone(), size: 4, modified: m.modified().unwrap(), may_go: false }], folder: None };
    let a = make(&g, &Options { format: ArchiveFormat::TarZst, level: ArchiveLevel::Fast, lock: Lock::None }, &AtomicBool::new(false)).unwrap();
    let out = extract(&a.path, &name, &Unlock::default(), dir.path(), dir.path()).unwrap();
    assert_eq!(out.extension().unwrap(), "png");
}

#[test]
fn only_a_file_that_may_go_is_left_out_when_it_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let member = |name: &str, may_go| {
        let path = dir.path().join(name);
        file(&path, b"data", 400 * DAY);
        let m = fs::metadata(&path).unwrap();
        Member { path, name: name.into(), size: 4, modified: m.modified().unwrap(), may_go }
    };
    let members = vec![member("a.png", false), member("thumb.jpg", true), member("b.png", false)];
    fs::remove_file(&members[1].path).unwrap();
    let mut g = Group { dir: dir.path().to_path_buf(), stem: "a".into(), members, folder: None };
    for format in [ArchiveFormat::SevenZ, ArchiveFormat::Zip, ArchiveFormat::TarZst] {
        let opts = Options { format, level: ArchiveLevel::Fast, lock: Lock::None };
        let a = make(&g, &opts, &AtomicBool::new(false)).unwrap();
        let names: Vec<String> = list(&a.path, &Unlock::default(), dir.path()).unwrap().into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["a.png", "b.png"], "{format:?}");
        // A file of the user's that is gone still ends the run, and leaves no archive.
        g.members[1].may_go = false;
        g.stem = "failed".into();
        assert!(make(&g, &opts, &AtomicBool::new(false)).is_err(), "{format:?}");
        assert!(!fs::read_dir(dir.path()).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("failed")));
        g.members[1].may_go = true;
        g.stem = "a".into();
    }
}

#[test]
fn huge_ages_are_no_error() {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    assert!(plan(&[dir.path().to_path_buf()], u32::MAX).is_empty());
    assert!(plan(&[dir.path().to_path_buf()], 200_000).is_empty());
}

/// Bytes that don't get smaller.
fn noise(len: usize, mut n: u32) -> Vec<u8> {
    std::iter::repeat_with(|| {
        n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (n >> 24) as u8
    })
    .take(len)
    .collect()
}

#[test]
fn a_damaged_file_does_not_keep_the_others_in_a_7z() {
    let dir = tempfile::tempdir().unwrap();
    for (i, n) in ["a", "b", "c"].into_iter().enumerate() {
        file(&dir.path().join(format!("2020-01/{n}.png")), &noise(50_000, i as u32), 400 * DAY);
    }
    let g = plan(&[dir.path().to_path_buf()], 90).remove(0);
    let a = make(&g, &Options { format: ArchiveFormat::SevenZ, level: ArchiveLevel::Fast, lock: Lock::None }, &AtomicBool::new(false)).unwrap();
    let good = fs::read(&a.path).unwrap();
    let (scratch, out) = (dir.path().join("s"), dir.path().join("out"));
    fs::create_dir(&out).unwrap();
    // Each file is about 50,000 bytes of it, one after the other.
    for (damaged, at) in [("a.png", 25_000), ("b.png", 75_000), ("c.png", 125_000)] {
        let mut bytes = good.clone();
        bytes[at] ^= 0xff;
        fs::write(&a.path, &bytes).unwrap();
        for (i, n) in ["a.png", "b.png", "c.png"].into_iter().enumerate() {
            let r = extract(&a.path, n, &Unlock::default(), &scratch, &out);
            if n == damaged {
                assert!(r.is_err(), "{n} is damaged");
            } else {
                assert_eq!(fs::read(r.unwrap_or_else(|e| panic!("{n} with {damaged} damaged: {e:#}"))).unwrap(), noise(50_000, i as u32));
            }
        }
        assert!(list(&a.path, &Unlock::default(), &scratch).is_err());
    }
}

#[test]
fn two_jobs_can_open_a_locked_archive_at_once() {
    let dir = tempfile::tempdir().unwrap();
    file(&dir.path().join("2020-01/a.png"), &noise(4_000_000, 1), 400 * DAY);
    let g = plan(&[dir.path().to_path_buf()], 90).remove(0);
    let pair = keys::KeyPair::generate(KeyKind::PostQuantum);
    let key_file = dir.path().join("key.txt");
    fs::write(&key_file, pair.identity_file_text()).unwrap();
    let lock = || Lock::Keys { keys: vec![pair.public.clone()], preferred: KeyKind::PostQuantum, key_file: None };
    let opts = || Options { format: ArchiveFormat::Zip, level: ArchiveLevel::Fast, lock: lock() };
    let a = make(&g, &opts(), &AtomicBool::new(false)).unwrap();
    let unlock = Unlock { password: None, key_file: Some(key_file) };
    let (scratch, out) = (dir.path().join("s"), dir.path().join("out"));
    fs::create_dir(&out).unwrap();
    std::thread::scope(|s| {
        for _ in 0..6 {
            s.spawn(|| assert_eq!(fs::metadata(extract(&a.path, "a.png", &unlock, &scratch, &out).unwrap()).unwrap().len(), 4_000_000));
        }
    });
    // Another archive under the same name: not the old copy's files.
    file(&g.members[0].path, b"other", 400 * DAY);
    fs::remove_file(&a.path).unwrap();
    let g = plan(&[dir.path().to_path_buf()], 90).into_iter().find(|g| g.stem == "2020-01").unwrap();
    let b = make(&g, &opts(), &AtomicBool::new(false)).unwrap();
    assert_eq!(a.path, b.path);
    assert_eq!(list(&b.path, &unlock, &scratch).unwrap(), [("a.png".to_string(), 5)]);
}

#[cfg(unix)]
#[test]
fn names_with_a_backslash_are_archived() {
    let dir = tempfile::tempdir().unwrap();
    file(&dir.path().join("2020-01/a\\b.png"), b"odd", 400 * DAY);
    let g = plan(&[dir.path().to_path_buf()], 90).remove(0);
    for format in ArchiveFormat::ALL {
        let a = make(&g, &Options { format, level: ArchiveLevel::Fast, lock: Lock::None }, &AtomicBool::new(false)).unwrap_or_else(|e| panic!("{format:?}: {e:#}"));
        assert_eq!(list(&a.path, &Unlock::default(), dir.path()).unwrap()[0].0, "a\\b.png");
    }
}

#[test]
fn only_locks_count_as_locked() {
    for (e, want) in [
        (anyhow!(NEEDS_PASSWORD), Some(Locked::Password)),
        (anyhow!(WRONG_PASSWORD).context("a.7z"), Some(Locked::Password)),
        (anyhow!(WRONG_KEY), Some(Locked::Key)),
        (anyhow!("cannot open /home/user/monkey/a.7z"), None),
        (anyhow!("key.png isn't in a.7z"), None),
    ] {
        assert_eq!(locked_out(&e), want, "{e:#}");
    }
    // A key file that went away, or isn't one.
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let g = plan(&[dir.path().to_path_buf()], 90).into_iter().find(|g| g.stem == "2020-01").unwrap();
    let keys = vec![keys::KeyPair::generate(KeyKind::PostQuantum).public.clone()];
    let a = make(&g, &Options { format: ArchiveFormat::TarZst, level: ArchiveLevel::Fast, lock: Lock::Keys { keys, preferred: KeyKind::PostQuantum, key_file: None } }, &AtomicBool::new(false)).unwrap();
    for f in ["missing.txt", "loose.png"] {
        let e = list(&a.path, &Unlock { password: None, key_file: Some(dir.path().join(f)) }, dir.path()).unwrap_err();
        assert_eq!(locked_out(&e), Some(Locked::Key), "{e:#}");
    }
    fs::write(&a.path, b"damaged").unwrap();
    assert_eq!(locked_out(&list(&a.path, &Unlock::default(), dir.path()).unwrap_err()), None);
}

#[test]
fn single_files_copy_and_encrypt_on_their_own() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("shot.png");
    fs::write(&src, vec![3u8; 50_000]).unwrap();
    // Plain.
    let plain = dir.path().join("copy.png");
    assert_eq!(copy_file(&src, &plain, &Lock::None).unwrap(), 50_000);
    assert_eq!(fs::read(&plain).unwrap(), fs::read(&src).unwrap());
    assert!(!is_single_file(&plain));
    // A password, replacing an older copy.
    let pw = || SecretString::from("right".to_string());
    let enc = dir.path().join("shot.png.age");
    fs::write(&enc, b"older").unwrap();
    copy_file(&src, &enc, &Lock::Password(pw())).unwrap();
    assert!(is_single_file(&enc) && !is_single_file(Path::new("2026-11.7z.age")) && !is_single_file(Path::new("2026-11.tar.zst.age")));
    assert_eq!(locked(&enc).unwrap(), Locked::Password);
    let out = dir.path().join("out");
    fs::create_dir_all(&out).unwrap();
    let wrong = Unlock { password: Some(SecretString::from("wrong".to_string())), key_file: None };
    assert!(decrypt_file(&enc, &wrong, &out).is_err());
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0, "nothing left after a wrong password");
    let got = decrypt_file(&enc, &Unlock { password: Some(pw()), key_file: None }, &out).unwrap();
    assert_eq!(got.file_name().unwrap(), "shot.png");
    assert_eq!(fs::read(&got).unwrap(), vec![3u8; 50_000]);
    // Post-quantum keys.
    let pair = keys::KeyPair::generate(KeyKind::PostQuantum);
    let key_file = dir.path().join("key.txt");
    fs::write(&key_file, pair.identity_file_text()).unwrap();
    let k = dir.path().join("k.png.age");
    copy_file(&src, &k, &Lock::Keys { keys: vec![pair.public.clone()], preferred: KeyKind::PostQuantum, key_file: None }).unwrap();
    assert!(fs::read(&k).unwrap().windows(14).any(|w| w == b"mlkem768x25519"));
    let got = decrypt_file(&k, &Unlock { password: None, key_file: Some(key_file) }, &out).unwrap();
    assert_eq!(fs::read(&got).unwrap(), vec![3u8; 50_000]);
    assert!(!dir.path().join("k.png.age.partial").exists());
}

#[test]
fn a_private_key_file_checks_what_was_locked_in_full() {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let pair = keys::KeyPair::generate(KeyKind::PostQuantum);
    let key_file = dir.path().join("key.txt");
    fs::write(&key_file, pair.identity_file_text()).unwrap();
    let other_file = dir.path().join("other.txt");
    fs::write(&other_file, keys::KeyPair::generate(KeyKind::PostQuantum).identity_file_text()).unwrap();
    let lock = |kf: &Path| Lock::Keys { keys: vec![pair.public.clone()], preferred: KeyKind::PostQuantum, key_file: Some(kf.to_path_buf()) };
    let g = plan(&[dir.path().to_path_buf()], 90).into_iter().find(|g| g.stem == "2020-01").unwrap();
    // The right key: decrypted and compared; another key or none still makes the archive.
    for (kf, checked) in [(&key_file, true), (&other_file, false), (&dir.path().join("missing.txt"), false)] {
        let a = make(&g, &Options { format: ArchiveFormat::SevenZ, level: ArchiveLevel::Fast, lock: lock(kf) }, &AtomicBool::new(false)).unwrap();
        let src = dir.path().join("loose.png");
        assert_eq!(decrypts_to(&a.path, &a.path, &lock(kf)).is_err(), checked, "an archive never decrypts to itself");
        let copy = dir.path().join("loose.png.age");
        copy_file(&src, &copy, &lock(kf)).unwrap();
        assert_eq!(decrypts_to(&copy, &src, &lock(kf)).unwrap(), checked);
        // Other bytes than the original are caught.
        assert_eq!(decrypts_to(&copy, &dir.path().join("fresh.png"), &lock(kf)).is_err(), checked);
        fs::remove_file(&a.path).unwrap();
    }
}

#[test]
fn only_known_files_are_planned() {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let known = |p: &Path| p.file_name().is_some_and(|n| n == "a.png" || n == "e.png");
    let groups = plan_known(&[dir.path().to_path_buf()], 90, &known);
    let mut got: Vec<_> = groups.iter().map(|g| (g.stem.clone(), g.folder.is_some(), g.members.iter().map(|m| m.name.clone()).collect::<Vec<_>>())).collect();
    got.sort();
    // b.png isn't known: 2020-01 isn't packed whole, a.png goes alone in its month inside it.
    // Week 6 holds only known files: packed whole as before.
    let a_month = {
        let d: chrono::DateTime<Local> = (SystemTime::now() - 400 * DAY).into();
        format!("{}-{:02}", d.year(), d.month())
    };
    let mut want = vec![(a_month.clone(), false, vec!["a.png".to_string()]), ("Week 6".to_string(), true, vec!["e.png".to_string()])];
    want.sort();
    assert_eq!(got, want);
    assert_eq!(groups.iter().find(|g| g.stem == a_month).unwrap().dir, dir.path().join("2020-01"));
    // Nothing known: nothing planned.
    assert!(plan_known(&[dir.path().to_path_buf()], 90, &|_| false).is_empty());
}

#[test]
fn several_files_come_out_in_one_pass() {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let g = plan(&[dir.path().to_path_buf()], 90).into_iter().find(|g| g.stem == "2020-01").unwrap();
    for format in [ArchiveFormat::TarZst, ArchiveFormat::SevenZ, ArchiveFormat::Zip] {
        let a = make(&g, &Options { format, level: ArchiveLevel::Fast, lock: Lock::None }, &AtomicBool::new(false)).unwrap();
        let (da, db) = (dir.path().join(format!("x-{format:?}/a")), dir.path().join(format!("x-{format:?}/b")));
        fs::create_dir_all(&da).unwrap();
        fs::create_dir_all(&db).unwrap();
        let dirs = HashMap::from([("a.png".to_string(), da.clone()), ("b.png".to_string(), db.clone()), ("none.png".to_string(), da.clone())]);
        let got = extract_each(&a.path, &dirs, &Unlock::default(), dir.path()).unwrap();
        assert_eq!(got.len(), 2, "{format:?}");
        assert_eq!(fs::read(&got["a.png"]).unwrap(), b"first old shot");
        assert_eq!(got["b.png"], db.join("b.png"));
        assert!(extract(&a.path, "none.png", &Unlock::default(), dir.path(), &da).is_err());
        fs::remove_file(&a.path).unwrap();
    }
}
