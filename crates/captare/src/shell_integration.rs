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
    Labels { upload: tr("Upload with Captare").into(), edit: tr("Edit with Captare").into(), sxcu_type: tr("ShareX custom uploader").into() }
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
            if let Err(e) = r {
                crate::pipeline::error(tr("Cannot change the Explorer integration"), &e, cx);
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
        let Ok(exe) = std::env::current_exe() else { return };
        let places = places();
        for which in [Integration::ContextMenu, Integration::SendTo, Integration::Sxcu] {
            if !shell::is_on(which, &places) {
                continue;
            }
            if shell::program(which, &places).is_some_and(|p| !p.exists())
                && let Err(e) = shell::set(which, true, &exe, &labels(), &places)
            {
                log::warn!("repairing the {which:?} integration: {e:#}");
            }
        }
    })
    .detach();
}
