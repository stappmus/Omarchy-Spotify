//! Pure lifecycle state machines: resource-demand tracking, idle suspension,
//! local receiver idle sleep, sleep timers, and bounded reconnect budgets.

use crate::protocol::{ObservationMode, PlaybackStatus, SleepMode, SleepState};
use std::collections::VecDeque;

/// Explicit demands that keep the Rust daemon or local receiver alive.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DaemonDemands {
    pub visible_surfaces: usize,
    pub devices_view_open: bool,
    pub local_playing: bool,
    pub remote_playing: bool,
    pub local_receiver_running: bool,
    pub local_has_loaded_media: bool,
    pub pending_mutations: usize,
    pub sleep_timer_active: bool,
    pub observation_mode: ObservationMode,
    pub idle_shutdown_minutes: u32,
}

impl DaemonDemands {
    /// Whether the local audio worker should remain alive without an idle timer.
    /// Remote playback alone NEVER keeps an empty local receiver alive (M2).
    pub fn local_receiver_has_active_demand(&self) -> bool {
        if self.idle_shutdown_minutes == 0 {
            return true;
        }
        self.visible_surfaces > 0
            || self.devices_view_open
            || self.local_has_loaded_media
            || self.local_playing
    }

    /// Whether the daemon itself has an active reason to stay running.
    pub fn daemon_has_active_demand(&self) -> bool {
        if self.observation_mode == ObservationMode::AlwaysConnected {
            return true;
        }
        self.visible_surfaces > 0
            || self.devices_view_open
            || self.local_playing
            || self.remote_playing
            || self.local_receiver_running
            || self.local_has_loaded_media
            || self.pending_mutations > 0
            || self.sleep_timer_active
    }

    /// Idle grace period (in seconds) before the daemon suspends cleanly once all
    /// demands clear.
    pub fn daemon_suspend_grace_secs(&self) -> u64 {
        match self.observation_mode {
            ObservationMode::AlwaysConnected => u64::MAX,
            ObservationMode::OnDemand => 15,
            ObservationMode::Automatic => 60,
        }
    }

    /// Idle timeout (in seconds) for an empty local audio worker once UI closes.
    pub fn local_receiver_idle_secs(&self) -> Option<u64> {
        if self.idle_shutdown_minutes == 0 {
            None
        } else {
            Some(u64::from(self.idle_shutdown_minutes) * 60)
        }
    }
}

/// Pure sleep-timer state machine bound to account generation, target device,
/// and confirmed occurrence/context identity (M4).
#[derive(Clone, Debug, Default)]
pub struct SleepTimer {
    mode: SleepMode,
    account_gen: u64,
    target_device_id: String,
    ends_at_ms: i64,
    target_occurrence_id: String,
    target_context_uri: String,
}

impl SleepTimer {
    pub fn set_minutes(
        &mut self,
        minutes: u32,
        now_ms: i64,
        account_gen: u64,
        target_device_id: String,
    ) {
        let clamped = minutes.clamp(1, 720);
        self.mode = SleepMode::Minutes;
        self.account_gen = account_gen;
        self.target_device_id = target_device_id;
        self.ends_at_ms = now_ms + i64::from(clamped) * 60_000;
        self.target_occurrence_id.clear();
        self.target_context_uri.clear();
    }

    pub fn set_end_of_track(
        &mut self,
        current_occurrence_id: String,
        account_gen: u64,
        target_device_id: String,
    ) -> Result<(), &'static str> {
        if current_occurrence_id.is_empty() {
            return Err("No active track to arm end-of-track sleep timer.");
        }
        self.mode = SleepMode::Track;
        self.account_gen = account_gen;
        self.target_device_id = target_device_id;
        self.ends_at_ms = 0;
        self.target_occurrence_id = current_occurrence_id;
        self.target_context_uri.clear();
        Ok(())
    }

    pub fn set_end_of_context(
        &mut self,
        current_context_uri: String,
        current_occurrence_id: String,
        account_gen: u64,
        target_device_id: String,
    ) -> Result<(), &'static str> {
        if current_context_uri.is_empty() && current_occurrence_id.is_empty() {
            return Err("No active playlist or album context for sleep timer.");
        }
        self.mode = SleepMode::Context;
        self.account_gen = account_gen;
        self.target_device_id = target_device_id;
        self.ends_at_ms = 0;
        self.target_context_uri = current_context_uri;
        self.target_occurrence_id = current_occurrence_id;
        Ok(())
    }

    pub fn clear(&mut self) {
        self.mode = SleepMode::Off;
        self.account_gen = 0;
        self.target_device_id.clear();
        self.ends_at_ms = 0;
        self.target_occurrence_id.clear();
        self.target_context_uri.clear();
    }

    pub fn is_active(&self) -> bool {
        self.mode != SleepMode::Off
    }

    pub fn target_device_id(&self) -> Option<&str> {
        (!self.target_device_id.is_empty()).then_some(self.target_device_id.as_str())
    }

    pub fn state(&self, now_ms: i64) -> SleepState {
        let remaining_secs = if self.mode == SleepMode::Minutes {
            ((self.ends_at_ms - now_ms).max(0) / 1000) as u64
        } else {
            0
        };
        SleepState {
            mode: self.mode,
            ends_at_ms: self.ends_at_ms,
            remaining_secs,
            target_occurrence_id: self.target_occurrence_id.clone(),
        }
    }

    /// Evaluates whether the timer fires for an observation from `observed_device_id`.
    /// Returns `Some((account_gen, target_device_id))` when fired (and clears the timer).
    pub fn evaluate(
        &mut self,
        now_ms: i64,
        observed_device_id: &str,
        playback_status: PlaybackStatus,
        occurrence_id: &str,
        context_uri: &str,
        track_ended: bool,
    ) -> Option<(u64, String)> {
        if self.mode == SleepMode::Off {
            return None;
        }
        let device_matches = self.target_device_id.is_empty()
            || observed_device_id.is_empty()
            || observed_device_id == self.target_device_id;

        let fired = match self.mode {
            SleepMode::Off => false,
            SleepMode::Minutes => now_ms >= self.ends_at_ms,
            SleepMode::Track => {
                device_matches
                    && (track_ended
                        || (!self.target_occurrence_id.is_empty()
                            && !occurrence_id.is_empty()
                            && occurrence_id != self.target_occurrence_id)
                        || playback_status == PlaybackStatus::Idle)
            }
            SleepMode::Context => {
                device_matches
                    && ((!self.target_context_uri.is_empty()
                        && !context_uri.is_empty()
                        && context_uri != self.target_context_uri)
                        || playback_status == PlaybackStatus::Idle)
            }
        };
        if fired {
            let out = (self.account_gen, self.target_device_id.clone());
            self.clear();
            Some(out)
        } else {
            None
        }
    }
}

/// Bounded reconnect budget (e.g., max 5 reconnects within a 10-minute window).
#[derive(Clone, Debug)]
pub struct ReconnectBudget {
    limit: usize,
    window_ms: i64,
    attempts: VecDeque<i64>,
}

impl ReconnectBudget {
    pub fn new(limit: usize, window_ms: i64) -> Self {
        Self {
            limit,
            window_ms,
            attempts: VecDeque::new(),
        }
    }

    /// Records a reconnect attempt; returns `false` if budget is exhausted.
    pub fn try_consume(&mut self, now_ms: i64) -> bool {
        while let Some(&oldest) = self.attempts.front() {
            if now_ms.saturating_sub(oldest) > self.window_ms {
                self.attempts.pop_front();
            } else {
                break;
            }
        }
        if self.attempts.len() >= self.limit {
            return false;
        }
        self.attempts.push_back(now_ms);
        true
    }

    pub fn reset(&mut self) {
        self.attempts.clear();
    }

    pub fn count(&self) -> usize {
        self.attempts.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_mode_allows_suspension_when_demands_clear() {
        let mut d = DaemonDemands {
            observation_mode: ObservationMode::Automatic,
            idle_shutdown_minutes: 15,
            ..Default::default()
        };
        assert!(!d.daemon_has_active_demand());
        d.visible_surfaces = 1;
        assert!(d.daemon_has_active_demand());
        d.visible_surfaces = 0;
        d.sleep_timer_active = true;
        assert!(d.daemon_has_active_demand());
    }

    #[test]
    fn empty_running_local_receiver_does_not_stay_alive_for_remote_playback() {
        let d = DaemonDemands {
            visible_surfaces: 0,
            local_playing: false,
            remote_playing: true,
            local_receiver_running: true,
            local_has_loaded_media: false,
            idle_shutdown_minutes: 15,
            ..Default::default()
        };
        assert!(!d.local_receiver_has_active_demand());
        assert!(d.daemon_has_active_demand());
    }

    #[test]
    fn sleep_timer_rejects_empty_occurrence_and_ignores_other_devices() {
        let mut timer = SleepTimer::default();
        assert!(
            timer
                .set_end_of_track(String::new(), 1, "dev-a".into())
                .is_err()
        );
        timer
            .set_end_of_track("occ-1".into(), 1, "dev-a".into())
            .unwrap();
        // Unrelated device event must not trigger timer armed on dev-a.
        assert!(
            timer
                .evaluate(1000, "dev-b", PlaybackStatus::Idle, "", "", true)
                .is_none()
        );
        // Same device advancing to occ-2 fires and returns (account_gen, target_device).
        assert_eq!(
            timer.evaluate(
                2000,
                "dev-a",
                PlaybackStatus::Playing,
                "occ-2",
                "ctx",
                false
            ),
            Some((1, "dev-a".to_string()))
        );
        assert!(!timer.is_active());
    }

    #[test]
    fn reconnect_budget_bounds_rapid_restarts_and_recovers_after_window() {
        let mut budget = ReconnectBudget::new(2, 60_000);
        assert!(budget.try_consume(1_000));
        assert!(budget.try_consume(2_000));
        assert!(!budget.try_consume(3_000));
        assert!(budget.try_consume(65_000));
    }
}
