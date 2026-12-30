//! Command-line interface.
//!
//! Two kinds of invocation share one parser:
//!
//! * **App commands** - `captare` (start the tray service), the original
//!   `captare <action>` forms (`region`, `monitor-1`, `workflow:Name`, `upload FILE…`,
//!   `edit FILE`, window names) and bare `capture` / `history` / `destinations` / `ocr`:
//!   handed to the running instance (started if needed), returning at once, exactly as
//!   before. See [`legacy`].
//! * **Scripted commands** - `captare capture fullscreen -o -`, `upload --print`,
//!   `history list --json`, … run in this process: they work without the app where
//!   they can (headless capture, upload, history, tools, config) and otherwise ask the
//!   running instance and wait for its answer (interactive selection, recording, color
//!   picking). Results go to stdout, messages and errors to stderr, and the exit code
//!   says what happened (see [`code`]).

use std::ffi::OsString;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;

use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use serde::Serialize;

use crate::command::{Command, Page};
use crate::ui::task_settings::TaskPage;

mod archive;
mod backup;
mod capture;
pub mod clipboard;
mod config;
mod history;
pub mod legacy;
mod run;
mod tools;
mod upload;

pub use run::run;

/// Exit codes.
pub mod code {
    pub const OK: u8 = 0;
    /// Something failed (the message is on stderr).
    pub const FAILURE: u8 = 1;
    /// Bad command line.
    pub const USAGE: u8 = 2;
    /// `captare status`: Captare is not running.
    pub const NOT_RUNNING: u8 = 3;
    /// The user cancelled (closed the overlay, editor or a prompt).
    pub const CANCELLED: u8 = 130;
}

/// Errors that map to a specific exit code.
#[derive(Debug)]
pub enum Exit {
    Cancelled,
    Usage(String),
    NotRunning,
}

impl std::fmt::Display for Exit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Exit::Cancelled => f.write_str("cancelled"),
            Exit::Usage(m) => f.write_str(m),
            Exit::NotRunning => f.write_str("Captare is not running"),
        }
    }
}

impl std::error::Error for Exit {}

pub fn usage(msg: impl Into<String>) -> anyhow::Error {
    Exit::Usage(msg.into()).into()
}

/// The exit code for an error returned by a command.
pub fn exit_code(e: &anyhow::Error) -> u8 {
    match e.downcast_ref::<Exit>() {
        Some(Exit::Cancelled) => code::CANCELLED,
        Some(Exit::Usage(_)) => code::USAGE,
        Some(Exit::NotRunning) => code::NOT_RUNNING,
        None => code::FAILURE,
    }
}

const ABOUT: &str = "Screenshots, screen recording, annotation and sharing";

const LONG_ABOUT: &str = "Screenshots, screen recording, annotation and sharing.

Without a command, starts Captare in the background (tray icon, global shortcuts) or
opens the window of the instance that is already running.";

fn after_help() -> String {
    format!(
        "{}\n\nEXAMPLES:\n  captare region                          select a region (runs your after-capture tasks)\n  captare capture fullscreen -o shot.png  save the screen to a file, without the app\n  captare capture region -o - | wl-copy   select a region, PNG on stdout\n  captare upload --print a.png b.zip      upload here and print the links\n  captare history list --limit 5 --json   recent captures and uploads\n  captare --workflow \"Upload to S3\" fullscreen\n\nEXIT STATUS:\n  0 success, 1 failure, 2 bad usage, 3 not running (status), 130 cancelled",
        legacy::actions_help()
    )
}

#[derive(Parser, Debug)]
#[command(name = "captare", version, about = ABOUT, long_about = LONG_ABOUT, allow_external_subcommands = true, max_term_width = 100)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Cmd>,
    /// Print results as JSON (listings and results of every command).
    #[arg(long, global = true)]
    pub json: bool,
    /// Print only results and errors (no progress or hints).
    #[arg(short, long, global = true)]
    pub quiet: bool,
    /// Use the task settings (destinations, file naming, after-capture tasks) of this workflow.
    #[arg(long, global = true, value_name = "NAME")]
    pub workflow: Option<String>,
    /// Start in the background without opening the main window.
    #[arg(long, short = 'b', global = true)]
    pub background: bool,
    /// Keep settings, history and captures in this folder instead, apart from the usual ones:
    /// a second Captare can run beside the first.
    #[arg(long, global = true, value_name = "FOLDER")]
    pub data_dir: Option<PathBuf>,
    /// Start a new instance even if one is running (it takes over the IPC socket).
    #[arg(long, hide = true, global = true)]
    pub replace: bool,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// Take a screenshot (without a target: open the main window)
    #[command(long_about = CAPTURE_HELP)]
    Capture(CaptureArgs),
    /// Upload files or standard input and print the links
    #[command(long_about = UPLOAD_HELP)]
    Upload(UploadArgs),
    /// Shorten links with the configured (or given) URL shortener
    Shorten(ShortenArgs),
    /// List upload destinations (without a subcommand: open the Destinations page)
    Destinations {
        #[command(subcommand)]
        cmd: Option<DestinationsCmd>,
    },
    /// Browse the capture and upload history (without a subcommand: open the History window)
    History {
        #[command(subcommand)]
        cmd: Option<HistoryCmd>,
    },
    /// Make, read and scan QR codes
    Qr {
        #[command(subcommand)]
        cmd: QrCmd,
    },
    /// Recognize text in an image or on screen (without arguments: select a region in the app)
    Ocr(OcrArgs),
    /// Compute or check file checksums
    Hash(HashArgs),
    /// Pack old captures into archives (as set in Settings → Archive), list the archives and
    /// take files out of them
    #[command(long_about = ARCHIVE_HELP, args_conflicts_with_subcommands = true)]
    Archive(ArchiveArgs),
    /// Back up now, as set in Settings → Backup, or list the backups
    #[command(long_about = BACKUP_HELP, args_conflicts_with_subcommands = true)]
    Backup(BackupArgs),
    /// Show or remove private metadata (GPS, camera, dates) in images
    Metadata {
        #[command(subcommand)]
        cmd: MetadataCmd,
    },
    /// Convert, resize and apply effects to images
    Image {
        #[command(subcommand)]
        cmd: ImageCmd,
    },
    /// Pick colors on screen
    Color {
        #[command(subcommand)]
        cmd: ColorCmd,
    },
    /// Start and stop screen recordings (through the running app)
    Record {
        #[command(subcommand)]
        cmd: RecordCmd,
    },
    /// Open a window or page of the running app (starting it if needed)
    Open {
        #[arg(value_enum, default_value_t = OpenTarget::Home)]
        target: OpenTarget,
    },
    /// Quit the running app and wait until it has exited
    Quit {
        /// Seconds to wait for it to exit (0: don't wait).
        #[arg(long, default_value_t = 5.0, value_name = "SECS", value_parser = parse_secs)]
        timeout: f32,
        /// Also remove what Captare added to Windows (the uninstallers use this).
        #[arg(long, hide = true)]
        uninstall: bool,
    },
    /// Show whether Captare is running (exit status 3 when it is not)
    Status,
    /// Read and change settings (secrets are never shown or changed here)
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// List and run workflows
    Workflow {
        #[command(subcommand)]
        cmd: WorkflowCmd,
    },
    /// Print a shell completion script
    Completions {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// Print the manual page (roff), or write every page to a folder
    Man {
        /// Write captare.1 and a page for each command (captare-capture.1, …) here.
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
    },
    /// Original single-word actions (`region`, `monitor-1`, `workflow:NAME`, `edit FILE`…).
    #[command(external_subcommand)]
    Legacy(Vec<OsString>),
}

const ARCHIVE_HELP: &str = "Pack old screenshots and recordings into archives, as set in Settings → Archive, \
list the archives and take files out of them.

Without a subcommand, archive now (the same work as the app's daily run).

Examples:
  captare archive --dry-run          # what would be archived
  captare archive                    # archive now
  captare archive list               # the archives, with their files and sizes
  captare archive list '*.mp4'       # archived files named like this
  captare archive extract 2026-11.7z -o ~/restored
  captare archive extract 2026-11.7z.age shot.png --key ~/captare.key
  captare archive extract 2026-11.7z --password-stdin < password.txt";

const BACKUP_HELP: &str = "Back up now, as set in Settings → Backup, or list the backups.

A backup holds what Settings → Backup chooses (screenshots, recordings, archives, the history \
and the settings) and goes to the backup folder or the destination chosen there: any \
destination that takes files (public hosts only when backups are encrypted). As archives, \
every few runs it is a full backup and in between only the changes since the last full one \
go in. As a copy of each file (like rsync or rclone), each run sends only new and changed \
files into `Captare Mirror`, and files deleted here stay in the backup. This works even \
while scheduled backups are off.

Examples:
  captare backup --dry-run    # what would go in
  captare backup              # back up now
  captare backup --full       # a full backup now
  captare backup list
  captare backup destinations              # where backups can go
  captare config set backup.destination s3 # back up to S3 (unset: the backup folder)
  captare config set backup.mode mirror    # a copy of each file instead of archives";

const CAPTURE_HELP: &str = "Take a screenshot.

By default the capture runs your after-capture tasks (or the workflow's) exactly like the
hotkey, through the running app, and prints the saved file and/or link.

Direct mode (-o, --no-tasks, --clipboard, --upload, --format or --geometry) skips the
after-capture tasks: the image is written to -o FILE (or, with --no-tasks, --format or
--geometry, saved in the screenshots folder; --clipboard/--upload alone write no file)
and only copied or uploaded when asked. Captures that need no
selection (fullscreen, monitor, active window, --geometry, stored regions) then run
without the app; interactive ones (region, window, freehand) use the running app for
the selection only.

Without a target, opens the main window of the app.";

const UPLOAD_HELP: &str = "Upload files or standard input and print the links.

`captare upload FILE…` on its own hands the files to the running app, like the file
manager's \"Upload with Captare\" (notifications, metadata prompt, after-upload tasks).
With --print, or any of the options below, or `-` / piped input, the upload runs here
without the app and the links are printed (one per line, or JSON with --json).

Images with private metadata (GPS location, camera, dates): with the \"Ask\" setting
the command line cannot ask, so it removes it unless --keep-metadata is given (the
original file is never changed). \"Always Remove\" and \"Keep\" are honored.";

#[derive(Args, Debug, Default)]
pub struct CaptureArgs {
    #[command(subcommand)]
    pub target: Option<CaptureTarget>,
    #[command(flatten)]
    pub opts: CaptureOpts,
}

#[derive(Args, Debug, Default, Clone)]
pub struct CaptureOpts {
    /// Write the image to FILE (`-`: standard output, PNG unless --format)
    #[arg(short, long, value_name = "FILE", global = true)]
    pub output: Option<PathBuf>,
    /// Image format (default: from the file extension, else the configured one)
    #[arg(short, long, value_enum, global = true)]
    pub format: Option<FormatArg>,
    /// Wait this many seconds before capturing
    #[arg(short, long, value_name = "SECS", global = true, value_parser = parse_secs)]
    pub delay: Option<f32>,
    /// Include the mouse pointer
    #[arg(long, global = true, overrides_with = "no_cursor")]
    pub cursor: bool,
    /// Leave the mouse pointer out
    #[arg(long, global = true, overrides_with = "cursor")]
    pub no_cursor: bool,
    /// Copy the image to the clipboard
    #[arg(long, global = true)]
    pub clipboard: bool,
    /// Upload the image to the image destination and print the link
    #[arg(long, global = true)]
    pub upload: bool,
    /// Capture this rectangle (logical pixels) without selecting: X,Y,W,H
    #[arg(long, value_name = "X,Y,W,H", global = true, allow_hyphen_values = true, value_parser = parse_geometry)]
    pub geometry: Option<captare_core::Rect>,
    /// Don't run the after-capture tasks: save to the screenshots folder (or -o) and print the path
    #[arg(long, global = true)]
    pub no_tasks: bool,
}

impl CaptureOpts {
    /// Direct mode: any option that replaces the after-capture tasks.
    pub fn direct(&self) -> bool {
        self.output.is_some() || self.no_tasks || self.clipboard || self.upload || self.format.is_some() || self.geometry.is_some()
    }

    pub fn cursor(&self) -> Option<bool> {
        if self.cursor {
            Some(true)
        } else if self.no_cursor {
            Some(false)
        } else {
            None
        }
    }

    fn is_default(&self) -> bool {
        !self.direct() && self.delay.is_none() && self.cursor().is_none()
    }
}

#[derive(Subcommand, Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureTarget {
    /// Every monitor
    Fullscreen,
    /// One monitor (numbered from 0, as in `captare monitor-0`)
    Monitor {
        /// Monitor number, from 0
        index: u32,
    },
    /// The monitor under the pointer
    ActiveMonitor,
    /// The focused window
    ActiveWindow,
    /// Click a window to capture (interactive)
    Window,
    /// Select a region (interactive; non-interactive with --geometry)
    Region,
    /// Draw a freehand region (interactive)
    RegionFreehand,
    /// Select an ellipse (interactive)
    RegionEllipse,
    /// Select a region over the live screen (interactive)
    RegionTransparent,
    /// The last selected region again
    LastRegion,
    /// The custom region from the settings
    CustomRegion,
    /// The window whose title contains the text from the settings
    CustomWindow,
}

impl CaptureTarget {
    pub fn kind(self) -> captare_core::CaptureKind {
        use captare_core::CaptureKind as K;
        match self {
            CaptureTarget::Fullscreen => K::Fullscreen,
            CaptureTarget::Monitor { index } => K::Monitor(index),
            CaptureTarget::ActiveMonitor => K::ActiveMonitor,
            CaptureTarget::ActiveWindow => K::ActiveWindow,
            CaptureTarget::Window => K::WindowPick,
            CaptureTarget::Region => K::Region,
            CaptureTarget::RegionFreehand => K::RegionFreehand,
            CaptureTarget::RegionTransparent => K::RegionTransparent,
            CaptureTarget::RegionEllipse => K::RegionEllipse,
            CaptureTarget::CustomWindow => K::CustomWindow,
            CaptureTarget::LastRegion => K::LastRegion,
            CaptureTarget::CustomRegion => K::CustomRegion,
        }
    }
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatArg {
    Png,
    #[value(alias = "jpeg")]
    Jpg,
    Webp,
    Bmp,
    #[value(alias = "tif")]
    Tiff,
    Gif,
}

impl FormatArg {
    pub fn format(self) -> captare_core::config::ImageFormat {
        use captare_core::config::ImageFormat as F;
        match self {
            FormatArg::Png => F::Png,
            FormatArg::Jpg => F::Jpeg,
            FormatArg::Webp => F::Webp,
            FormatArg::Bmp => F::Bmp,
            FormatArg::Tiff => F::Tiff,
            FormatArg::Gif => F::Gif,
        }
    }
}

#[derive(Args, Debug, Default)]
pub struct UploadArgs {
    /// Files to upload (`-`: standard input)
    #[arg(value_name = "FILE")]
    pub files: Vec<PathBuf>,
    /// Upload here, without the app, and print the links
    #[arg(short, long)]
    pub print: bool,
    /// Upload to this destination (see `captare destinations list`)
    #[arg(short, long, value_name = "ID")]
    pub destination: Option<String>,
    /// Upload the input as text to the text destination (standard input when no FILE)
    #[arg(long)]
    pub text: bool,
    /// File name for data read from standard input
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,
    /// Remove private metadata from images before uploading (the default for "Ask")
    #[arg(long, overrides_with = "keep_metadata")]
    pub strip_metadata: bool,
    /// Upload images with their metadata
    #[arg(long, overrides_with = "strip_metadata")]
    pub keep_metadata: bool,
    /// Shorten the links with the configured URL shortener
    #[arg(long)]
    pub shorten: bool,
    /// Copy the link (all links, one per line) to the clipboard
    #[arg(long)]
    pub clipboard: bool,
}

impl UploadArgs {
    /// Whether this is the scripted (headless) form rather than the original hand-off.
    pub fn headless(&self, json: bool) -> bool {
        self.print
            || json
            || self.destination.is_some()
            || self.text
            || self.name.is_some()
            || self.strip_metadata
            || self.keep_metadata
            || self.shorten
            || self.clipboard
            || self.files.is_empty()
            || self.files.iter().any(|f| f.as_os_str() == "-")
    }
}

#[derive(Args, Debug)]
pub struct ShortenArgs {
    /// Links to shorten
    #[arg(required = true, value_name = "URL")]
    pub urls: Vec<String>,
    /// Use this shortener (see `captare destinations list --kind url`)
    #[arg(short, long, value_name = "ID")]
    pub destination: Option<String>,
    /// Copy the short link(s) to the clipboard
    #[arg(long)]
    pub clipboard: bool,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindArg {
    Image,
    Text,
    File,
    Url,
}

impl KindArg {
    pub fn data_kind(self) -> captare_upload::DataKind {
        use captare_upload::DataKind as D;
        match self {
            KindArg::Image => D::Image,
            KindArg::Text => D::Text,
            KindArg::File => D::File,
            KindArg::Url => D::Url,
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum DestinationsCmd {
    /// List destinations: id, name, kinds, whether set up, and the defaults
    List {
        /// Only destinations for this kind of data
        #[arg(long, value_enum)]
        kind: Option<KindArg>,
        /// Only destinations that are set up
        #[arg(long)]
        configured: bool,
    },
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKindArg {
    Image,
    Video,
    Text,
    File,
    Url,
}

#[derive(Subcommand, Debug)]
pub enum HistoryCmd {
    /// List recent entries, newest first
    List {
        /// Show at most this many entries
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: u32,
        /// Only entries of this kind
        #[arg(long, value_enum)]
        kind: Option<EntryKindArg>,
        /// Only uploads to this host
        #[arg(long)]
        host: Option<String>,
        /// Only favorites
        #[arg(long)]
        favorites: bool,
    },
    /// Find entries by file name, link or tag
    Search {
        /// Text, wildcards ("*.png", "shot_??.{png,jpg}") or a regular expression between
        /// slashes ("/^shot_[0-9]+/")
        query: String,
        /// Show at most this many entries
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: u32,
    },
    /// Show one entry
    Show {
        /// Entry number (see `captare history list`)
        id: i64,
    },
    /// Open an entry's file (or its link / folder)
    Open {
        /// Entry number (see `captare history list`)
        id: i64,
        /// Open the link in the browser instead
        #[arg(long, conflicts_with = "folder")]
        url: bool,
        /// Show the file in the file manager instead
        #[arg(long)]
        folder: bool,
    },
    /// Copy an entry's link to the clipboard (and print it)
    CopyUrl {
        /// Entry number (see `captare history list`)
        id: i64,
    },
    /// Remove one entry (the file itself is kept)
    Delete {
        /// Entry number (see `captare history list`)
        id: i64,
    },
    /// Numbers: entries by kind, host and file type, the busiest days, and the archives
    Stats,
    /// Remove every entry and thumbnail (your files are kept)
    Clear {
        /// Don't ask for confirmation
        #[arg(short, long)]
        yes: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum QrCmd {
    /// Make a QR code image
    Encode {
        /// Text to encode (`-`: standard input)
        text: String,
        /// Output file (`-`: standard output), PNG unless --format
        #[arg(short, long, value_name = "FILE")]
        output: PathBuf,
        /// Pixels per module
        #[arg(long, default_value_t = 8, value_parser = clap::value_parser!(u32).range(1..=64))]
        size: u32,
        #[arg(short, long, value_enum)]
        format: Option<FormatArg>,
    },
    /// Read QR codes in an image file (`-`: standard input)
    Decode {
        /// Image file (`-`: standard input)
        file: PathBuf,
    },
    /// Read QR codes on the screen (every monitor)
    Scan,
}

#[derive(Args, Debug, Default)]
pub struct OcrArgs {
    /// Image file (`-`: standard input)
    pub file: Option<PathBuf>,
    /// Recognize text on the whole screen
    #[arg(long, conflicts_with = "file")]
    pub screen: bool,
    /// Tesseract languages, e.g. `eng+deu` (default: from the settings)
    #[arg(long, value_name = "LANGS")]
    pub lang: Option<String>,
    /// Treat the image as a single line of text
    #[arg(long)]
    pub single_line: bool,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlgorithmArg {
    Crc32,
    Md5,
    Sha1,
    Sha256,
    Sha384,
    Sha512,
    Blake3,
}

impl AlgorithmArg {
    pub fn algorithm(self) -> captare_tools::hash::Algorithm {
        use captare_tools::hash::Algorithm as A;
        match self {
            AlgorithmArg::Crc32 => A::Crc32,
            AlgorithmArg::Md5 => A::Md5,
            AlgorithmArg::Sha1 => A::Sha1,
            AlgorithmArg::Sha256 => A::Sha256,
            AlgorithmArg::Sha384 => A::Sha384,
            AlgorithmArg::Sha512 => A::Sha512,
            AlgorithmArg::Blake3 => A::Blake3,
        }
    }
}

#[derive(Args, Debug)]
pub struct ArchiveArgs {
    #[command(subcommand)]
    pub cmd: Option<ArchiveCmd>,
    /// Only list what would be archived
    #[arg(long)]
    pub dry_run: bool,
    /// Archive files older than this many days (default: the setting, 90 unless changed)
    #[arg(long, value_name = "DAYS")]
    pub older_than: Option<u32>,
}

#[derive(Subcommand, Debug)]
pub enum ArchiveCmd {
    /// List the archives (or with --files, the files in them), as the Archive viewer shows them
    List {
        /// List the archived files instead of the archives
        #[arg(long)]
        files: bool,
        /// Only files whose name matches: text, wildcards ("*.png") or a regular expression
        /// between slashes (implies --files)
        #[arg(value_name = "SEARCH")]
        search: Option<String>,
    },
    /// Take files out of an archive (all of them unless some are named)
    Extract {
        /// The archive: its name or path as `captare archive list` shows it, or any archive
        /// file Captare made (a backup too). A file encrypted on its own (`photo.png.age`, as
        /// a backup that copies each file keeps them) is decrypted.
        archive: String,
        /// Files to take out, as `captare archive list --files` names them (default: all)
        #[arg(value_name = "FILE")]
        files: Vec<String>,
        /// Folder to put them in (default: the current folder)
        #[arg(short, long, value_name = "DIR")]
        output: Option<PathBuf>,
        /// Read the archive's password from the first line of standard input (default: the
        /// password saved in Settings → Archive)
        #[arg(long)]
        password_stdin: bool,
        /// Private key file for archives encrypted to a public key (default: the one chosen
        /// in Settings → Archive)
        #[arg(long, value_name = "FILE")]
        key: Option<PathBuf>,
    },
}

#[derive(Args, Debug)]
pub struct BackupArgs {
    #[command(subcommand)]
    pub cmd: Option<BackupCmd>,
    /// Only list what would go into the backup
    #[arg(long)]
    pub dry_run: bool,
    /// Make a full backup, even when only changes are due (copying each file: send every
    /// file again)
    #[arg(long)]
    pub full: bool,
}

#[derive(Subcommand, Debug)]
pub enum BackupCmd {
    /// List the backups in the backup folder or on the destination, oldest first (copying
    /// each file: the files sent)
    List,
    /// List the destinations backups can go to, as Settings → Backup offers them (set one
    /// with `captare config set backup.destination ID`)
    Destinations,
}
#[derive(Args, Debug)]
pub struct HashArgs {
    /// Files to hash
    #[arg(required = true, value_name = "FILE")]
    pub files: Vec<PathBuf>,
    #[arg(short, long, value_enum, default_value_t = AlgorithmArg::Sha256)]
    pub algorithm: AlgorithmArg,
    /// Compare with this checksum (exit status 1 when it differs)
    #[arg(long, value_name = "HASH")]
    pub check: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum MetadataCmd {
    /// List the private metadata an image carries
    Show {
        /// Image file
        file: PathBuf,
    },
    /// Write a copy without metadata (lossless for JPEG, PNG, WebP, HEIC, AVIF and TIFF)
    Strip {
        /// Image file
        file: PathBuf,
        /// Output file (`-`: standard output)
        #[arg(short, long, value_name = "FILE", required_unless_present = "in_place")]
        output: Option<PathBuf>,
        /// Replace the file itself
        #[arg(long, conflicts_with = "output")]
        in_place: bool,
    },
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterArg {
    Nearest,
    Bilinear,
    Bicubic,
    Lanczos,
}

#[derive(Subcommand, Debug)]
pub enum ImageCmd {
    /// Convert to another format
    Convert {
        /// Input image (`-`: standard input)
        input: PathBuf,
        /// Output file (`-`: standard output); the format comes from its extension
        #[arg(short, long, value_name = "FILE")]
        output: PathBuf,
        #[arg(short, long, value_enum)]
        format: Option<FormatArg>,
        /// JPEG quality (1-100; default from the settings)
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=100))]
        quality: Option<u8>,
    },
    /// Resize to a size or by a percentage
    Resize {
        /// Input image (`-`: standard input)
        input: PathBuf,
        /// Output file (`-`: standard output)
        #[arg(short, long, value_name = "FILE")]
        output: PathBuf,
        /// Width in pixels (the height follows unless --height is given)
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=32768))]
        width: Option<u32>,
        /// Height in pixels (the width follows unless --width is given)
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=32768))]
        height: Option<u32>,
        /// Scale by this percentage instead
        #[arg(long, value_name = "PERCENT", conflicts_with_all = ["width", "height"])]
        scale: Option<f32>,
        /// With --width and --height: fill exactly, ignoring the aspect ratio
        #[arg(long)]
        stretch: bool,
        #[arg(long, value_enum, default_value_t = FilterArg::Lanczos)]
        filter: FilterArg,
        #[arg(short, long, value_enum)]
        format: Option<FormatArg>,
    },
    /// Apply an image effects preset (see --list)
    Effects {
        /// Input image (`-`: standard input)
        #[arg(required_unless_present = "list")]
        input: Option<PathBuf>,
        /// Output file (`-`: standard output)
        #[arg(short, long, value_name = "FILE", required_unless_present = "list")]
        output: Option<PathBuf>,
        /// Preset name (default: the one in the after-capture settings)
        #[arg(short, long)]
        preset: Option<String>,
        /// List the presets
        #[arg(long)]
        list: bool,
        #[arg(short, long, value_enum)]
        format: Option<FormatArg>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ColorCmd {
    /// Pick a color on screen (through the running app) and print it
    Pick {
        /// Output template, e.g. `$hex` or `rgb($r, $g, $b)` (default: from the settings)
        #[arg(long, value_name = "TEMPLATE")]
        format: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum RecordCmd {
    /// Start recording (asks for a region unless told otherwise) and print the output file
    Start {
        /// Record an animated GIF
        #[arg(long)]
        gif: bool,
        #[command(flatten)]
        target: RecordTargetArgs,
    },
    /// Stop recording, wait for the file and print it (and its link if uploaded)
    Stop,
    /// Stop recording and discard it
    Abort,
    /// Pause the recording (Windows and macOS)
    Pause,
    /// Resume a paused recording
    Resume,
}

#[derive(Args, Debug, Default)]
#[group(multiple = false)]
pub struct RecordTargetArgs {
    /// Select a region (the default)
    #[arg(long)]
    pub region: bool,
    /// Record every monitor (macOS: the main display)
    #[arg(long)]
    pub fullscreen: bool,
    /// Record the focused window
    #[arg(long)]
    pub window: bool,
    /// Record the custom region from the settings
    #[arg(long)]
    pub custom_region: bool,
    /// Record the last selected region
    #[arg(long)]
    pub last_region: bool,
    /// Record only the sound, into an M4A file
    #[arg(long, conflicts_with = "gif")]
    pub audio: bool,
}

impl RecordTargetArgs {
    pub fn target(&self) -> crate::command::RecordTarget {
        use crate::command::RecordTarget as T;
        if self.fullscreen {
            T::Fullscreen
        } else if self.window {
            T::ActiveWindow
        } else if self.custom_region {
            T::CustomRegion
        } else if self.last_region {
            T::LastRegion
        } else if self.audio {
            T::Audio
        } else {
            T::Region
        }
    }
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenTarget {
    /// The main window
    Home,
    /// The main window (it had a Capture page)
    #[value(hide = true)]
    Capture,
    /// The main window (it had an Upload page)
    #[value(hide = true)]
    Upload,
    /// The main window (it had a Tools page)
    #[value(hide = true)]
    Tools,
    /// The History window (search, filters, list and grid views)
    History,
    Workflows,
    Tasks,
    AfterUpload,
    Destinations,
    CustomUploaders,
    Effects,
    Settings,
    About,
    /// History statistics
    Stats,
    /// The Archive viewer (files packed away by archiving)
    Archive,
    /// The Debug Log: what Captare did, and what went wrong
    DebugLog,
    /// The monitors as Captare sees them
    DisplayDiagnostics,
    /// Old name of `history`
    #[value(hide = true)]
    HistoryWindow,
    /// Old name of `history` (Image History is part of History now)
    #[value(hide = true)]
    ImageHistory,
    /// The screenshots folder in the file manager
    ScreenshotsFolder,
    /// Show or hide the Actions Toolbar
    ActionsToolbar,
}

impl OpenTarget {
    pub fn command(self) -> Command {
        use captare_core::HotkeyAction as A;
        let page = |p| Command::ShowMain { page: Some(p) };
        match self {
            OpenTarget::Home => Command::ShowMain { page: None },
            OpenTarget::Capture | OpenTarget::Upload | OpenTarget::Tools => Command::ShowMain { page: None },
            OpenTarget::History | OpenTarget::HistoryWindow | OpenTarget::ImageHistory => Command::run(A::OpenHistory),
            OpenTarget::Workflows => page(Page::Workflows),
            OpenTarget::Tasks => Command::ShowTaskSettings { page: None },
            OpenTarget::AfterUpload => Command::ShowTaskSettings { page: Some(TaskPage::AfterUpload) },
            OpenTarget::Destinations => page(Page::Destinations),
            OpenTarget::CustomUploaders => page(Page::CustomUploaders),
            OpenTarget::Effects => page(Page::Effects),
            OpenTarget::Settings => page(Page::Settings),
            OpenTarget::About => page(Page::About),
            OpenTarget::Stats => Command::ShowStats,
            OpenTarget::Archive => Command::ShowArchive,
            OpenTarget::DebugLog => Command::ShowDebugLog,
            OpenTarget::DisplayDiagnostics => Command::ShowDisplayDiagnostics,
            OpenTarget::ActionsToolbar => Command::run(A::ActionsToolbar),
            OpenTarget::ScreenshotsFolder => Command::run(A::OpenScreenshotsFolder),
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum ConfigCmd {
    /// Print the path of the settings file
    Path,
    /// Print every setting (TOML, or JSON with --json)
    Show,
    /// Print one setting, e.g. `capture.backend`
    Get {
        /// Setting name, as `section.name`
        key: String,
    },
    /// Change one setting (checked before saving), e.g. `general.play_sounds false`
    Set {
        /// Setting name, as `section.name`
        key: String,
        /// A TOML value (`true`, `5`, `"text"`, `["a", "b"]`); bare words are text
        value: String,
    },
    /// Edit the settings file in $VISUAL / $EDITOR (checked before saving)
    Edit,
    /// Check that the settings file is valid
    Check,
}

#[derive(Subcommand, Debug)]
pub enum WorkflowCmd {
    /// List workflows: name, action, shortcut, enabled
    List,
    /// Run a workflow in the app; capture workflows print their result
    Run {
        /// Workflow name (see `captare workflow list`)
        name: String,
    },
}

fn parse_secs(s: &str) -> Result<f32, String> {
    let v: f32 = s.trim().parse().map_err(|_| format!("`{s}` is not a number of seconds"))?;
    if !(0.0..=300.0).contains(&v) {
        return Err("must be between 0 and 300 seconds".into());
    }
    Ok(v)
}

/// `X,Y,W,H` (also `X Y W H` or `WxH+X+Y`) in global logical pixels.
fn parse_geometry(s: &str) -> Result<captare_core::Rect, String> {
    let bad = || format!("`{s}` is not a rectangle: use X,Y,W,H (e.g. 0,0,1920,1080)");
    let nums: Vec<i32> = if let Some((size, pos)) = s.split_once('+') {
        // WxH+X+Y (slurp / xrandr style)
        let (w, h) = size.split_once('x').ok_or_else(bad)?;
        let (x, y) = pos.split_once('+').ok_or_else(bad)?;
        [x, y, w, h].iter().map(|v| v.trim().parse().map_err(|_| bad())).collect::<Result<_, _>>()?
    } else {
        s.split([',', ' ']).filter(|p| !p.is_empty()).map(|v| v.trim().parse().map_err(|_| bad())).collect::<Result<_, _>>()?
    };
    let [x, y, w, h] = nums[..] else { return Err(bad()) };
    if w <= 0 || h <= 0 {
        return Err("width and height must be positive".into());
    }
    Ok(captare_core::Rect::new(x, y, w, h))
}

/// The full command definition (with the generated help epilogue).
pub fn command() -> clap::Command {
    Cli::command().after_help(after_help())
}

pub fn parse_from(args: impl IntoIterator<Item = impl Into<OsString> + Clone>) -> Cli {
    let m = command().get_matches_from(args);
    let mut cli = Cli::from_arg_matches(&m).unwrap_or_else(|e| e.exit());
    // Global flags typed after a single-word action land in its words.
    if let Some(Cmd::Legacy(words)) = &cli.command
        && let Ok(a) = legacy::LegacyArgs::from_words(words)
    {
        if a.help {
            let _ = command().print_help();
            std::process::exit(code::OK.into());
        }
        cli.quiet |= a.quiet;
        cli.json |= a.json;
    }
    cli
}

/// What `main` should do with a parsed command line.
#[derive(Debug, PartialEq)]
pub enum Plan {
    /// Start the app, or hand `command` to the running instance (the original behaviour).
    App { command: Option<Command>, background: bool, replace: bool },
    /// Run a scripted command in this process.
    Script,
}

/// Decide between the original app hand-off and the scripted commands.
pub fn plan(cli: &Cli) -> anyhow::Result<Plan> {
    let app = |command: Option<Command>, background: bool| Plan::App { command, background: background || cli.background, replace: cli.replace };
    let page = |p| Some(Command::ShowMain { page: Some(p) });
    Ok(match &cli.command {
        None => app(None, false),
        Some(Cmd::Legacy(words)) => {
            let mut a = legacy::LegacyArgs::from_words(words).map_err(|e| usage(e.to_string().trim().trim_start_matches("error: ").to_string()))?;
            a.workflow = a.workflow.or_else(|| cli.workflow.clone());
            let (command, background) = legacy::to_command(&a).map_err(|e| usage(e.to_string()))?;
            Plan::App { command, background: background || a.background || cli.background, replace: cli.replace || a.replace }
        }
        Some(Cmd::Capture(c)) if c.target.is_none() => {
            if !c.opts.is_default() {
                return Err(usage("choose what to capture, e.g. `captare capture fullscreen` (see `captare capture --help`)"));
            }
            app(Some(Command::ShowMain { page: None }), false)
        }
        // Only the History window, not the main window too.
        Some(Cmd::History { cmd: None }) => app(Some(Command::run(captare_core::HotkeyAction::OpenHistory)), true),
        Some(Cmd::Destinations { cmd: None }) => app(page(Page::Destinations), false),
        Some(Cmd::Ocr(o)) if o.file.is_none() && !o.screen && o.lang.is_none() && !o.single_line && !cli.json => {
            app(Some(Command::Run { action: captare_core::HotkeyAction::Ocr, workflow: cli.workflow.clone() }), true)
        }
        Some(Cmd::Upload(u)) if !u.headless(cli.json) => {
            let paths = u.files.iter().map(std::path::absolute).collect::<Result<Vec<_>, _>>()?;
            app(Some(Command::UploadPaths { paths, workflow: cli.workflow.clone() }), true)
        }
        Some(_) => Plan::Script,
    })
}

/// [`plan`], refusing a `--workflow` that doesn't exist: the app would use the default
/// tasks, and so maybe upload to a destination that wasn't meant. Files that don't exist are
/// refused too, rather than starting the app for nothing.
pub fn checked_plan(cli: &Cli) -> anyhow::Result<Plan> {
    let p = plan(cli)?;
    check_workflow(&p, run::load_config)?;
    check_files(&p)?;
    Ok(p)
}

fn check_files(p: &Plan) -> anyhow::Result<()> {
    if let Plan::App { command: Some(Command::UploadPaths { paths, .. }), .. } = p
        && let Some(gone) = paths.iter().find(|p| matches!(p.try_exists(), Ok(false)))
    {
        anyhow::bail!("{} does not exist", gone.display());
    }
    Ok(())
}

fn check_workflow(p: &Plan, config: impl FnOnce() -> anyhow::Result<captare_core::Config>) -> anyhow::Result<()> {
    if let Plan::App { command: Some(Command::Run { workflow: Some(w), .. } | Command::UploadPaths { workflow: Some(w), .. }), .. } = p {
        run::task_for(&config()?, Some(w))?;
    }
    Ok(())
}

/// Where results and messages go.
#[derive(Debug, Clone, Copy)]
pub struct Out {
    pub json: bool,
    pub quiet: bool,
}

impl Out {
    pub fn new(cli: &Cli) -> Out {
        Out { json: cli.json, quiet: cli.quiet }
    }

    /// An informational message (stderr; not with --quiet).
    pub fn info(&self, msg: impl std::fmt::Display) {
        if !self.quiet {
            eprintln!("{msg}");
        }
    }

    /// A result line (stdout).
    pub fn line(&self, s: impl std::fmt::Display) {
        write_stdout(format!("{s}\n").as_bytes());
    }

    /// A JSON result (stdout): indented on a terminal, one line otherwise.
    pub fn json(&self, v: &impl Serialize) {
        let s = if std::io::stdout().is_terminal() { serde_json::to_string_pretty(v) } else { serde_json::to_string(v) };
        self.line(s.unwrap_or_else(|_| "null".into()));
    }
}

/// A path in JSON output, as text. One that isn't valid Unicode keeps a replacement
/// character in place of the bad part: serde refuses such a path (an empty result), and
/// `json!` would stop the program.
pub fn path_text(p: &std::path::Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Write to stdout; a closed pipe (`captare … | head`) ends the program quietly.
pub fn write_stdout(bytes: &[u8]) {
    let mut out = std::io::stdout().lock();
    if let Err(e) = out.write_all(bytes).and_then(|_| out.flush()) {
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            std::process::exit(code::OK as i32);
        }
        eprintln!("captare: error: writing to standard output: {e}");
        std::process::exit(code::FAILURE as i32);
    }
}

/// Binary data for standard output; refused when it is a terminal.
pub fn write_binary_stdout(bytes: &[u8]) -> anyhow::Result<()> {
    if std::io::stdout().is_terminal() {
        return Err(usage("refusing to write image data to the terminal: redirect it to a file or a pipe, or use -o FILE"));
    }
    write_stdout(bytes);
    Ok(())
}

/// Read all of standard input (bounded); refuses an interactive terminal.
pub fn read_stdin(limit: u64) -> anyhow::Result<Vec<u8>> {
    use std::io::Read;
    if std::io::stdin().is_terminal() {
        return Err(usage("nothing on standard input (pipe data in, or give a file)"));
    }
    let mut buf = Vec::new();
    std::io::stdin().lock().take(limit + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > limit {
        anyhow::bail!("standard input is larger than {} MiB", limit >> 20);
    }
    Ok(buf)
}

/// Whether `p` means standard input/output.
pub fn is_dash(p: &std::path::Path) -> bool {
    p.as_os_str() == "-"
}

/// Write the completion script for `shell`.
pub fn completions(shell: clap_complete::Shell, out: &mut dyn Write) {
    clap_complete::generate(shell, &mut command(), "captare", out);
}

/// Write the main man page, captare(1).
pub fn man(out: &mut dyn Write) -> std::io::Result<()> {
    let mut cmd = man_command();
    cmd.build();
    man_page(cmd).render(out)?;
    out.write_all(man_extra().as_bytes())
}

fn man_page(cmd: clap::Command) -> clap_mangen::Man {
    clap_mangen::Man::new(cmd).source(format!("captare {}", env!("CARGO_PKG_VERSION"))).manual("Captare Manual")
}

/// Sections of captare(1) after the generated ones.
fn man_extra() -> String {
    format!("{}{MAN_EXTRA}", legacy::actions_man())
}

/// Write captare.1 and a page for every command and subcommand (captare-capture.1,
/// captare-history-list.1, …) to `dir`; returns the file names.
pub fn man_pages(dir: &std::path::Path) -> std::io::Result<Vec<String>> {
    fn walk(cmd: &clap::Command, dir: &std::path::Path, top: bool, names: &mut Vec<String>) -> std::io::Result<()> {
        let page = man_page(cmd.clone());
        let name = page.get_filename();
        let mut buf = Vec::new();
        page.render(&mut buf)?;
        if top {
            buf.extend_from_slice(man_extra().as_bytes());
        } else {
            buf.extend_from_slice(b".SH \"SEE ALSO\"\n.BR captare (1)\n");
        }
        std::fs::write(dir.join(&name), buf)?;
        names.push(name);
        for sub in cmd.get_subcommands().filter(|s| !s.is_hide_set()) {
            walk(sub, dir, false, names)?;
        }
        Ok(())
    }
    std::fs::create_dir_all(dir)?;
    let mut cmd = man_command().disable_help_subcommand(true);
    cmd.build();
    let mut names = Vec::new();
    walk(&cmd, dir, true, &mut names)?;
    Ok(names)
}

/// The command as the man pages show it: no help epilogue (its lists, examples and
/// exit status get sections of their own).
fn man_command() -> clap::Command {
    Cli::command()
}

/// The fixed sections of captare(1) after the actions.
const MAN_EXTRA: &str = r#".SH EXAMPLES
.TP
.B captare region
Select a region (runs your after\-capture tasks).
.TP
.B captare capture fullscreen \-o shot.png
Save the screen to a file, without the app.
.TP
.B captare capture region \-o \- | wl\-copy
Select a region and write the PNG to standard output.
.TP
.B captare upload \-\-print a.png b.zip
Upload here and print the links.
.TP
.B captare history list \-\-limit 5 \-\-json
Recent captures and uploads, as JSON.
.TP
.B captare \-\-workflow \(dqUpload to S3\(dq fullscreen
Capture with the task settings of a workflow.
.SH "EXIT STATUS"
.TP
.B 0
Success.
.TP
.B 1
Failure.
.TP
.B 2
Bad usage.
.TP
.B 3
Not running (\fBcaptare status\fR).
.TP
.B 130
Cancelled.
.SH ENVIRONMENT
.TP
.BR XDG_CONFIG_HOME ", " XDG_DATA_HOME ", " XDG_CACHE_HOME ", " XDG_RUNTIME_DIR
Where settings, history, cache and the running app's socket live (see \fBFILES\fR).
.TP
.B CAPTARE_OVERLAY
\fBlayer\-shell\fR or \fBfullscreen\fR: how the region selection covers the screen on Wayland
(chosen automatically when unset).
.TP
.B CAPTARE_CSD
\fBclient\fR draws Captare's own window title bars even when the desktop offers its own.
.TP
.BR VISUAL ", " EDITOR
The editor for \fBcaptare config edit\fR.
.TP
.B RUST_LOG
Log detail on standard error, for example \fBRUST_LOG=debug\fR.
.SH FILES
.TP
.I $XDG_CONFIG_HOME/captare/config.toml
Settings (\fBcaptare config\fR reads and changes them).
.TP
.I $XDG_CONFIG_HOME/captare/secrets.toml
API keys and passwords of upload destinations. Never shown by \fBcaptare config\fR.
.TP
.I $XDG_CONFIG_HOME/captare/uploaders/
Custom uploaders, in ShareX's .sxcu format.
.TP
.I $XDG_DATA_HOME/captare/history.sqlite3
Capture and upload history.
.TP
.I $XDG_CACHE_HOME/captare/thumbnails/
History thumbnails.
.TP
.I $XDG_RUNTIME_DIR/captare/
The running app's socket, which the commands talk to.
.TP
.I ~/Pictures/Captare/, ~/Videos/Captare/
Where screenshots and recordings are saved by default (the desktop's picture and video folders).
.SH "SEE ALSO"
Each command has its own page: \fBcaptare\-capture\fR(1), \fBcaptare\-upload\fR(1),
\fBcaptare\-history\fR(1), \fBcaptare\-config\fR(1) and so on;
\fBcaptare\-history\-list\fR(1) for a subcommand.
\fBcaptare\fR \fICOMMAND\fR \fB\-\-help\fR shows the same text in the terminal.
"#;

#[cfg(test)]
mod tests;
