//! Captare - screenshot, screen recording, annotation and sharing.
//!
//! `captare` with no arguments starts the background service (tray icon, hotkeys).
//! `captare <action>` triggers an action in the running instance (starting it if
//! needed), so desktop-environment shortcuts can be bound to e.g. `captare region`.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

// Cargo turns on test features for the programs it builds along with tests (`--all-targets`,
// or an integration test of this crate). Such a release build would let CAPTARE_TEST_HOME
// redirect an installed Captare, and could be packaged from target/release.
#[cfg(not(test))]
const _: () = assert!(!captare_core::paths::TEST_HOME_IN_RELEASE, "captare-core has its test-home feature in a release build of the program");

#[macro_use]
mod i18n;
#[macro_use]
mod stall;
mod app;
mod archiving;
mod archiving_remote;
mod found_files;
mod history_sources;
mod backup;
mod backup_mirror;
mod browser;
mod changelog;
mod cli;
mod command;
#[cfg(windows)]
mod console;
mod crash;
mod debug_hooks;
mod deleting;
mod diagnostics;
mod headless;
mod icon;
#[cfg(target_os = "linux")]
mod icon_refresh;
mod icon_theme;
mod images;
mod integrity;
mod import;
mod media;
mod ipc;
mod opened_copies;
mod pipeline;
mod portable;
mod remote_manage;
mod render;
mod shell_integration;
mod state;
mod theme;
mod trail;
mod menu_model;
mod tray;
mod ui;
mod unsent;
mod updater;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if args.get(1).is_some_and(|a| a == cli::clipboard::HELPER) {
        harden_process();
        return match cli::clipboard::helper_main(&args[2..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(cli::code::FAILURE),
        };
    }
    if browser::asked(&args) {
        let stderr = env_logger::Builder::new().parse_filters("error").build();
        captare_core::logs::init(Box::new(stderr), log::LevelFilter::Error, captare_core::logs::Logging::peek());
        harden_process();
        return if browser::answer().is_ok() { ExitCode::SUCCESS } else { ExitCode::from(cli::code::FAILURE) };
    }
    // Before anything is printed.
    #[cfg(windows)]
    console::attach();
    let cli = cli::parse_from(args);
    if let Some(d) = &cli.data_dir {
        match std::path::absolute(d) {
            // SAFETY: nothing else runs yet that could read the environment meanwhile.
            Ok(d) => unsafe { std::env::set_var(captare_core::paths::DATA_DIR_VAR, d) },
            Err(e) => {
                eprintln!("captare: error: --data-dir: {e}");
                return ExitCode::from(cli::code::USAGE);
            }
        }
    }
    let plan = cli::checked_plan(&cli);
    let scripted = matches!(plan, Ok(cli::Plan::Script));
    // The app logs Captare's own messages at info; scripted commands keep stderr for
    // results and errors (RUST_LOG still overrides). `-q` leaves only errors on stderr, also
    // for an action handed to the running app ("handed to the running Captare" is info). The
    // log file and the Logs page keep their own level.
    let filter = if cli.quiet {
        "error"
    } else if !scripted {
        // Everything else (gpui, wgpu, D-Bus internals) only when it matters.
        "warn,captare=info,captare_capture=info,captare_upload=info,captare_tools=info,captare_image=info,zbus=error,tracing=error"
    } else {
        "error,captare=warn,captare_capture=warn,captare_upload=warn"
    };
    let stderr = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(filter)).format_timestamp_millis().build();
    let level = stderr.filter();
    captare_core::logs::init(Box::new(stderr), level, captare_core::logs::Logging::peek());
    crash::install_hook();
    harden_process();

    let result = match plan {
        Ok(cli::Plan::Script) => cli::run(&cli),
        Ok(cli::Plan::App { command, background, replace }) => run_app(command, background, replace),
        Err(e) => Err(e),
    };
    match result {
        Ok(()) => ExitCode::from(cli::code::OK),
        Err(e) => {
            let code = cli::exit_code(&e);
            // Standard error already gets it below.
            let text = match &cli.command {
                Some(cli::Cmd::Shorten(a)) => trail::without_links(format!("{e:#}"), &a.urls),
                _ => format!("{e:#}"),
            };
            log::info!("ends with code {code}: {text}");
            if code == cli::code::CANCELLED {
                if !cli.quiet {
                    eprintln!("captare: cancelled");
                }
            } else if code != cli::code::NOT_RUNNING {
                eprintln!("captare: error: {e:#}");
            }
            ExitCode::from(code)
        }
    }
}

/// The original behaviour: hand the command to the running instance, or become the
/// instance (tray, hotkeys, IPC) and run it.
fn run_app(command: Option<command::Command>, background: bool, replace: bool) -> anyhow::Result<()> {
    use std::io::IsTerminal;
    let hand_over = || -> anyhow::Result<bool> {
        if let Some(cmd) = &command {
            // Deliver to a running instance when there is one.
            let sent = ipc::send_to_running(cmd, ipc::START_TIMEOUT)?;
            if sent {
                log::info!("handed to the running Captare: {cmd}");
            } else if cli::legacy::only_for_running(cmd) {
                // Commands that only make sense for a running instance: don't start one just
                // to run them (e.g. `captare stop-recording` when Captare isn't running).
                anyhow::bail!("Captare is not running");
            }
            return Ok(sent);
        }
        if replace {
            return Ok(false);
        }
        if background {
            // `-b` (autostart) never opens the window, also not the running instance's.
            return match ipc::send_to_running(&command::Command::Status, ipc::START_TIMEOUT) {
                Ok(sent) => {
                    if sent {
                        log::info!("Captare already runs; nothing to start");
                    }
                    Ok(sent)
                }
                // An instance is there (an older version, or one not answering), unless it
                // ended just now.
                Err(e) => {
                    log::warn!("{e:#}");
                    Ok(ipc::running_pid().is_some())
                }
            };
        }
        let sent = ipc::send_to_running(&command::Command::ShowMain { page: None }, ipc::START_TIMEOUT)?;
        if sent {
            log::info!("Captare already runs; it opens its window");
        }
        Ok(sent)
    };
    if !ipc::hand_over_or_claim(hand_over, || ipc::claim(replace), ipc::START_TIMEOUT)? {
        return Ok(());
    }
    if let Some(command::Command::UploadPaths { .. }) = &command
        && std::io::stderr().is_terminal()
    {
        eprintln!("captare: uploading in the app; add --print to upload here and print the links");
    }
    #[cfg(windows)]
    console::detach();
    app::run(command, background, replace);
    Ok(())
}

/// Process-level hardening: no core dumps, since memory holds screenshots and tokens.
/// (`PR_SET_DUMPABLE=0` is deliberately not used: it makes `/proc/<pid>` root-owned,
/// which breaks xdg-desktop-portal's app identification.)
fn harden_process() {
    #[cfg(unix)]
    {
        let lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        // SAFETY: setrlimit with a valid, fully-initialized struct.
        if unsafe { libc::setrlimit(libc::RLIMIT_CORE, &lim) } != 0 {
            log::warn!("could not disable core dumps: {}", std::io::Error::last_os_error());
        }
    }
}
