use libc::timespec;

use crate::{consts::RT_CONFIG, rt::engine::cycle::CyclePhase};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CycleTiming {
    cycle: u64,
    cycle_expected_ns: u64,
    cycle_actual_ns: u64,
    sync_to_sync_jitter_ns: i64,
    feedback_duration_ns: u64,
    cycle_execution_ns: u64,
    missed_periods: u64,
}

impl CycleTiming {
    pub fn cycle_number(&self) -> u64 {
        self.cycle
    }

    pub fn cycle(&self) -> u64 {
        self.cycle
    }

    pub fn expected_ns(&self) -> u64 {
        self.cycle_expected_ns
    }

    pub fn cycle_expected_ns(&self) -> u64 {
        self.cycle_expected_ns
    }

    pub fn actual_ns(&self) -> u64 {
        self.cycle_actual_ns
    }

    pub fn cycle_actual_ns(&self) -> u64 {
        self.cycle_actual_ns
    }

    pub fn jitter_ns(&self) -> i64 {
        self.sync_to_sync_jitter_ns
    }

    pub fn sync_to_sync_jitter_ns(&self) -> i64 {
        self.sync_to_sync_jitter_ns
    }

    pub fn feedback_duration_ns(&self) -> u64 {
        self.feedback_duration_ns
    }

    pub fn cycle_execution_ns(&self) -> u64 {
        self.cycle_execution_ns
    }

    pub fn execution_ns(&self) -> u64 {
        self.cycle_execution_ns
    }

    /// Number of whole timer periods the SYNC timer missed before it was
    /// serviced. A slightly late wake-up (positive jitter) is not an overrun:
    /// with an absolute periodic timer the next deadline is still on schedule.
    pub fn missed_periods(&self) -> u64 {
        self.missed_periods
    }

    pub fn is_overrun(&self) -> bool {
        self.missed_periods > 0
    }
}

impl std::fmt::Display for CycleTiming {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "cycle={} expected={}us actual={}us jitter={}us feedback={}us execution={}us missed_periods={}",
            self.cycle,
            self.cycle_expected_ns / 1_000,
            self.cycle_actual_ns / 1_000,
            self.sync_to_sync_jitter_ns / 1_000,
            self.feedback_duration_ns / 1_000,
            self.cycle_execution_ns / 1_000,
            self.missed_periods,
        )
    }
}

pub struct TimeKeeper {
    state: CyclePhase,
    start_cycle: libc::timespec,
    start_feedback: libc::timespec,
    end_feedback: libc::timespec,
    sent_motor_setpoints: libc::timespec,
    start_sdo_window: libc::timespec,
    end_cycle: libc::timespec,
    prev_start: Option<libc::timespec>,
}

impl TimeKeeper {
    pub fn new() -> Self {
        Self {
            state: CyclePhase::SendingSync,
            start_cycle: timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            sent_motor_setpoints: timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            start_feedback: timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            end_feedback: timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            start_sdo_window: timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            end_cycle: timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            prev_start: None,
        }
    }

    /// Produces timing stats from the current timekeeper stats
    pub fn get_cycle_timing(&self, cycle: u64, missed_periods: u64) -> CycleTiming {
        let execution_ns = (1_000_000_000i64
            * (self.sent_motor_setpoints.tv_sec - self.start_cycle.tv_sec)
            + (self.sent_motor_setpoints.tv_nsec - self.start_cycle.tv_nsec))
            .max(0);

        let actual_ns = if let Some(prev_start) = &self.prev_start {
            (1_000_000_000i64 * (self.start_cycle.tv_sec - prev_start.tv_sec)
                + (self.start_cycle.tv_nsec - prev_start.tv_nsec)) as u64
        } else {
            0u64
        };

        let expected_ns = RT_CONFIG.cycle_period.as_nanos() as u64;
        let jitter_ns = actual_ns as i64 - expected_ns as i64;

        let feedback_duration_ns = (1_000_000_000i64
            * (self.end_feedback.tv_sec - self.start_feedback.tv_sec)
            + (self.end_feedback.tv_nsec - self.start_feedback.tv_nsec))
            .max(0) as u64;

        let cycle_timing = CycleTiming {
            cycle,
            cycle_expected_ns: expected_ns,
            cycle_actual_ns: actual_ns,
            sync_to_sync_jitter_ns: jitter_ns,
            cycle_execution_ns: execution_ns as u64,
            feedback_duration_ns,
            missed_periods,
        };

        cycle_timing
    }

    fn time(timespec: &mut timespec) {
        if unsafe {
            libc::clock_gettime(
                libc::CLOCK_MONOTONIC,
                (timespec) as *const _ as *mut libc::timespec,
            )
        } != 0
        {
            let error = std::io::Error::last_os_error();
            tracing::error!("unable to time: {:?}", error);
        }
    }

    pub fn on_sync_cycle_start(&mut self) {
        TimeKeeper::time(&mut self.start_cycle)
    }

    pub fn on_motor_setpoints_sent(&mut self) {
        TimeKeeper::time(&mut self.sent_motor_setpoints)
    }

    pub fn on_sdo_window_start(&mut self) {
        TimeKeeper::time(&mut self.start_sdo_window)
    }

    fn time_cycle_end(&mut self) {
        TimeKeeper::time(&mut self.end_cycle);
        if self.start_cycle.tv_sec != 0 || self.start_cycle.tv_nsec != 0 {
            self.prev_start = Some(self.start_cycle);
        }
    }

    pub fn on_cycle_end(&mut self) {
        self.time_cycle_end();
    }

    pub fn on_start_waiting_for_feedback(&mut self) {
        TimeKeeper::time(&mut self.start_feedback)
    }

    pub fn on_receive_feedback(&mut self) {
        TimeKeeper::time(&mut self.end_feedback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positive_jitter_without_a_missed_tick_is_not_an_overrun() {
        let timing = CycleTiming {
            cycle: 10,
            cycle_expected_ns: 5_000_000,
            cycle_actual_ns: 5_050_000,
            sync_to_sync_jitter_ns: 50_000,
            feedback_duration_ns: 200_000,
            cycle_execution_ns: 400_000,
            missed_periods: 0,
        };
        assert!(timing.jitter_ns() > 0);
        assert!(!timing.is_overrun());
        assert_eq!(timing.missed_periods(), 0);
    }

    #[test]
    fn coalesced_timer_expirations_are_reported_as_missed_periods() {
        let timing = CycleTiming {
            cycle: 10,
            cycle_expected_ns: 5_000_000,
            cycle_actual_ns: 10_100_000,
            sync_to_sync_jitter_ns: 5_100_000,
            feedback_duration_ns: 200_000,
            cycle_execution_ns: 400_000,
            missed_periods: 1,
        };
        assert!(timing.is_overrun());
        assert_eq!(timing.missed_periods(), 1);
    }
}
