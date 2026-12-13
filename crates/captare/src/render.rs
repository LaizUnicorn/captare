//! How Captare's windows are drawn: on the graphics card (Automatic, the default) or only on
//! the processor (CPU Only). The choice is read once, before the first window opens, and
//! handed to the vendored gpui backends (see `third_party/README.md`): Direct3D's WARP
//! adapter on Windows, a software Vulkan/GL adapter (lavapipe/llvmpipe) on Linux. The same
//! renderer, shaders and pipelines run either way, so everything looks and works the same.

use std::sync::OnceLock;

use captare_core::config::RenderMode;

/// Whether this system's backend offers the choice (Windows and Linux).
pub const SUPPORTED: bool = cfg!(any(windows, target_os = "linux", target_os = "freebsd"));

/// Environment variable that overrides the saved choice for one run: `cpu` or `automatic`.
pub const OVERRIDE_ENV: &str = "CAPTARE_RENDER";

/// The mode this run uses, and whether [`OVERRIDE_ENV`] chose it.
static ACTIVE: OnceLock<(RenderMode, bool)> = OnceLock::new();

/// The mode to use: the override when it names one, else the saved choice.
fn resolve(saved: RenderMode, over: Option<&str>) -> (RenderMode, bool) {
    match over.and_then(RenderMode::from_override) {
        Some(mode) => (mode, true),
        None => (saved, false),
    }
}

/// Read the choice and tell the platform layer. Call before gpui creates the platform.
pub fn apply() {
    let over = std::env::var(OVERRIDE_ENV).ok();
    if let Some(v) = over.as_deref().filter(|v| RenderMode::from_override(v).is_none()) {
        log::warn!("{OVERRIDE_ENV}={v:?} is not \"cpu\" or \"automatic\"; using the saved choice");
    }
    let (mode, overridden) = resolve(RenderMode::peek(), over.as_deref());
    let _ = ACTIVE.set((mode, overridden));
    let cpu = mode == RenderMode::Cpu;
    if cpu {
        log::info!("rendering: CPU Only{}", if overridden { " (set by CAPTARE_RENDER)" } else { "" });
    } else if overridden {
        log::info!("rendering: Automatic (set by CAPTARE_RENDER)");
    }
    #[cfg(windows)]
    gpui_ce_windows::set_cpu_rendering(cpu);
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    gpui_ce_wgpu::set_cpu_rendering(cpu);
    #[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
    let _ = cpu;
}

/// The mode this run uses (Automatic before [`apply`]).
pub fn active() -> RenderMode {
    ACTIVE.get().map_or(RenderMode::Automatic, |a| a.0)
}

/// Whether [`OVERRIDE_ENV`] chose this run's mode (the saved choice then waits).
pub fn overridden() -> bool {
    ACTIVE.get().is_some_and(|a| a.1)
}

/// The saved choice differs from what this run uses: it applies after a restart.
pub fn restart_needed(saved: RenderMode) -> bool {
    !overridden() && saved != active()
}

/// "Graphics Card (name)" or "Processor (name)" for the window's renderer. Asked once and
/// kept: on Windows the question also looks up the driver version.
pub fn renderer_label(window: &gpui::Window) -> String {
    static SPECS: OnceLock<(bool, String)> = OnceLock::new();
    let specs = match SPECS.get() {
        Some(s) => Some(s),
        None => window.gpu_specs().map(|s| SPECS.get_or_init(|| (s.is_software_emulated, s.device_name))),
    };
    match specs {
        Some((true, name)) => trf!("Processor ({name})", name).to_string(),
        Some((false, name)) => trf!("Graphics Card ({name})", name).to_string(),
        None => crate::i18n::tr("Unknown").to_string(),
    }
}

/// Whether this copy can start itself again (a Flatpak's sandbox ends with the process
/// that started it).
pub fn can_restart() -> bool {
    !matches!(crate::updater::install_kind(), crate::updater::InstallKind::Flatpak)
}

/// Start Captare again and quit this one (asking first when edits would be lost).
pub fn restart(cx: &mut gpui::App) {
    crate::app::ask_then_restart(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_override_wins_only_when_it_names_a_mode() {
        assert_eq!(resolve(RenderMode::Automatic, None), (RenderMode::Automatic, false));
        assert_eq!(resolve(RenderMode::Cpu, None), (RenderMode::Cpu, false));
        assert_eq!(resolve(RenderMode::Automatic, Some("cpu")), (RenderMode::Cpu, true));
        assert_eq!(resolve(RenderMode::Cpu, Some("automatic")), (RenderMode::Automatic, true));
        assert_eq!(resolve(RenderMode::Cpu, Some("nonsense")), (RenderMode::Cpu, false));
        assert_eq!(resolve(RenderMode::Automatic, Some("")), (RenderMode::Automatic, false));
    }
}
