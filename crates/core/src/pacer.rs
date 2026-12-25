//! Decides when changed terminal contents may be drawn.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Highest frames per second to draw at. `None` means no limit of that kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    pub screen: Option<u32>,
    pub background: Option<u32>,
    pub battery: Option<u32>,
}

impl Default for Limits {
    fn default() -> Self {
        Self { screen: None, background: Some(10), battery: Some(60) }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct WindowState {
    /// Time between refreshes of the monitor the window is on, when known.
    pub refresh: Option<Duration>,
    pub foreground: bool,
    pub minimized: bool,
    pub on_battery: bool,
}

pub struct Pacer {
    pub limits: Limits,
    last_draw: Option<Instant>,
    was_foreground: bool,
}

impl Pacer {
    pub fn new(limits: Limits) -> Self {
        Self { limits, last_draw: None, was_foreground: true }
    }

    fn interval(&self, state: WindowState) -> Option<Duration> {
        let limit = [
            self.limits.screen,
            self.limits.background.filter(|_| !state.foreground),
            self.limits.battery.filter(|_| state.on_battery),
        ]
        .into_iter()
        .flatten()
        .min()?;
        let interval = Duration::from_secs(1) / limit.max(1);
        // Drawing only happens on a screen refresh, so allow half a refresh of slack.
        // Without it, 60 on a 240 Hz screen would often slip a refresh and give 48.
        let refresh = state.refresh.unwrap_or_default();
        (interval > refresh).then(|| interval - refresh / 2)
    }

    /// When a waiting change may be drawn: now or later, or `None` while minimised.
    pub fn next_draw(&mut self, now: Instant, state: WindowState) -> Option<Instant> {
        if state.minimized {
            self.was_foreground = false;
            return None;
        }
        let returned = state.foreground && !self.was_foreground;
        self.was_foreground = state.foreground;
        if returned {
            return Some(now);
        }
        match (self.interval(state), self.last_draw) {
            (Some(interval), Some(last)) => Some((last + interval).max(now)),
            _ => Some(now),
        }
    }

    pub fn drew(&mut self, now: Instant) {
        self.last_draw = Some(now);
    }
}

/// Whether the PC is running on battery.
pub fn on_battery() -> bool {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut status) }.is_ok() && status.ACLineStatus == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRONT: WindowState = WindowState {
        refresh: Some(Duration::from_micros(4167)),
        foreground: true,
        minimized: false,
        on_battery: false,
    };
    const BACK: WindowState = WindowState { foreground: false, ..FRONT };

    fn wait(limits: Limits, state: WindowState) -> Duration {
        let now = Instant::now();
        let mut p = Pacer::new(limits);
        p.next_draw(now, state);
        p.drew(now);
        p.next_draw(now, state).unwrap() - now
    }

    #[test]
    fn lowest_applicable_limit_wins() {
        let l = Limits { screen: Some(120), background: Some(10), battery: Some(30) };
        let near = |d: Duration, ms: f64| (d.as_secs_f64() * 1e3 - ms).abs() < 2.2;
        assert!(near(wait(l, FRONT), 8.33));
        assert!(near(wait(l, WindowState { on_battery: true, ..FRONT }), 33.3));
        assert!(near(wait(l, WindowState { on_battery: true, ..BACK }), 100.));
    }

    #[test]
    fn minimised_draws_nothing() {
        let state = WindowState { minimized: true, ..BACK };
        assert_eq!(Pacer::new(Limits::default()).next_draw(Instant::now(), state), None);
    }

    #[test]
    fn first_change_after_quiet_is_immediate() {
        let now = Instant::now();
        let mut p = Pacer::new(Limits { screen: Some(10), ..Default::default() });
        p.drew(now);
        let later = now + Duration::from_secs(1);
        assert_eq!(p.next_draw(later, FRONT), Some(later));
    }

    #[test]
    fn returning_to_foreground_is_immediate() {
        let now = Instant::now();
        let mut p = Pacer::new(Limits { screen: Some(10), ..Default::default() });
        p.next_draw(now, BACK);
        p.drew(now);
        assert!(p.next_draw(now, BACK).unwrap() > now);
        assert_eq!(p.next_draw(now, FRONT), Some(now));
    }

    #[test]
    fn limit_above_refresh_rate_has_no_effect() {
        let l = Limits { screen: Some(500), background: None, battery: None };
        assert_eq!(wait(l, FRONT), Duration::ZERO);
    }

    #[test]
    fn sixty_on_a_240_hz_screen_really_is_sixty() {
        let mut p = Pacer::new(Limits { screen: Some(60), ..Default::default() });
        let start = Instant::now();
        let mut drawn = 0;
        for refresh in 0..240u32 {
            // Refreshes never arrive at perfectly even times.
            let jitter = Duration::from_micros(u64::from(refresh * 37 % 300));
            let now = start + FRONT.refresh.unwrap() * refresh + jitter;
            if p.next_draw(now, FRONT) == Some(now) {
                p.drew(now);
                drawn += 1;
            }
        }
        assert_eq!(drawn, 60);
    }
}
