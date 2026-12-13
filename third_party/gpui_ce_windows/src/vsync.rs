use std::{
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use gpui::FrameRequestSource;
use gpui_util::ResultExt;
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HWND, WAIT_OBJECT_0},
        Graphics::{
            Direct3D11::{ID3D11Device, ID3D11Device4},
            Dwm::{DWM_TIMING_INFO, DwmFlush, DwmGetCompositionTimingInfo},
        },
        System::{
            Performance::QueryPerformanceFrequency,
            Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects},
        },
    },
    core::Interface,
};

static QPC_TICKS_PER_SECOND: LazyLock<u64> = LazyLock::new(|| {
    let mut frequency = 0;
    // On systems that run Windows XP or later, the function will always succeed and
    // will thus never return zero.
    unsafe { QueryPerformanceFrequency(&mut frequency).unwrap() };
    frequency as u64
});

const VSYNC_INTERVAL_THRESHOLD: Duration = Duration::from_millis(1);
const DEFAULT_VSYNC_INTERVAL: Duration = Duration::from_micros(16_666); // ~60Hz

pub(crate) struct VSyncProvider {
    interval: Duration,
    f: Box<dyn Fn() -> bool>,
}

impl VSyncProvider {
    pub(crate) fn new() -> Self {
        let interval = get_dwm_interval()
            .context("Failed to get DWM interval")
            .log_err()
            .unwrap_or(DEFAULT_VSYNC_INTERVAL);
        let f = Box::new(|| unsafe { DwmFlush().is_ok() });
        Self { interval, f }
    }

    pub(crate) fn wait_for_vsync(&self) -> FrameRequestSource {
        let vsync_start = Instant::now();
        let wait_succeeded = (self.f)();
        let elapsed = vsync_start.elapsed();
        // DwmFlush and DCompositionWaitForCompositorClock returns very early
        // instead of waiting until vblank when the monitor goes to sleep or is
        // unplugged (nothing to present due to desktop occlusion). We use 1ms as
        // a threshold for the duration of the wait functions and fallback to
        // Sleep() if it returns before that. This could happen during normal
        // operation for the first call after the vsync thread becomes non-idle,
        // but it shouldn't happen often.
        if !wait_succeeded || elapsed < VSYNC_INTERVAL_THRESHOLD {
            log::trace!("VSyncProvider::wait_for_vsync() took less time than expected");
            std::thread::sleep(self.interval);
            FrameRequestSource::LocalSchedule
        } else {
            FrameRequestSource::NativeCallback
        }
    }
}

/// Wakes the `VSyncProvider` thread, which sleeps while no window wants a frame.
///
/// Upstream the thread woke on every vblank and invalidated every window, even with all windows
/// idle or closed. Now each window asks for frames through its [`FrameRequest`] (GPUI's frame
/// waker and `schedule_frame`), and the thread parks on this event in between.
pub(crate) struct FrameWake {
    /// Auto-reset event, signaled when a window asks for a frame or the thread must stop.
    event: HANDLE,
}

// SAFETY: the event handle is only used with thread-safe Win32 calls and closed on drop.
unsafe impl Send for FrameWake {}
unsafe impl Sync for FrameWake {}

impl FrameWake {
    pub(crate) fn new() -> Result<Self> {
        let event = unsafe { CreateEventW(None, false, false, None) }
            .context("Creating the frame wake event")?;
        Ok(Self { event })
    }

    /// Wakes the thread (or makes its next wait return at once).
    pub(crate) fn wake(&self) {
        unsafe { SetEvent(self.event) }.log_err();
    }

    /// Blocks until [`Self::wake`] is called or `device_removed` is signaled. Returns `true` when
    /// the device-removed event ended the wait.
    pub(crate) fn wait(&self, device_removed: Option<&DeviceRemovedEvent>) -> bool {
        self.wait_timeout(device_removed, INFINITE) == Some(true)
    }

    /// Like [`Self::wait`], with a timeout in milliseconds; `None` when it timed out.
    fn wait_timeout(&self, device_removed: Option<&DeviceRemovedEvent>, ms: u32) -> Option<bool> {
        let mut handles = vec![self.event];
        if let Some(removed) = device_removed {
            handles.push(removed.event);
        }
        let result = unsafe { WaitForMultipleObjects(&handles, false, ms) };
        if result == WAIT_OBJECT_0 {
            Some(false)
        } else if result.0 == WAIT_OBJECT_0.0 + 1 {
            Some(true)
        } else {
            None
        }
    }
}

impl Drop for FrameWake {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.event) }.log_err();
    }
}

/// One window's request for a frame, read by the `VSyncProvider` thread.
pub(crate) struct FrameRequest {
    requested: AtomicBool,
    wake: Arc<FrameWake>,
}

impl FrameRequest {
    pub(crate) fn new(wake: Arc<FrameWake>) -> Self {
        Self {
            requested: AtomicBool::new(false),
            wake,
        }
    }

    /// Asks for this window to be redrawn on the next vblank. Cheap to call repeatedly: only the
    /// first call before the thread serves the request wakes it.
    pub(crate) fn request(&self) {
        if !self.requested.swap(true, Ordering::AcqRel) {
            self.wake.wake();
        }
    }

    /// Whether a frame is wanted, without consuming the request.
    pub(crate) fn is_requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }

    /// Consumes the request; `true` when a frame was wanted.
    pub(crate) fn take(&self) -> bool {
        self.requested.swap(false, Ordering::AcqRel)
    }
}

/// An event Direct3D signals when the device is removed (driver update, GPU reset), so the parked
/// `VSyncProvider` thread still recovers the device right away, as it did when it polled the
/// device on every vblank.
pub(crate) struct DeviceRemovedEvent {
    /// Manual-reset: stays signaled until the device is replaced and this is dropped.
    event: HANDLE,
    device: ID3D11Device4,
    cookie: u32,
}

// SAFETY: the event handle and the device's registration are only used with thread-safe calls
// (D3D11 devices are free-threaded) and released on drop.
unsafe impl Send for DeviceRemovedEvent {}

impl DeviceRemovedEvent {
    /// `None` when the device can't report removal (`ID3D11Device4` missing); the thread then
    /// never parks and checks the device on every vblank, as upstream does.
    pub(crate) fn register(device: &ID3D11Device) -> Option<Self> {
        let device = device
            .cast::<ID3D11Device4>()
            .context("ID3D11Device4 is unavailable, so vsync can't park while idle")
            .log_err()?;
        let event = unsafe { CreateEventW(None, true, false, None) }
            .context("Creating the device removed event")
            .log_err()?;
        match unsafe { device.RegisterDeviceRemovedEvent(event) }
            .context("Registering the device removed event")
            .log_err()
        {
            Some(cookie) => Some(Self {
                event,
                device,
                cookie,
            }),
            None => {
                unsafe { CloseHandle(event) }.log_err();
                None
            }
        }
    }
}

impl Drop for DeviceRemovedEvent {
    fn drop(&mut self) {
        unsafe {
            self.device.UnregisterDeviceRemoved(self.cookie);
            CloseHandle(self.event).log_err();
        }
    }
}

fn get_dwm_interval() -> Result<Duration> {
    let mut timing_info = DWM_TIMING_INFO {
        cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut timing_info) }?;
    let interval = retrieve_duration(timing_info.qpcRefreshPeriod, *QPC_TICKS_PER_SECOND);
    // Check for interval values that are impossibly low. A 29 microsecond
    // interval was seen (from a qpcRefreshPeriod of 60).
    if interval < VSYNC_INTERVAL_THRESHOLD {
        Ok(retrieve_duration(
            timing_info.rateRefresh.uiDenominator as u64,
            timing_info.rateRefresh.uiNumerator as u64,
        ))
    } else {
        Ok(interval)
    }
}

#[inline]
fn retrieve_duration(counts: u64, ticks_per_second: u64) -> Duration {
    let ticks_per_microsecond = ticks_per_second / 1_000_000;
    Duration::from_micros(counts / ticks_per_microsecond)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn successful_compositor_wait_reports_native_callback() {
        let provider = VSyncProvider {
            interval: Duration::ZERO,
            f: Box::new(|| {
                std::thread::sleep(VSYNC_INTERVAL_THRESHOLD * 2);
                true
            }),
        };

        assert_eq!(
            provider.wait_for_vsync(),
            FrameRequestSource::NativeCallback
        );
    }

    #[test]
    fn failed_compositor_wait_reports_local_schedule_even_after_threshold() {
        let provider = VSyncProvider {
            interval: Duration::ZERO,
            f: Box::new(|| {
                std::thread::sleep(VSYNC_INTERVAL_THRESHOLD * 2);
                false
            }),
        };

        assert_eq!(provider.wait_for_vsync(), FrameRequestSource::LocalSchedule);
    }

    #[test]
    fn frame_request_wakes_once_until_taken() {
        let wake = Arc::new(FrameWake::new().unwrap());
        let request = FrameRequest::new(wake.clone());
        assert!(!request.is_requested());
        // Nothing asked for a frame: the wait times out.
        assert_eq!(wake.wait_timeout(None, 0), None);

        request.request();
        request.request();
        assert!(request.is_requested());
        // Both requests share one wake-up (auto-reset event).
        assert_eq!(wake.wait_timeout(None, 0), Some(false));
        assert_eq!(wake.wait_timeout(None, 0), None);

        assert!(request.take());
        assert!(!request.take());
        // A new request after the old one was served wakes again.
        request.request();
        assert_eq!(wake.wait_timeout(None, 0), Some(false));
    }

    #[test]
    fn frame_wake_wakes_a_parked_thread() {
        let wake = Arc::new(FrameWake::new().unwrap());
        let request = FrameRequest::new(wake.clone());
        let parked = std::thread::spawn({
            let wake = wake.clone();
            move || wake.wait_timeout(None, 10_000)
        });
        std::thread::sleep(Duration::from_millis(20));
        request.request();
        assert_eq!(parked.join().unwrap(), Some(false));
    }
}
