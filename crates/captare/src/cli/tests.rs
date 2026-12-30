//! Command-line parsing: every original invocation still means what it meant, and the
//! scripted commands parse as documented.

use std::path::PathBuf;

use captare_core::{CaptureKind, HotkeyAction};

use super::*;

fn parse(args: &[&str]) -> Cli {
    let m = command().try_get_matches_from(std::iter::once("captare").chain(args.iter().copied())).unwrap_or_else(|e| panic!("{args:?}: {e}"));
    Cli::from_arg_matches(&m).unwrap()
}

fn try_parse(args: &[&str]) -> Result<Cli, clap::Error> {
    let m = command().try_get_matches_from(std::iter::once("captare").chain(args.iter().copied()))?;
    Cli::from_arg_matches(&m)
}

fn app(args: &[&str]) -> (Option<Command>, bool, bool) {
    match plan(&parse(args)).unwrap_or_else(|e| panic!("{args:?}: {e}")) {
        Plan::App { command, background, replace } => (command, background, replace),
        Plan::Script => panic!("{args:?} should go to the app"),
    }
}

fn abs(p: &str) -> PathBuf {
    std::path::absolute(p).unwrap()
}

#[test]
fn definition_is_consistent() {
    command().debug_assert();
}

#[test]
fn no_arguments_starts_the_app() {
    assert_eq!(app(&[]), (None, false, false));
    assert_eq!(app(&["-b"]), (None, true, false));
    assert_eq!(app(&["--background"]), (None, true, false));
    assert_eq!(app(&["--replace"]), (None, false, true));
}

/// Every action and window name, with and without flags, still produces exactly the
/// command the original parser produced.
#[test]
fn every_legacy_form_is_unchanged() {
    let mut words: Vec<String> = HotkeyAction::all().iter().map(|a| a.id()).collect();
    words.extend(legacy::PAGES.iter().map(|s| s.to_string()));
    words.extend(["monitor-0", "monitor-3", "workflow:Upload to S3", "workflow:x"].map(String::from));
    for w in &words {
        let old = legacy::to_command(&legacy::LegacyArgs { action: Some(w.clone()), ..Default::default() }).unwrap();
        if w == "quit" {
            // `quit` now waits for the instance to exit (a scripted command).
            continue;
        }
        let new = match plan(&parse(&[w])).unwrap() {
            Plan::App { command, background, .. } => (command, background),
            // Scripted subcommands that share a legacy name keep their bare meaning.
            Plan::Script => panic!("`captare {w}` became a scripted command"),
        };
        assert_eq!(new, old, "captare {w}");
    }
    // `quit` is the scripted command now.
    assert!(matches!(parse(&["quit"]).command, Some(Cmd::Quit { .. })));
}

#[test]
fn legacy_forms_with_flags_and_files() {
    let run = |a: HotkeyAction, wf: Option<&str>| Some(Command::Run { action: a, workflow: wf.map(String::from) });
    assert_eq!(app(&["region"]).0, run(HotkeyAction::Capture(CaptureKind::Region), None));
    assert_eq!(app(&["monitor-1"]).0, run(HotkeyAction::Capture(CaptureKind::Monitor(1)), None));
    assert_eq!(app(&["workflow:My Flow"]).0, run(HotkeyAction::RunWorkflow("My Flow".into()), None));
    // --workflow before or after the action.
    assert_eq!(app(&["--workflow", "S3", "fullscreen"]).0, run(HotkeyAction::Capture(CaptureKind::Fullscreen), Some("S3")));
    assert_eq!(app(&["fullscreen", "--workflow", "S3"]).0, run(HotkeyAction::Capture(CaptureKind::Fullscreen), Some("S3")));
    assert_eq!(app(&["fullscreen", "--workflow=S3"]).0, run(HotkeyAction::Capture(CaptureKind::Fullscreen), Some("S3")));
    // -b before or after.
    assert!(app(&["-b", "settings"]).1);
    assert!(app(&["settings", "-b"]).1);
    assert!(!app(&["settings"]).1);
    // Files.
    assert_eq!(app(&["upload", "a.png", "b c.zip"]).0, Some(Command::UploadPaths { paths: vec![abs("a.png"), abs("b c.zip")], workflow: None }));
    for args in [&["--workflow", "S3", "upload", "a.png"], &["upload", "a.png", "--workflow", "S3"]] {
        assert_eq!(app(args).0, Some(Command::UploadPaths { paths: vec![abs("a.png")], workflow: Some("S3".into()) }));
    }
    assert!(app(&["upload", "a.png"]).1, "uploads run in the background");
    assert_eq!(app(&["edit", "shot.png"]).0, Some(Command::EditImage { path: abs("shot.png") }));
    assert_eq!(app(&["pin", "shot.png"]).0, Some(Command::PinImage { path: abs("shot.png") }));
    // Names shared with the new subcommands keep their bare meaning.
    assert_eq!(app(&["capture"]).0, Some(Command::ShowMain { page: None }));
    // `history` opens the History window by itself (Home is the main window).
    assert_eq!(app(&["history"]), (run(HotkeyAction::OpenHistory, None), true, false));
    // Image History is part of History now; its old action still works.
    assert_eq!(HotkeyAction::from_id("open-image-history"), Some(HotkeyAction::OpenImageHistory));
    assert!(!HotkeyAction::all().contains(&HotkeyAction::OpenImageHistory), "no longer offered");
    assert_eq!(app(&["destinations"]).0, Some(Command::ShowMain { page: Some(Page::Destinations) }));
    assert_eq!(app(&["ocr"]).0, run(HotkeyAction::Ocr, None));
    assert_eq!(app(&["--workflow", "W", "ocr"]).0, run(HotkeyAction::Ocr, Some("W")));
    // Unknown words and missing files are usage errors.
    for bad in [&["regoin"][..], &["edit"][..], &["pin"][..]] {
        let e = plan(&parse(bad)).unwrap_err();
        assert_eq!(exit_code(&e), code::USAGE, "{bad:?}");
    }
}

/// A misspelled workflow must not mean the default tasks (and their destination).
#[test]
fn unknown_workflows_are_refused() {
    let workflows = vec![captare_core::task::Workflow { name: "Work".into(), action: HotkeyAction::Ocr, shortcut: None, enabled: true, task: None }];
    let config = captare_core::Config { workflows, ..Default::default() };
    let check = |args: &[&str]| check_workflow(&plan(&parse(args)).unwrap(), || Ok(config.clone()));
    for action in [&["upload", "a.png"][..], &["fullscreen"], &["ocr"]] {
        assert!(check(&[&["--workflow", "Work"], action].concat()).is_ok(), "{action:?}");
        let e = check(&[&["--workflow", "Wrok"], action].concat()).unwrap_err();
        assert_eq!(exit_code(&e), code::USAGE, "{action:?}");
    }
    // Without one the settings aren't even read.
    assert!(check_workflow(&plan(&parse(&["fullscreen"])).unwrap(), || panic!("not needed")).is_ok());
}

#[test]
fn missing_files_are_refused() {
    let check = |args: &[&str]| check_files(&plan(&parse(args)).unwrap());
    assert!(check(&["upload", "Cargo.toml"]).is_ok() && check(&["upload", "src"]).is_ok() && check(&["fullscreen"]).is_ok());
    assert!(check(&["upload", "Cargo.toml", "no-such-file.png"]).unwrap_err().to_string().contains("no-such-file.png does not exist"));
}

fn script(args: &[&str]) -> Cli {
    let c = parse(args);
    assert_eq!(plan(&c).unwrap(), Plan::Script, "{args:?}");
    c
}

#[test]
fn capture_commands() {
    let c = script(&["capture", "fullscreen", "-o", "-"]);
    let Some(Cmd::Capture(a)) = &c.command else { panic!() };
    assert_eq!(a.target, Some(CaptureTarget::Fullscreen));
    assert_eq!(a.opts.output.as_deref(), Some(std::path::Path::new("-")));
    assert!(a.opts.direct());
    // Options before or after the target.
    let c = script(&["capture", "--delay", "2", "--no-cursor", "monitor", "1", "--format", "jpg", "--upload"]);
    let Some(Cmd::Capture(a)) = &c.command else { panic!() };
    assert_eq!(a.target, Some(CaptureTarget::Monitor { index: 1 }));
    assert_eq!(a.target.unwrap().kind(), CaptureKind::Monitor(1));
    assert_eq!(a.opts.delay, Some(2.0));
    assert_eq!(a.opts.cursor(), Some(false));
    assert_eq!(a.opts.format, Some(FormatArg::Jpg));
    assert!(a.opts.upload);
    let c = script(&["capture", "region", "--geometry", "10,20,300,200"]);
    let Some(Cmd::Capture(a)) = &c.command else { panic!() };
    assert_eq!(a.opts.geometry, Some(captare_core::Rect::new(10, 20, 300, 200)));
    let c = script(&["capture", "region", "--geometry", "300x200+10+20"]);
    let Some(Cmd::Capture(a)) = &c.command else { panic!() };
    assert_eq!(a.opts.geometry, Some(captare_core::Rect::new(10, 20, 300, 200)));
    // Task mode: no direct option.
    let c = script(&["--workflow", "W", "capture", "window", "--cursor"]);
    let Some(Cmd::Capture(a)) = &c.command else { panic!() };
    assert!(!a.opts.direct());
    assert_eq!(a.opts.cursor(), Some(true));
    assert_eq!(c.workflow.as_deref(), Some("W"));
    for t in ["fullscreen", "active-monitor", "active-window", "window", "region", "region-freehand", "region-transparent", "last-region", "custom-region"] {
        script(&["capture", t]);
    }
    // Bad values.
    assert!(try_parse(&["capture", "region", "--geometry", "1,2,3"]).is_err());
    assert!(try_parse(&["capture", "region", "--geometry", "0,0,0,5"]).is_err());
    assert!(try_parse(&["capture", "fullscreen", "--delay", "-1"]).is_err());
    assert!(try_parse(&["capture", "fullscreen", "--delay", "999"]).is_err());
    assert!(try_parse(&["capture", "fullscreen", "--format", "exe"]).is_err());
    assert!(try_parse(&["capture", "monitor"]).is_err());
    // Options without a target are a usage error (not the main window).
    let e = plan(&parse(&["capture", "-o", "x.png"])).unwrap_err();
    assert_eq!(exit_code(&e), code::USAGE);
}

#[test]
fn upload_forms() {
    // The original hand-off …
    assert!(matches!(app(&["upload", "a.png"]).0, Some(Command::UploadPaths { .. })));
    // … and the scripted form, chosen by any scripting option or stdin.
    for args in [
        &["upload", "--print", "a.png"][..],
        &["upload", "-p", "a.png"],
        &["upload", "a.png", "--json"],
        &["--json", "upload", "a.png"],
        &["upload", "-d", "imgur", "a.png"],
        &["upload", "--text"],
        &["upload", "-"],
        &["upload"],
        &["upload", "--keep-metadata", "a.jpg"],
        &["upload", "--strip-metadata", "a.jpg"],
        &["upload", "--shorten", "a.png"],
        &["upload", "--clipboard", "a.png"],
        &["upload", "--name", "x.png", "-"],
    ] {
        script(args);
    }
    let c = script(&["upload", "--keep-metadata", "--strip-metadata", "a.jpg"]);
    let Some(Cmd::Upload(u)) = &c.command else { panic!() };
    assert!(u.strip_metadata && !u.keep_metadata, "the last one wins");
}

#[test]
fn other_commands_parse() {
    for args in [
        &["shorten", "https://example.com/a"][..],
        &["destinations", "list"],
        &["destinations", "list", "--kind", "image", "--configured", "--json"],
        &["history", "list", "--limit", "5", "--json"],
        &["history", "list", "-n", "5", "--kind", "image", "--host", "Imgur", "--favorites"],
        &["history", "search", "cat"],
        &["history", "show", "3"],
        &["history", "open", "3", "--url"],
        &["history", "open", "3", "--folder"],
        &["history", "copy-url", "3"],
        &["history", "delete", "3"],
        &["history", "clear", "--yes"],
        &["history", "stats", "--json"],
        &["archive"],
        &["archive", "--dry-run", "--older-than", "30"],
        &["archive", "list"],
        &["archive", "list", "--files", "--json"],
        &["archive", "list", "*.png"],
        &["archive", "extract", "2026-11.7z"],
        &["archive", "extract", "2026-11.7z", "a/shot.png", "b.png", "-o", "out", "--password-stdin"],
        &["archive", "extract", "2026-11.7z.age", "--key", "my.key"],
        &["backup"],
        &["backup", "--dry-run", "--json"],
        &["backup", "--full"],
        &["backup", "list"],
        &["backup", "destinations", "--json"],
        &["open", "actions-toolbar"],
        &["qr", "encode", "hello", "-o", "q.png"],
        &["qr", "encode", "-", "-o", "-", "--size", "4"],
        &["qr", "decode", "q.png"],
        &["qr", "scan"],
        &["ocr", "shot.png"],
        &["ocr", "--screen", "--lang", "eng+deu"],
        &["ocr", "-"],
        &["hash", "a", "b", "--algorithm", "blake3"],
        &["hash", "a", "--check", "abc"],
        &["metadata", "show", "a.jpg"],
        &["metadata", "strip", "a.jpg", "-o", "b.jpg"],
        &["metadata", "strip", "a.jpg", "--in-place"],
        &["image", "convert", "a.png", "-o", "a.webp"],
        &["image", "resize", "a.png", "-o", "b.png", "--width", "100"],
        &["image", "resize", "a.png", "-o", "b.png", "--scale", "50"],
        &["image", "effects", "--list"],
        &["image", "effects", "a.png", "-o", "b.png", "--preset", "Showcase"],
        &["color", "pick"],
        &["color", "pick", "--format", "$hex"],
        &["record", "start"],
        &["record", "start", "--gif", "--fullscreen"],
        &["record", "stop"],
        &["record", "abort"],
        &["open"],
        &["open", "settings"],
        &["open", "screenshots-folder"],
        &["quit"],
        &["quit", "--timeout", "2"],
        &["status", "--json"],
        &["config", "path"],
        &["config", "show"],
        &["config", "get", "capture.backend"],
        &["config", "set", "general.play_sounds", "false"],
        &["config", "edit"],
        &["config", "check"],
        &["workflow", "list"],
        &["workflow", "run", "Capture Region"],
        &["completions", "bash"],
        &["completions", "zsh"],
        &["completions", "fish"],
        &["man"],
        &["-q", "status"],
    ] {
        script(args);
    }
    assert!(try_parse(&["record", "start", "--fullscreen", "--window"]).is_err(), "one target");
    assert!(try_parse(&["metadata", "strip", "a.jpg"]).is_err(), "needs -o or --in-place");
    assert!(try_parse(&["metadata", "strip", "a.jpg", "-o", "b", "--in-place"]).is_err());
    assert!(try_parse(&["image", "resize", "a", "-o", "b", "--scale", "5", "--width", "3"]).is_err());
    assert!(try_parse(&["history", "open", "3", "--url", "--folder"]).is_err());
    assert!(try_parse(&["open", "nowhere"]).is_err());
    assert!(try_parse(&["archive", "--dry-run", "list"]).is_err(), "run flags are not list flags");
    assert!(try_parse(&["backup", "--full", "list"]).is_err());
    assert!(try_parse(&["archive", "extract"]).is_err(), "needs the archive");
    assert!(try_parse(&["shorten"]).is_err());
    assert!(try_parse(&["hash"]).is_err());
}

#[test]
fn record_targets() {
    let t = |args: &[&str]| match parse(args).command {
        Some(Cmd::Record { cmd: RecordCmd::Start { target, .. } }) => target.target(),
        _ => panic!(),
    };
    use crate::command::RecordTarget as R;
    assert_eq!(t(&["record", "start"]), R::Region);
    assert_eq!(t(&["record", "start", "--window"]), R::ActiveWindow);
    assert_eq!(t(&["record", "start", "--last-region"]), R::LastRegion);
    assert_eq!(t(&["record", "start", "--audio"]), R::Audio);
    assert!(try_parse(&["record", "start", "--audio", "--gif"]).is_err());
}

#[test]
fn completions_and_man_page_render() {
    for shell in [clap_complete::Shell::Bash, clap_complete::Shell::Zsh, clap_complete::Shell::Fish] {
        let mut buf = Vec::new();
        completions(shell, &mut buf);
        let s = String::from_utf8(buf).unwrap();
        assert!(s.contains("capture") && s.contains("destinations"), "{shell}");
        assert!(!s.contains("__clipboard-serve"), "hidden helper must not be completed ({shell})");
    }
    let mut buf = Vec::new();
    man(&mut buf).unwrap();
    let s = String::from_utf8(buf).unwrap();
    assert!(s.starts_with(".ie") || s.contains(".TH"), "roff");
    assert!(s.contains("capture"));
}

#[test]
fn every_linked_man_page_exists() {
    let dir = tempfile::tempdir().unwrap();
    let names = man_pages(dir.path()).unwrap();
    assert!(names.contains(&"captare.1".to_string()) && names.contains(&"captare-history-list.1".to_string()), "{names:?}");
    assert!(!names.iter().any(|n| n.contains("help") || n.contains("clipboard-serve")), "{names:?}");
    // Every `captare-…(1)` a page links to was written.
    let mut checked = 0;
    for n in &names {
        let raw = std::fs::read_to_string(dir.path().join(n)).unwrap();
        assert!(raw.contains(".SH \"SEE ALSO\""), "{n}");
        let text = raw.replace("\\fB", "").replace("\\fR", "").replace("\\fI", "").replace("\\-", "-");
        for (i, _) in text.match_indices("captare-") {
            let rest = &text[i..];
            let end = rest.find(|c: char| !(c.is_ascii_lowercase() || c == '-')).unwrap_or(rest.len());
            if rest[end..].starts_with("(1)") {
                let page = format!("{}.1", &rest[..end]);
                assert!(names.contains(&page), "{n} links to missing {page}");
                checked += 1;
            }
        }
    }
    assert!(checked > 50, "only {checked} links found");
}

#[test]
fn geometry_parser() {
    assert_eq!(parse_geometry("1, 2, 3, 4").unwrap(), captare_core::Rect::new(1, 2, 3, 4));
    assert_eq!(parse_geometry("-1920,0,1920,1080").unwrap(), captare_core::Rect::new(-1920, 0, 1920, 1080));
    assert!(parse_geometry("a,b,c,d").is_err());
    assert!(parse_geometry("1,2,3,4,5").is_err());
    assert!(parse_geometry("3x4+1").is_err());
}

#[test]
fn open_targets_map_to_commands() {
    assert_eq!(OpenTarget::Home.command(), Command::ShowMain { page: None });
    // Their pages are gone: the main window opens instead.
    for gone in [OpenTarget::Capture, OpenTarget::Upload, OpenTarget::Tools] {
        assert_eq!(gone.command(), Command::ShowMain { page: None });
    }
    assert_eq!(OpenTarget::Settings.command(), Command::ShowMain { page: Some(Page::Settings) });
    assert_eq!(OpenTarget::Stats.command(), Command::ShowStats);
    assert_eq!(OpenTarget::Tasks.command(), Command::ShowTaskSettings { page: None });
    assert_eq!(OpenTarget::AfterUpload.command(), Command::ShowTaskSettings { page: Some(TaskPage::AfterUpload) });
    assert_eq!(OpenTarget::ScreenshotsFolder.command(), Command::run(HotkeyAction::OpenScreenshotsFolder));
    assert_eq!(OpenTarget::ActionsToolbar.command(), Command::run(HotkeyAction::ActionsToolbar));
}

#[test]
fn replies_map_to_exit_codes() {
    use crate::command::Reply;
    assert!(run::reply_data(Some(Reply::ok())).is_ok());
    let e = run::reply_data(Some(Reply::cancelled())).unwrap_err();
    assert_eq!(exit_code(&e), code::CANCELLED);
    let e = run::reply_data(Some(Reply::error("boom"))).unwrap_err();
    assert_eq!(exit_code(&e), code::FAILURE);
    assert_eq!(e.to_string(), "boom");
    assert!(run::reply_data(None).is_err());
    assert_eq!(exit_code(&Exit::NotRunning.into()), code::NOT_RUNNING);
    assert_eq!(exit_code(&usage("x")), code::USAGE);
}

#[test]
fn global_flags_after_an_action_are_taken() {
    let cli = parse_from(["captare", "region", "-q", "--json"]);
    assert!(cli.quiet && cli.json);
    assert_eq!(app(&["region", "-q"]).0, Some(Command::Run { action: HotkeyAction::Capture(CaptureKind::Region), workflow: None }));
    assert!(!parse_from(["captare", "region"]).quiet);
}

#[test]
fn tables_line_up_wide_characters() {
    assert_eq!(run::columns("abc"), 3);
    assert_eq!(run::columns("截图"), 4);
    assert_eq!(run::columns("e\u{301}"), 1);
}
