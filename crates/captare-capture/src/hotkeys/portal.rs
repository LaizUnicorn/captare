//! `org.freedesktop.portal.GlobalShortcuts` backend.

use std::sync::mpsc as std_mpsc;

use anyhow::{anyhow, Context, Result};
use ashpd::desktop::global_shortcuts::{BindShortcutsOptions, ConfigureShortcutsOptions, GlobalShortcuts, NewShortcut};
use ashpd::desktop::{CreateSessionOptions, Session};
use futures::StreamExt;

use super::{parse_bindings, Binding, Callback};

/// How long the portal may take: it can show a dialog. One nobody answers must not hold up the
/// changes after it for ever.
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(120);

enum Cmd {
    Rebind(Vec<Binding>, std_mpsc::Sender<Result<()>>),
    Configure(std_mpsc::Sender<Result<()>>),
}

pub(crate) struct PortalHotkeys {
    tx: smol::channel::Sender<Cmd>,
}

impl PortalHotkeys {
    pub fn start(bindings: Vec<Binding>, cb: Callback) -> Result<PortalHotkeys> {
        let (tx, rx) = smol::channel::unbounded::<Cmd>();
        let (ready_tx, ready_rx) = std_mpsc::channel::<Result<()>>();
        std::thread::Builder::new().name("captare-hotkeys".into()).spawn(move || {
            smol::block_on(run(bindings, cb, Commands(rx), ready_tx));
        })?;
        ready_rx
            .recv_timeout(PATIENCE)
            .map_err(|_| anyhow!("GlobalShortcuts portal did not respond"))??;
        Ok(PortalHotkeys { tx })
    }

    pub fn rebind(&self, bindings: Vec<Binding>) -> Result<()> {
        self.ask(|tx| Cmd::Rebind(bindings, tx))
    }

    /// Have the thread do something. It answers each command within [`PATIENCE`], and drops
    /// those that are left when it ends.
    fn ask(&self, cmd: impl FnOnce(std_mpsc::Sender<Result<()>>) -> Cmd) -> Result<()> {
        let (tx, rx) = std_mpsc::channel();
        let gone = "the GlobalShortcuts portal went away";
        self.tx.send_blocking(cmd(tx)).map_err(|_| anyhow!(gone))?;
        rx.recv().map_err(|_| anyhow!(gone))?
    }

    /// The portal went away (its signals ended) or didn't answer: nothing is registered any more.
    pub fn has_ended(&self) -> bool {
        self.tx.is_closed()
    }

    pub fn configure(&self) -> Result<()> {
        self.ask(Cmd::Configure)
    }
}

/// The commands for the thread. When it ends, those not begun are dropped, which answers who
/// waits for them: the channel alone keeps them for as long as something can be sent.
struct Commands(smol::channel::Receiver<Cmd>);

impl Drop for Commands {
    fn drop(&mut self) {
        self.0.close();
        while self.0.try_recv().is_ok() {}
    }
}

/// What the portal answers to `asked`, or `None` when that takes longer than `patience`.
async fn answer<T>(patience: std::time::Duration, asked: impl Future<Output = T>) -> Option<T> {
    smol::future::or(async { Some(asked.await) }, async {
        smol::Timer::after(patience).await;
        None
    })
    .await
}

async fn bind(portal: &GlobalShortcuts, bindings: &[Binding]) -> Result<Session<GlobalShortcuts>> {
    let session = portal.create_session(CreateSessionOptions::default()).await.context("GlobalShortcuts.CreateSession")?;
    // Workflows without a key are only listed for KDE's System Settings (kglobalaccel);
    // through the portal they stay out, as before.
    let with_key: Vec<Binding> = bindings.iter().filter(|b| !b.accelerator.trim().is_empty()).cloned().collect();
    let parsed = parse_bindings(&with_key);
    let triggers: Vec<Option<String>> = parsed.iter().map(|(_, a)| a.as_ref().map(|a| a.to_portal())).collect();
    let shortcuts: Vec<NewShortcut> = parsed
        .iter()
        .zip(&triggers)
        .map(|((b, _), t)| NewShortcut::new(b.id.clone(), b.label.clone()).preferred_trigger(t.as_deref()))
        .collect();
    let req = portal
        .bind_shortcuts(&session, &shortcuts, None, BindShortcutsOptions::default())
        .await
        .context("GlobalShortcuts.BindShortcuts")?;
    let bound = req.response().context("GlobalShortcuts.BindShortcuts response")?;
    log::debug!("GlobalShortcuts portal: {} of {} shortcut(s) bound", bound.shortcuts().len(), shortcuts.len());
    for s in bound.shortcuts() {
        log::debug!("bound shortcut {} -> {}", s.id(), s.trigger_description());
    }
    super::set_assigned(bound.shortcuts().iter().map(|s| (s.id().to_string(), s.trigger_description().to_string())).collect());
    Ok(session)
}

async fn run(bindings: Vec<Binding>, cb: Callback, rx: Commands, ready: std_mpsc::Sender<Result<()>>) {
    let setup = async {
        let conn = ashpd::zbus::Connection::session().await?;
        // Host (non-sandboxed) apps must register their app id so the portal can
        // associate shortcuts with our .desktop file.
        if let Ok(id) = ashpd::AppID::try_from(captare_core::APP_ID)
            && let Err(e) = ashpd::register_host_app_with_connection(conn.clone(), id).await
        {
            log::debug!("portal Registry.Register failed (older portal?): {e}");
        }
        let portal = GlobalShortcuts::with_connection(conn).await.context("GlobalShortcuts portal unavailable")?;
        let session = bind(&portal, &bindings).await?;
        let activated = portal.receive_activated().await?;
        anyhow::Ok((portal, session, activated))
    };
    let (portal, mut session, activated) = match setup.await {
        Ok(v) => {
            let _ = ready.send(Ok(()));
            v
        }
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let mut activated = Box::pin(activated);
    let mut bindings = bindings;
    loop {
        enum Ev {
            Act(Option<ashpd::desktop::global_shortcuts::Activated>),
            Cmd(Option<Cmd>),
        }
        let ev = smol::future::or(async { Ev::Act(activated.next().await) }, async { Ev::Cmd(rx.0.recv().await.ok()) }).await;
        match ev {
            Ev::Act(Some(a)) => {
                if bindings.iter().any(|b| b.id == a.shortcut_id()) {
                    let id = a.shortcut_id().to_string();
                    // GlobalShortcuts v2: lets the overlay / window take the focus.
                    let token = a.options().get("activation_token").and_then(|v| String::try_from(v.clone()).ok());
                    log::debug!("shortcut {id} activated (activation token: {})", if token.is_some() { "yes" } else { "no" });
                    if let Some(t) = token {
                        super::set_activation_token(t);
                    }
                    let cb = cb.clone();
                    // Never block the portal loop on the app's handler.
                    std::thread::spawn(move || cb(id));
                }
            }
            Ev::Act(None) => {
                log::warn!("GlobalShortcuts signal stream ended");
                return;
            }
            Ev::Cmd(Some(Cmd::Rebind(new, reply))) => {
                let bound = answer(PATIENCE, async {
                    if let Err(e) = session.close().await {
                        log::debug!("closing the old GlobalShortcuts session: {e}");
                    }
                    bind(&portal, &new).await
                })
                .await;
                match bound {
                    Some(Ok(s)) => {
                        session = s;
                        bindings = new;
                        let _ = reply.send(Ok(()));
                    }
                    Some(Err(e)) => {
                        let _ = reply.send(Err(e));
                    }
                    // Ends, so the next change starts afresh: the portal forgets the open
                    // request with this connection.
                    None => {
                        drop(rx);
                        let _ = reply.send(Err(anyhow!("GlobalShortcuts portal did not respond")));
                        return;
                    }
                }
            }
            Ev::Cmd(Some(Cmd::Configure(reply))) => {
                let r = answer(PATIENCE, portal.configure_shortcuts(&session, None, ConfigureShortcutsOptions::default())).await;
                let r = r.ok_or_else(|| anyhow!("GlobalShortcuts portal did not respond"));
                let _ = reply.send(r.and_then(|r| r.context("GlobalShortcuts.ConfigureShortcuts")));
            }
            Ev::Cmd(None) => {
                let _ = session.close().await;
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_portal_that_went_away_is_noticed() {
        let (tx, rx) = smol::channel::unbounded();
        let h = PortalHotkeys { tx };
        assert!(!h.has_ended());
        drop(rx);
        assert!(h.has_ended() && h.rebind(Vec::new()).is_err());
    }

    #[test]
    fn a_change_that_waits_when_the_portal_goes_away_is_answered() {
        let (tx, rx) = smol::channel::unbounded();
        let (h, rx) = (PortalHotkeys { tx }, Commands(rx));
        std::thread::scope(|s| {
            let change = s.spawn(|| h.rebind(Vec::new()));
            while rx.0.is_empty() {
                std::thread::yield_now();
            }
            // The thread ends without having looked at it.
            drop(rx);
            assert!(change.join().unwrap().is_err());
        });
    }

    #[test]
    fn a_portal_that_does_not_answer_is_given_up() {
        let short = std::time::Duration::from_millis(5);
        assert_eq!(smol::block_on(answer(short, std::future::pending::<()>())), None);
        assert_eq!(smol::block_on(answer(PATIENCE, async { 1 })), Some(1));
    }
}
