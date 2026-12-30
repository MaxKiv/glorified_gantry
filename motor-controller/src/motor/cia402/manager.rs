use tracing::*;

use crate::motor::{
    cia402::{flags::Cia402Flags, state::Cia402State},
    error::MotorError,
};

/// No transition can be larger
pub const MAX_TRANSITIONPATH_LEN: usize = 8;

#[derive(Debug, Clone)]
pub struct Cia402Manager {
    pub current: Cia402State,
    pub target: Cia402State,
    pub path: [Option<Cia402State>; MAX_TRANSITIONPATH_LEN],
    pub cursor: usize,
    pub path_len: usize,
    pub pending_flags: Option<Cia402Flags>,
}

impl Default for Cia402Manager {
    fn default() -> Self {
        Self::new()
    }
}

impl Cia402Manager {
    pub fn new() -> Self {
        let path = [None; MAX_TRANSITIONPATH_LEN];

        Self {
            current: Cia402State::default(),
            target: Cia402State::default(),
            path,
            cursor: 0usize,
            pending_flags: None,
            path_len: 0usize,
        }
    }

    pub fn is_completed(&self, current_state: &Cia402State) -> bool {
        *current_state == self.target
    }

    pub fn get_current_step(&self) -> Result<&Cia402State, MotorError> {
        let Some(Some(current)) = self.path.get(self.cursor) else {
            return Err(MotorError::Cia402NoTransitionStep(self.clone()));
        };

        Ok(current)
    }

    pub fn update_current_state(&mut self, new: Cia402State) {
        if new == self.current {
            return;
        }
        self.current = new;

        // Advance over any intermediate states that have been reached.
        while self.cursor < self.path_len {
            match self.path[self.cursor] {
                Some(step) if step == self.current => {
                    self.cursor += 1;
                }
                _ => break,
            }
        }

        if self.current == self.target {
            self.clear_path();
        } else if self.path_len > 0 && self.cursor >= self.path_len {
            // The stored path no longer leads to the target (e.g. the drive
            // took a different branch). Recompute from the observed state.
            let previous_target = self.target;
            self.target = previous_target;
            self.cursor = 0;
            self.path_len = 0;
            self.pending_flags = None;
            if let Err(err) = self.set_new_target(previous_target) {
                warn!(
                    system = "Cia402Manager",
                    "unable to recompute path: {err:?}"
                );
            }
        }
    }

    /// Alias kept for callers of the original prototype API.
    pub fn upate_current_state(&mut self, new: Cia402State) {
        self.update_current_state(new);
    }

    pub fn set_new_target(&mut self, target: Cia402State) -> Result<(), MotorError> {
        self.target = target;
        self.cursor = 0;
        self.path = [None; MAX_TRANSITIONPATH_LEN];
        self.path_len = 0;
        self.pending_flags = None;

        if target == self.current {
            return Ok(());
        }

        let path = self.calculate_transition_path(target)?;
        if path.len() > MAX_TRANSITIONPATH_LEN {
            return Err(MotorError::Cia402InvalidTransition(self.current, target));
        }
        for (i, state) in path.iter().enumerate() {
            self.path[i] = Some(*state);
        }
        self.path_len = path.len();
        Ok(())
    }

    /// Alias kept for callers of the original prototype API.
    pub fn new_target(&mut self, target: &Cia402State) -> Result<(), MotorError> {
        self.set_new_target(*target)
    }

    fn clear_path(&mut self) {
        self.path = [None; MAX_TRANSITIONPATH_LEN];
        self.cursor = 0;
        self.path_len = 0;
        self.pending_flags = None;
    }

    pub fn tick(&mut self) {
        trace!(
            system = "Cia402Manager",
            "tick(): current={:?} target={:?} cursor={} path_len={} path={:?}",
            self.current,
            self.target,
            self.cursor,
            self.path_len,
            self.path
        );

        if self.current == self.target {
            self.pending_flags = None;
            if self.path_len > 0 {
                self.clear_path();
            }
            return;
        }

        // If we have no planned path yet, try to plan one from the current
        // observed state. This handles e.g. NotReadyToSwitchOn -> SwitchOnDisabled
        // after the drive finishes booting, or a state change made by the drive.
        if self.path_len == 0 {
            let target = self.target;
            if let Err(err) = self.set_new_target(target) {
                trace!(system = "Cia402Manager", "no transition path yet: {err:?}");
                self.pending_flags = None;
                return;
            }
        }

        if self.cursor >= self.path_len {
            self.pending_flags = None;
            return;
        }

        let Some(step) = self.path[self.cursor] else {
            self.pending_flags = None;
            return;
        };

        match Cia402Flags::transition_flags(&self.current, &step) {
            Some(flags) => {
                if self.pending_flags != Some(flags) {
                    debug!(
                        system = "Cia402Manager",
                        "transition {:?} -> {:?} (step {} of {}) using {:?}",
                        self.current,
                        step,
                        self.cursor + 1,
                        self.path_len,
                        flags
                    );
                }
                self.pending_flags = Some(flags);
            }
            None => {
                warn!(
                    system = "Cia402Manager",
                    "no transition flags for {:?} -> {:?}", self.current, step
                );
                self.pending_flags = None;
            }
        }
    }

    /// Defines paths through the cia402 state machine from current state to target
    fn calculate_transition_path(
        &self,
        target: Cia402State,
    ) -> Result<&'static [Cia402State], MotorError> {
        use Cia402State::*;

        match (self.current, target) {
            (s, t) if s == t => Ok(&[]),
            // The device normally handles this automatically after boot-up.
            (NotReadyToSwitchOn, SwitchOnDisabled) => Ok(&[]),
            (NotReadyToSwitchOn, _) => {
                Err(MotorError::Cia402InvalidTransition(self.current, target))
            }

            (SwitchOnDisabled, ReadyToSwitchOn) => Ok(&[ReadyToSwitchOn]),
            (SwitchOnDisabled, SwitchedOn) => Ok(&[ReadyToSwitchOn, SwitchedOn]),
            (SwitchOnDisabled, OperationEnabled) => {
                Ok(&[ReadyToSwitchOn, SwitchedOn, OperationEnabled])
            }
            (SwitchOnDisabled, QuickStopActive) => Ok(&[]),

            (ReadyToSwitchOn, OperationEnabled) => Ok(&[SwitchedOn, OperationEnabled]),
            (ReadyToSwitchOn, SwitchedOn) => Ok(&[SwitchedOn]),
            (ReadyToSwitchOn, SwitchOnDisabled) => Ok(&[SwitchOnDisabled]),
            (ReadyToSwitchOn, QuickStopActive) => Ok(&[]),

            (SwitchedOn, SwitchOnDisabled) => Ok(&[ReadyToSwitchOn, SwitchOnDisabled]),
            (SwitchedOn, ReadyToSwitchOn) => Ok(&[ReadyToSwitchOn]),
            (SwitchedOn, OperationEnabled) => Ok(&[OperationEnabled]),
            (SwitchedOn, QuickStopActive) => Ok(&[]),

            (OperationEnabled, SwitchedOn) => Ok(&[SwitchedOn]),
            (OperationEnabled, ReadyToSwitchOn) => Ok(&[SwitchedOn, ReadyToSwitchOn]),
            (OperationEnabled, SwitchOnDisabled) => {
                Ok(&[SwitchedOn, ReadyToSwitchOn, SwitchOnDisabled])
            }
            (OperationEnabled, QuickStopActive) => Ok(&[QuickStopActive]),

            (QuickStopActive, OperationEnabled) => Ok(&[OperationEnabled]),
            (QuickStopActive, SwitchOnDisabled) => Ok(&[SwitchOnDisabled]),

            (Fault, SwitchOnDisabled) => Ok(&[SwitchOnDisabled]),
            (FaultReactionActive, SwitchOnDisabled) => Ok(&[SwitchOnDisabled]),
            (Fault, _) | (FaultReactionActive, _) => Ok(&[SwitchOnDisabled]),
            _ => Err(MotorError::Cia402InvalidTransition(self.current, target)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_full_enable_path() {
        let mut mgr = Cia402Manager::new();
        mgr.update_current_state(Cia402State::SwitchOnDisabled);
        mgr.set_new_target(Cia402State::OperationEnabled).unwrap();
        assert_eq!(mgr.path_len, 3);
        assert_eq!(mgr.path[0], Some(Cia402State::ReadyToSwitchOn));
        assert_eq!(mgr.path[1], Some(Cia402State::SwitchedOn));
        assert_eq!(mgr.path[2], Some(Cia402State::OperationEnabled));

        mgr.tick();
        assert_eq!(
            mgr.pending_flags,
            Some(Cia402Flags::ENABLE_VOLTAGE | Cia402Flags::DISABLE_QUICK_STOP)
        );
        mgr.update_current_state(Cia402State::ReadyToSwitchOn);
        mgr.tick();
        assert_eq!(
            mgr.pending_flags,
            Some(
                Cia402Flags::ENABLE_VOLTAGE
                    | Cia402Flags::DISABLE_QUICK_STOP
                    | Cia402Flags::SWITCH_ON
            )
        );
        mgr.update_current_state(Cia402State::SwitchedOn);
        mgr.tick();
        assert_eq!(
            mgr.pending_flags,
            Some(
                Cia402Flags::ENABLE_VOLTAGE
                    | Cia402Flags::DISABLE_QUICK_STOP
                    | Cia402Flags::SWITCH_ON
                    | Cia402Flags::ENABLE_OPERATION
            )
        );
        mgr.update_current_state(Cia402State::OperationEnabled);
        mgr.tick();
        assert_eq!(mgr.pending_flags, None);
        assert_eq!(mgr.path_len, 0);
    }
}
