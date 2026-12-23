//! Explorer integration switches (Windows): see `captare_capture::shell`.

use std::path::PathBuf;

use captare_capture::shell::{self, Integration, Labels, Places};
use gpui::{App, AppContext};

use crate::i18n::tr;

/// Where the integration goes. A debug build with a test home writes to a scratch key
/// and folder instead, so development copies never touch the real Explorer menus.
pub fn places() -> Places {
    if cfg!(debug_assertions)
        && let Some(home) = std::env::var_os("CAPTARE_TEST_HOME").filter(|d| !d.is_empty())
    {
        return Places { classes: "Software\\CaptareTest\\Classes".into(), send_to: PathBuf::from(home).join("SendTo") };
    }
    Places::default()
}

fn labels() -> Labels {
    Labels { upload: tr("Upload with Captare").into(), edit: tr("Edit with Captare").into(), sxcu_type: tr("ShareX Custom Uploader").into() }
}

/// Remove everything this program added to Windows while it ran: the Explorer entries,
/// starting at sign-in and the notification name. Its settings and captures stay.
pub fn uninstall() -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        shell::remove_all(&std::env::current_exe()?, &places(), &crate::ui::autostart::startup())?;
        crate::browser::set(false)?;
        captare_capture::notify::unregister_app_id()?;
    }
    Ok(())
}

pub fn is_on(which: Integration) -> bool {
    shell::is_on(which, &places())
}

/// Switch `which` on or off for this program, off the UI thread.
pub fn set(which: Integration, on: bool, cx: &mut App) {
    cx.spawn(async move |cx| {
        let r = cx
            .background_spawn(async move {
                let exe = std::env::current_exe()?;
                shell::set(which, on, &exe, &labels(), &places())
            })
            .await;
        cx.update(|cx| {
            match r {
                Ok(_) => log::info!("Explorer integration {which:?} turned {}", if on { "on" } else { "off" }),
                Err(e) => crate::pipeline::error(tr("Cannot change the Explorer integration"), &e, cx),
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

/// At start: integration that is on but points at a program that is gone (Captare was
/// moved or reinstalled elsewhere) is pointed at this one. Entries that still point at
/// an existing program, even another copy, are left alone.
pub fn repair(cx: &App) {
    if !shell::supported() {
        return;
    }
    cx.background_spawn(async move {
        let exe = match std::env::current_exe() {
            Ok(e) => e,
            Err(e) => return log::warn!("the Explorer integration isn't checked, Captare can't tell where it runs: {e}"),
        };
        let places = places();
        for which in [Integration::ContextMenu, Integration::SendTo, Integration::Sxcu] {
            if !shell::is_on(which, &places) {
                continue;
            }
            if let Some(gone) = shell::program(which, &places).filter(|p| !p.exists()) {
                match shell::set(which, true, &exe, &labels(), &places) {
                    Ok(_) => log::info!("the {which:?} integration pointed at {}, which is gone; now at {}", gone.display(), exe.display()),
                    Err(e) => log::warn!("repairing the {which:?} integration: {e:#}"),
                }
            }
        }
    })
    .detach();
}
