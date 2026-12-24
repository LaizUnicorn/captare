//! The original `captare <action> [FILE…]` form, kept exactly as it was: desktop
//! shortcuts, the file manager's "Upload with Captare" and scripts bind these. The
//! command is handed to the running instance (which is started if needed) and the CLI
//! returns at once.

use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::bail;
use captare_core::HotkeyAction;
use clap::Parser;

use crate::command::{Command, Page};
use crate::ui::task_settings::TaskPage;

#[derive(Parser, Debug, Default, PartialEq)]
#[command(name = "captare", no_binary_name = true, disable_help_flag = true, disable_version_flag = true)]
pub struct LegacyArgs {
    /// Action to run, or `upload`/`edit`/`pin` followed by files.
    pub action: Option<String>,
    /// Files for `upload`, `edit`, `pin`.
    pub files: Vec<PathBuf>,
    /// Use the task settings of this workflow.
    #[arg(long)]
    pub workflow: Option<String>,
    /// Start in the background without opening the main window.
    #[arg(long, short = 'b')]
    pub background: bool,
    /// Start a new instance even if one is running (it takes over the IPC socket).
    #[arg(long)]
    pub replace: bool,
    /// The global flags, also after the action (`captare region -q`): clap gives everything
    /// after an unknown word to this parser.
    #[arg(long, short = 'q')]
    pub quiet: bool,
    #[arg(long)]
    pub json: bool,
    #[arg(long, short = 'h')]
    pub help: bool,
}

impl LegacyArgs {
    /// Parse the words of an unrecognized subcommand (`region`, `monitor-1`,
    /// `workflow:Name`, `edit FILE`, …) with the flags that may follow it.
    pub fn from_words(words: &[OsString]) -> Result<LegacyArgs, clap::Error> {
        LegacyArgs::try_parse_from(words)
    }
}

/// Main-window pages and other windows that `captare <name>` opens.
pub const PAGES: &[&str] = &[
    "settings",
    "history",
    "about",
    "capture",
    "tools",
    "workflows",
    "hotkeys",
    "tasks",
    "after-capture",
    "after-upload",
    "destinations",
    "custom-uploaders",
    "effects",
    "stats",
    "quit",
];

/// Wrap comma-separated words at `width` columns with a two-space indent.
fn wrap(words: &[String], width: usize) -> String {
    let mut out = String::new();
    let mut line = String::from(" ");
    for (i, w) in words.iter().enumerate() {
        let item = if i + 1 < words.len() { format!(" {w},") } else { format!(" {w}") };
        if line.len() + item.len() > width {
            out.push_str(&line);
            out.push('\n');
            line = String::from(" ");
        }
        line.push_str(&item);
    }
    out.push_str(&line);
    out
}

/// The legacy action and window names, for the `--help` epilogue (generated from the
/// action list so it never goes stale).
pub fn actions_help() -> String {
    let mut actions: Vec<String> = HotkeyAction::all().iter().map(|a| a.id()).collect();
    actions.extend(["monitor-N".to_string(), "workflow:<name>".to_string()]);
    let pages: Vec<String> = PAGES.iter().map(|s| s.to_string()).collect();
    format!(
        "ACTIONS (handed to the running app, like a desktop shortcut; `captare ACTION`):\n{}\n\nWINDOWS (`captare NAME` opens it):\n{}\n\nFILES:\n  upload FILE…, edit FILE, pin FILE",
        wrap(&actions, 88),
        wrap(&pages, 88)
    )
}

/// The same lists as [`actions_help`], as man page (roff) sections.
pub fn actions_man() -> String {
    let mut actions: Vec<String> = HotkeyAction::all().iter().map(|a| a.id()).collect();
    actions.extend(["monitor-N".to_string(), "workflow:<name>".to_string()]);
    let list = |items: &[String]| items.iter().map(|a| format!("\\fB{}\\fR", a.replace('-', "\\-"))).collect::<Vec<_>>().join(", ");
    let pages: Vec<String> = PAGES.iter().map(|s| s.to_string()).collect();
    format!(
        ".SH ACTIONS\n.nh\n.ad l\nHanded to the running app, like a desktop shortcut: \\fBcaptare\\fR \\fIACTION\\fR.\n.PP\n{}\n.SH WINDOWS\n\\fBcaptare\\fR \\fINAME\\fR opens it.\n.PP\n{}\n.SH \"FILE ACTIONS\"\n\\fBcaptare upload\\fR \\fIFILE\\fR..., \\fBcaptare edit\\fR \\fIFILE\\fR, \\fBcaptare pin\\fR \\fIFILE\\fR\n.ad b\n.hy\n",
        list(&actions),
        list(&pages)
    )
}

/// Returns the command to run, and whether the app should start without its main window.
pub fn to_command(a: &LegacyArgs) -> anyhow::Result<(Option<Command>, bool)> {
    let Some(action) = a.action.as_deref() else {
        return Ok((None, false));
    };
    let abs = |files: &[PathBuf]| -> anyhow::Result<Vec<PathBuf>> {
        if files.is_empty() {
            bail!("`{action}` needs at least one file");
        }
        files.iter().map(|f| Ok(std::path::absolute(f)?)).collect()
    };
    // A custom uploader file on its own (Explorer opens `.sxcu` files this way).
    if action.to_ascii_lowercase().ends_with(".sxcu") {
        let mut files = vec![PathBuf::from(action)];
        files.extend(a.files.iter().cloned());
        return Ok((Some(Command::ImportUploaders { paths: abs(&files)? }), true));
    }
    // A link on its own: the file behind it is uploaded.
    if ["http://", "https://"].iter().any(|s| action.get(..s.len()).is_some_and(|a| a.eq_ignore_ascii_case(s))) {
        return Ok((Some(Command::FromBrowser { ask: crate::browser::Ask::UploadLink(action.to_string()) }), true));
    }
    let cmd = match action {
        "upload" => Command::UploadPaths { paths: abs(&a.files)?, workflow: a.workflow.clone() },
        "edit" => Command::EditImage { path: abs(&a.files)?.remove(0) },
        "pin" => Command::PinImage { path: abs(&a.files)?.remove(0) },
        "settings" => Command::ShowMain { page: Some(Page::Settings) },
        "history" => Command::run(captare_core::HotkeyAction::OpenHistory),
        "about" => Command::ShowMain { page: Some(Page::About) },
        // They opened the Capture and Tools pages, which are gone.
        "capture" | "tools" => Command::ShowMain { page: None },
        "workflows" | "hotkeys" => Command::ShowMain { page: Some(Page::Workflows) },
        "tasks" => Command::ShowTaskSettings { page: None },
        "after-capture" => Command::ShowTaskSettings { page: Some(TaskPage::AfterCapture) },
        "after-upload" => Command::ShowTaskSettings { page: Some(TaskPage::AfterUpload) },
        "destinations" => Command::ShowMain { page: Some(Page::Destinations) },
        "stats" => Command::ShowStats,
        "custom-uploaders" => Command::ShowMain { page: Some(Page::CustomUploaders) },
        "effects" => Command::ShowMain { page: Some(Page::Effects) },
        "quit" => Command::Run { action: HotkeyAction::Exit, workflow: None },
        id => match HotkeyAction::from_id(id) {
            Some(action) if !a.files.is_empty() && crate::app::opens_files(&action) => Command::OpenWith { action, paths: abs(&a.files)? },
            Some(action) => Command::Run { action, workflow: a.workflow.clone() },
            None => bail!("unknown action `{id}` (see `captare --help`)"),
        },
    };
    let background = !matches!(cmd, Command::ShowMain { .. });
    Ok((Some(cmd), background))
}

/// Commands that only make sense for a running instance: don't start one just to run
/// them (e.g. `captare stop-recording` when Captare isn't running).
pub fn only_for_running(cmd: &Command) -> bool {
    use captare_core::HotkeyAction as A;
    match cmd {
        Command::Quit => true,
        Command::Run { action, .. } => {
            matches!(action, A::Exit | A::StopRecording | A::AbortRecording | A::RestartRecording | A::PauseRecording | A::StopUploads | A::StopAutoCapture | A::PinToScreenCloseAll | A::ToggleHotkeys)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(action: &str) -> LegacyArgs {
        LegacyArgs { action: Some(action.into()), files: vec![PathBuf::from("a.png")], ..Default::default() }
    }

    #[test]
    fn every_listed_name_dispatches() {
        for a in HotkeyAction::all() {
            let alone = LegacyArgs { files: vec![], ..args(&a.id()) };
            assert!(matches!(to_command(&alone).unwrap().0, Some(Command::Run { action, .. }) if action == a), "{}", a.id());
            // With a file, the tools for files open it.
            match to_command(&args(&a.id())).unwrap().0 {
                Some(Command::OpenWith { action, paths }) => assert!(action == a && crate::app::opens_files(&a) && paths.len() == 1, "{}", a.id()),
                Some(Command::Run { action, .. }) => assert!(action == a && !crate::app::opens_files(&a), "{}", a.id()),
                _ => panic!("{}", a.id()),
            }
        }
        for p in PAGES {
            assert!(to_command(&args(p)).unwrap().0.is_some(), "{p}");
        }
        for f in ["upload", "edit", "pin"] {
            assert!(to_command(&args(f)).unwrap().0.is_some(), "{f}");
        }
        assert!(to_command(&args("monitor-1")).is_ok());
        assert!(to_command(&args("workflow:x")).is_ok());
        assert!(to_command(&args("nope")).is_err());
        let no_files = LegacyArgs { files: vec![], ..args("upload") };
        assert!(to_command(&no_files).is_err());
    }

    #[test]
    fn help_lists_every_action() {
        let h = actions_help();
        for a in HotkeyAction::all() {
            assert!(h.contains(&a.id()), "{}", a.id());
        }
    }

    #[test]
    fn words_parse_with_trailing_flags() {
        let w = |s: &str| s.split(' ').map(OsString::from).collect::<Vec<_>>();
        let a = LegacyArgs::from_words(&w("fullscreen --workflow Up -b")).unwrap();
        assert_eq!(a.action.as_deref(), Some("fullscreen"));
        assert_eq!(a.workflow.as_deref(), Some("Up"));
        assert!(a.background);
        let a = LegacyArgs::from_words(&w("edit shot.png")).unwrap();
        assert_eq!(a.files, vec![PathBuf::from("shot.png")]);
    }
}
