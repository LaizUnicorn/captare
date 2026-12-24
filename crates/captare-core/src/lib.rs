//! Shared types for Captare: configuration, task/workflow definitions, file naming,
//! history storage and secure filesystem helpers.
//!
//! Every other crate depends on this one, so it stays free of UI, network and
//! platform-capture code.

pub mod ai_providers;
pub mod config;
pub mod effects;
pub mod error;
pub mod fsutil;
pub mod geometry;
pub mod history;
pub mod integrity;
pub mod logs;
pub mod naming;
pub mod paths;
pub mod policy;
pub mod programs;
pub mod result_format;
pub mod search;
pub mod task;
pub mod version;

pub use config::Config;
pub use error::{Error, Result};
pub use task::{
    AfterCaptureTask, AfterUploadTask, CaptureKind, HotkeyAction, TaskSettings, Workflow,
};

/// Application identifier used for D-Bus names, desktop files and Wayland app ids.
pub const APP_ID: &str = "io.github.captare.Captare";
/// Human readable application name.
pub const APP_NAME: &str = "Captare";
/// D-Bus object path for the single-instance control interface.
pub const DBUS_PATH: &str = "/io/github/captare/Captare";
pub use geometry::{Layout, Monitor, Rect};
