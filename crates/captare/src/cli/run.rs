//! Running the scripted commands, and the ones that control the running app.

use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use captare_core::{Config, HotkeyAction, TaskSettings};
use serde::Serialize;
use serde_json::{Value, json};

use super::{Cli, Cmd, ColorCmd, Exit, Out, RecordCmd, WorkflowCmd};
use crate::command::{Command, InstanceStatus, Reply, ReplyStatus};
use crate::ipc::{self, Delivery};

/// Run a scripted command (see [`super::plan`]).
pub fn run(cli: &Cli) -> anyhow::Result<()> {
    let Some(cmd) = &cli.command else { unreachable!("planned as a script") };
    let (name, t) = (name(&format!("{cmd:?}")), std::time::Instant::now());
    log::info!("command line: {name}{}{}", crate::trail::workflow(cli.workflow.as_deref()), if cli.json { ", as JSON" } else { "" });
    run_command(cli, cmd)?;
    log::info!("command line: {name} done in {} ms", crate::trail::ms(t));
    Ok(())
}

/// `Config Set` from `Config { cmd: Set { key: …`: the command without what was typed.
fn name(debug: &str) -> String {
    let word = |s: &str| s.chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>();
    let first = word(debug);
    match debug[first.len()..].strip_prefix(" { cmd: ") {
        Some(rest) => format!("{first} {}", word(rest.strip_prefix("Some(").unwrap_or(rest))),
        None => first,
    }
}

fn run_command(cli: &Cli, cmd: &Cmd) -> anyhow::Result<()> {
    let out = Out::new(cli);
    match cmd {
        Cmd::Capture(a) => super::capture::run(cli, a, out),
        Cmd::Upload(a) => super::upload::upload(cli, a, out),
        Cmd::Shorten(a) => super::upload::shorten(cli, a, out),
        Cmd::Destinations { cmd: Some(c) } => super::upload::destinations(cli, c, out),
        Cmd::History { cmd: Some(c) } => super::history::run(c, out),
        Cmd::Qr { cmd } => super::tools::qr(cmd, out),
        Cmd::Ocr(a) => super::tools::ocr(a, out),
        Cmd::Hash(a) => super::tools::hash(a, out),
        Cmd::Archive(a) => super::archive::run(a, out),
        Cmd::Backup(a) => super::backup::run(a, out),
        Cmd::Metadata { cmd } => super::tools::metadata(cmd, out),
        Cmd::Image { cmd } => super::tools::image(cmd, out),
        Cmd::Color { cmd: ColorCmd::Pick { format } } => color_pick(format.as_deref(), out),
        Cmd::Record { cmd } => record(cli, cmd, out),
        Cmd::Open { target } => {
            let r = ipc::send_starting(&target.command(), true)?;
            reply_data(r).map(|_| ())
        }
        Cmd::Quit { timeout, uninstall } => {
            let r = quit(Duration::from_secs_f32(*timeout), out);
            if *uninstall {
                crate::shell_integration::uninstall()?;
            }
            r
        }
        Cmd::Status => status(out),
        Cmd::Config { cmd } => super::config::run(cmd, out),
        Cmd::Workflow { cmd } => workflow(cmd, out),
        Cmd::Completions { shell } => {
            let mut buf = Vec::new();
            super::completions(*shell, &mut buf);
            super::write_stdout(&buf);
            Ok(())
        }
        Cmd::Man { dir: None } => {
            let mut buf = Vec::new();
            super::man(&mut buf)?;
            super::write_stdout(&buf);
            Ok(())
        }
        Cmd::Man { dir: Some(dir) } => {
            let names = super::man_pages(dir).with_context(|| format!("writing the manual pages to {}", dir.display()))?;
            if !cli.quiet {
                eprintln!("Wrote {} manual pages to {}", names.len(), dir.display());
            }
            Ok(())
        }
        Cmd::Destinations { cmd: None } | Cmd::History { cmd: None } | Cmd::Legacy(_) => {
            unreachable!("handed to the app by plan()")
        }
    }
}

/// The settings, refusing to go on with a broken file (falling back to the defaults
/// would save into the default folders and upload to the default hosts).
pub fn load_config() -> anyhow::Result<Config> {
    Config::load_strict().map_err(|e| anyhow!("{e}\n(fix the file, or check it with `captare config check`)"))
}

/// The task settings for `--workflow` (which must exist), or the defaults.
pub fn task_for(config: &Config, workflow: Option<&str>) -> anyhow::Result<TaskSettings> {
    if let Some(name) = workflow
        && !config.workflows.iter().any(|w| w.name == name)
    {
        return Err(super::usage(format!("no workflow named \"{name}\" (see `captare workflow list`)")));
    }
    Ok(config.task_for(workflow))
}

/// Tell a running instance something (no instance is started for it).
pub fn tell_running(cmd: Command) {
    match ipc::send(&cmd, false) {
        Ok(_) => {}
        Err(e) => log::debug!("could not notify the running instance: {e:#}"),
    }
}

/// The data of a reply, or the matching error.
pub fn reply_data(r: Option<Reply>) -> anyhow::Result<Value> {
    let r = r.ok_or_else(|| anyhow!("Captare did not answer"))?;
    match r.status {
        ReplyStatus::Ok => Ok(r.data),
        ReplyStatus::Cancelled => Err(Exit::Cancelled.into()),
        ReplyStatus::Error => Err(anyhow!(r.message.unwrap_or_else(|| "failed".into()))),
    }
}

/// Print a capture / recording result: the file, then the link (or JSON).
pub fn print_outcome(v: &Value, out: Out) {
    if out.json {
        return out.json(v);
    }
    if let Some(f) = v.get("file").and_then(Value::as_str) {
        out.line(f);
    }
    if let Some(u) = v.get("short_url").or(v.get("url")).and_then(Value::as_str) {
        out.line(u);
    }
}

/// A reply that may carry a partial result with an error (e.g. saved, upload failed).
pub fn finish_outcome(r: Option<Reply>, out: Out) -> anyhow::Result<()> {
    let r = r.ok_or_else(|| anyhow!("Captare did not answer"))?;
    match r.status {
        ReplyStatus::Ok => {
            print_outcome(&r.data, out);
            Ok(())
        }
        ReplyStatus::Cancelled => Err(Exit::Cancelled.into()),
        ReplyStatus::Error => {
            if !r.data.is_null() {
                print_outcome(&r.data, out);
            }
            Err(anyhow!(r.message.unwrap_or_else(|| "failed".into())))
        }
    }
}

fn quit(timeout: Duration, out: Out) -> anyhow::Result<()> {
    let pid = ipc::running_pid();
    match ipc::send(&Command::Quit, false)? {
        Delivery::NotRunning => {
            out.info("Captare is not running");
            return Ok(());
        }
        Delivery::Delivered(_) | Delivery::Closing => {}
    }
    // 0: ask it to quit and don't wait (it has had no time to end yet).
    if timeout.is_zero() {
        out.info("Captare was asked to quit");
        return Ok(());
    }
    if !ipc::wait_until_gone(timeout) {
        bail!("Captare{} is still running after {:.0} s (it may be saving a recording, or asking what to do with unsaved edits)", pid.map(|p| format!(" (pid {p})")).unwrap_or_default(), timeout.as_secs_f32());
    }
    Ok(())
}

#[derive(Serialize)]
struct StatusOut {
    running: bool,
    #[serde(flatten)]
    instance: Option<InstanceStatus>,
    /// The CLI's own version (when not running).
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    capture_backend_setting: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    quitting: Option<bool>,
    /// Starting up: it holds the instance lock but doesn't take commands yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    starting: Option<bool>,
}

fn status(out: Out) -> anyhow::Result<()> {
    let d = ipc::send(&Command::Status, true)?;
    let st: Option<InstanceStatus> = match &d {
        Delivery::Delivered(r) => Some(serde_json::from_value(reply_data(r.clone())?).context("reading the status")?),
        _ => None,
    };
    let Some(st) = st else {
        let setting = Config::load_strict().ok().map(|c| format!("{:?}", c.capture.backend).to_lowercase());
        // A Captare that isn't taking commands is either starting up or quitting.
        let busy = matches!(d, Delivery::Closing);
        let starting = busy && ipc::starting();
        let quitting = busy && !starting;
        if out.json {
            out.json(&StatusOut {
                running: false,
                instance: None,
                version: Some(env!("CARGO_PKG_VERSION").into()),
                capture_backend_setting: setting,
                quitting: quitting.then_some(true),
                starting: starting.then_some(true),
            });
        } else {
            out.line(if starting {
                "starting"
            } else if quitting {
                "quitting"
            } else {
                "not running"
            });
        }
        return Err(Exit::NotRunning.into());
    };
    if out.json {
        out.json(&StatusOut { running: true, instance: Some(st), version: None, capture_backend_setting: None, quitting: None, starting: None });
        return Ok(());
    }
    out.line(format!("running (pid {})", st.pid));
    out.line(format!("version: {}", st.version));
    out.line(format!("capture backend: {} (setting: {})", st.capture_backend.as_deref().unwrap_or("not started yet"), st.capture_backend_setting));
    out.line(format!("global shortcuts: {}", st.hotkeys.as_deref().unwrap_or("off")));
    out.line(format!("recording: {}", if st.recording { "yes" } else { "no" }));
    for (k, v) in &st.desktop {
        out.line(format!("{}: {v}", k.to_lowercase()));
    }
    Ok(())
}

fn workflow(cmd: &WorkflowCmd, out: Out) -> anyhow::Result<()> {
    match cmd {
        WorkflowCmd::List => {
            let config = load_config()?;
            if out.json {
                let v: Vec<Value> = config
                    .workflows
                    .iter()
                    .map(|w| json!({ "name": w.name, "action": w.action.id(), "label": w.action.label(), "shortcut": w.shortcut, "enabled": w.enabled, "custom_tasks": w.task.is_some() }))
                    .collect();
                out.json(&v);
            } else {
                let rows: Vec<[String; 4]> = config
                    .workflows
                    .iter()
                    .map(|w| [w.name.clone(), w.action.id(), w.shortcut.clone().unwrap_or_default(), if w.enabled { "yes".into() } else { "no".into() }])
                    .collect();
                table(&["NAME", "ACTION", "SHORTCUT", "ENABLED"], &rows, out);
            }
            Ok(())
        }
        WorkflowCmd::Run { name } => {
            let config = load_config()?;
            let w = config.workflows.iter().find(|w| &w.name == name).ok_or_else(|| super::usage(format!("no workflow named \"{name}\" (see `captare workflow list`)")))?;
            let captures = matches!(w.action, HotkeyAction::Capture(_));
            let r = ipc::send_starting(&Command::Run { action: HotkeyAction::RunWorkflow(name.clone()), workflow: None }, true)?;
            if captures { finish_outcome(r, out) } else { reply_data(r).map(|_| ()) }
        }
    }
}

fn record(cli: &Cli, cmd: &RecordCmd, out: Out) -> anyhow::Result<()> {
    match cmd {
        RecordCmd::Start { gif, target } => {
            if let Some(name) = &cli.workflow {
                task_for(&load_config()?, Some(name))?;
            }
            let r = ipc::send_starting(&Command::RecordStart { gif: *gif, target: target.target(), workflow: cli.workflow.clone() }, true)?;
            let v = reply_data(r)?;
            if out.json {
                out.json(&v);
            } else if let Some(f) = v.get("file").and_then(Value::as_str) {
                out.info("Recording; stop with `captare record stop`");
                out.line(f);
            }
            Ok(())
        }
        RecordCmd::Pause | RecordCmd::Resume => {
            let pause = matches!(cmd, RecordCmd::Pause);
            match ipc::send(&Command::RecordPause { pause: Some(pause) }, true)? {
                Delivery::Delivered(r) => {
                    let v = reply_data(r)?;
                    if out.json {
                        out.json(&v);
                    } else {
                        out.info(if v.get("paused").and_then(Value::as_bool) == Some(true) { "Paused; resume with `captare record resume`" } else { "Recording" });
                    }
                    Ok(())
                }
                Delivery::NotRunning | Delivery::Closing => bail!("Captare is not running, so nothing is being recorded"),
            }
        }
        RecordCmd::Stop | RecordCmd::Abort => {
            let abort = matches!(cmd, RecordCmd::Abort);
            match ipc::send(&Command::RecordStop { abort }, true)? {
                Delivery::Delivered(r) if abort => reply_data(r).map(|_| ()),
                Delivery::Delivered(r) => finish_outcome(r, out),
                Delivery::NotRunning | Delivery::Closing => bail!("Captare is not running, so nothing is being recorded"),
            }
        }
    }
}

fn color_pick(template: Option<&str>, out: Out) -> anyhow::Result<()> {
    let v = reply_data(ipc::send_starting(&Command::PickColor, true)?)?;
    let text = match template {
        Some(t) => {
            let rgb: Vec<u8> = v.get("rgb").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_u64().map(|n| n as u8)).collect()).unwrap_or_default();
            let [r, g, b] = rgb[..] else { bail!("unexpected color reply") };
            captare_tools::color::Color::rgb(r, g, b).format(t)
        }
        None => v.get("formatted").and_then(Value::as_str).unwrap_or_default().to_string(),
    };
    if out.json {
        let mut v = v;
        v["formatted"] = Value::String(text);
        out.json(&v);
    } else {
        out.line(text);
    }
    Ok(())
}

/// Columns `s` takes in a terminal: Chinese, Japanese and Korean characters and emoji take
/// two, combining marks and joiners none.
pub(super) fn columns(s: &str) -> usize {
    s.chars()
        .map(|c| match c as u32 {
            0x0300..=0x036F | 0x200B..=0x200F | 0x20D0..=0x20FF | 0xFE00..=0xFE0F => 0,
            0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1F64F
            | 0x1F900..=0x1F9FF
            | 0x20000..=0x3FFFD => 2,
            _ => 1,
        })
        .sum()
}

/// Print rows as left-aligned columns (the last column is not padded).
pub fn table<const N: usize>(head: &[&str; N], rows: &[[String; N]], out: Out) {
    let mut w = [0usize; N];
    for (i, h) in head.iter().enumerate() {
        w[i] = columns(h);
    }
    for r in rows {
        for (i, c) in r.iter().enumerate() {
            w[i] = w[i].max(columns(c));
        }
    }
    let fmt = |cells: Vec<&str>| {
        let mut s = String::new();
        for (i, c) in cells.iter().enumerate() {
            if i + 1 == N {
                s.push_str(c);
            } else {
                s.push_str(c);
                s.push_str(&" ".repeat(w[i] - columns(c) + 2));
            }
        }
        s.trim_end().to_string()
    };
    out.line(fmt(head.to_vec()));
    for r in rows {
        out.line(fmt(r.iter().map(String::as_str).collect()));
    }
}
