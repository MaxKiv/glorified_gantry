use tracing::{debug, trace};

use crate::rt::timekeeper::{CycleTiming, TimeKeeper};

#[derive(Debug, PartialEq, Eq)]
pub enum CyclePhase {
    SendingSync,
    WaitingForTpdo,
    ReceivedTpdo,
    SentRpdo,
    SdoWindow,
    CycleEnd,
}

impl CyclePhase {
    pub fn next(&self) -> CyclePhase {
        match self {
            CyclePhase::SendingSync => Self::WaitingForTpdo,
            CyclePhase::WaitingForTpdo => Self::ReceivedTpdo,
            CyclePhase::ReceivedTpdo => Self::SentRpdo,
            CyclePhase::SentRpdo => Self::SdoWindow,
            CyclePhase::SdoWindow => Self::CycleEnd,
            CyclePhase::CycleEnd => Self::SendingSync,
        }
    }
}

pub struct CycleState {
    pub cycle: u64,
    pub phase: CyclePhase,
    pub timekeeper: TimeKeeper,
}

impl CycleState {
    pub fn new() -> Self {
        CycleState {
            cycle: 0u64,
            // A fresh state is ready to start its first SYNC cycle; using
            // SdoWindow makes the initial CycleEnd -> SendingSync transition
            // valid in start_sync_cycle().
            phase: CyclePhase::SdoWindow,
            timekeeper: TimeKeeper::new(),
        }
    }

    pub fn on_feedback_deadline_elapsed(&mut self) {
        assert!(
            self.phase == CyclePhase::WaitingForTpdo,
            "CycleState::on_feedback_deadline_elapsed, but cycle_state.phase = {:?}",
            self.phase
        );

        // TODO: what should the error behavior be when feedback is delayed?
        debug!(
            system = "RtEngine",
            "feedback deadline elapsed -> restarting cycle"
        );
        self.transition_cycle_phase(self.phase.next());
        self.transition_cycle_phase(self.phase.next());
        self.transition_cycle_phase(CyclePhase::SdoWindow);
    }

    pub fn get_cycle_timing(&mut self) -> CycleTiming {
        self.timekeeper.get_cycle_timing(self.cycle)
    }

    pub fn transition_cycle_phase(&mut self, to: CyclePhase) {
        debug!(system = "RtEngine", "transition_cycle_phase to {:?}", to);
        assert!(
            to == self.phase.next(),
            "Invalid cycle phase transition from {:?} -> {:?}",
            self.phase,
            to
        );

        self.phase = to;

        // Timekeeping
        match self.phase {
            CyclePhase::SendingSync => {
                trace!(phase = "SendingSync", "Start new cycle");
                self.timekeeper.on_sync_cycle_start();
            }
            CyclePhase::WaitingForTpdo => {
                trace!(phase = "WaitingForTpdo", "Waiting for TPDO");
                self.timekeeper.on_start_waiting_for_feedback();
            }
            CyclePhase::ReceivedTpdo => {
                trace!(phase = "ReceivedTpdo", "Feedback received");
                self.timekeeper.on_receive_feedback();
            }
            CyclePhase::SentRpdo => {
                trace!(phase = "SentRpdo", "Setpoints sent");
                self.timekeeper.on_motor_setpoints_sent();
            }
            CyclePhase::SdoWindow => {
                trace!(phase = "SdoWindow", "Start SDO window");
                self.timekeeper.on_sdo_window_start();
            }
            CyclePhase::CycleEnd => {
                self.timekeeper.on_cycle_end();
                let ct = self.get_cycle_timing();
                trace!(phase = "CycleEnd", "End SYNC Cycle - {:?}", ct);
                self.cycle += 1;
            }
        }
    }
}
