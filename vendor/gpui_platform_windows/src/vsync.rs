use std::{
    sync::{Condvar, LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use gpui::FrameRequestSource;
use gpui_util::ResultExt;
use windows::Win32::{
    Foundation::HWND,
    Graphics::Dwm::{DWM_TIMING_INFO, DwmFlush, DwmGetCompositionTimingInfo},
    System::Performance::QueryPerformanceFrequency,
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

// ShellHero change, 2026-12-25: the vsync thread sleeps while no window wants a frame.
// Before, it made every window handle a paint message at each refresh, all the time.

/// How long frames keep coming after the last request, so steady drawing never stops and starts.
const LINGER: Duration = Duration::from_millis(100);
/// How often an idle thread still looks for a lost graphics device and for windows shown or hidden.
const IDLE_CHECK: Duration = Duration::from_millis(250);

pub(crate) static FRAME_DEMAND: FrameDemand = FrameDemand::new();

/// Whether any window wants frames. Shared by the windows and the vsync thread.
pub(crate) struct FrameDemand {
    until: Mutex<Option<Instant>>,
    wanted: Condvar,
}

impl FrameDemand {
    const fn new() -> Self {
        Self { until: Mutex::new(None), wanted: Condvar::new() }
    }

    pub(crate) fn request(&self) {
        self.request_for(LINGER);
    }

    pub(crate) fn request_for(&self, time: Duration) {
        let end = Instant::now() + time;
        let mut until = self.until.lock().unwrap_or_else(PoisonError::into_inner);
        if until.is_none_or(|t| t < end) {
            *until = Some(end);
        }
        drop(until);
        self.wanted.notify_all();
    }

    /// Returns at once while frames are wanted, else when one is or after `IDLE_CHECK`.
    pub(crate) fn wait(&self) {
        let until = self.until.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = self.wanted.wait_timeout_while(until, IDLE_CHECK, |until| {
            until.is_none_or(|t| t <= Instant::now())
        });
    }
}
// End of ShellHero change.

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

    // ShellHero change
    #[test]
    fn frame_demand_sleeps_until_asked() {
        static DEMAND: FrameDemand = FrameDemand::new();
        let timed = || {
            let start = Instant::now();
            DEMAND.wait();
            start.elapsed()
        };
        assert!(timed() >= Duration::from_millis(200), "idle: sleeps");
        DEMAND.request();
        assert!(timed() < Duration::from_millis(50), "asked: no wait");
        assert!(timed() < Duration::from_millis(50), "and stays awake for a while");
        std::thread::sleep(LINGER);
        let waker = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(50));
            DEMAND.request();
        });
        let woken = timed();
        assert!(woken >= Duration::from_millis(30) && woken < Duration::from_millis(200), "{woken:?}");
        waker.join().unwrap();
    }
    // End of ShellHero change.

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
}
