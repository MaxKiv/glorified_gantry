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

impl Cia402Manager {
    pub fn new() -> Self {
        let path = [None; MAX_TRANSITIONPATH_LEN];

        Self {
            current: Cia402State::default(),
            target,
            path,
            cursor: 0usize,
            pending_flags: None,
            path_len: 0usize,
        }
    }

    pub fn new_target(&self, target: &Cia402State) {
        assert!(
            path.len() < MAX_TRANSITIONPATH_LEN,
            "Cia402TransitionPath::new() path.len() = {} < {}",
            path.len(),
            MAX_TRANSITIONPATH_LEN
        );
    }

    pub fn is_completed(&self, current_state: &Cia402State) -> bool {
        *current_state == self.target
    }

    pub fn get_current_step(&self) -> Result<&Cia402State, MotorError> {
        let Some(current) = self.path.get(self.cursor) else {
            return Err(MotorError::Cia402NoTransitionStep(self.clone()));
        };

        Ok(current)
    }
}

impl Cia402Manager {
    pub fn upate_current_state(&mut self, new: Cia402State) {
        self.current = new;
    }

    pub fn set_new_target(&mut self, target: Cia402State) {
        if target != self.current {
            match self.calculate_transition_path(target) {
                Ok(path) => {
                    let path = Cia402Manager::new(target, path);
                    self.transition_path = Some(path);
                }
                Err(e) => {
                    error!(system = "Cia402Manager", "Invalid transition path: {:?}", e);
                    todo!("Invalid transition path: {:?}", e);
                }
            }
        }
    }

    pub fn tick(&mut self) {
        trace!(
            system = "Cia402Manager",
            "tick(): state: {:?} - path: {:?}", self.current, self.transition_path
        );
        // attempt to transition to next state on path
        if let Some(path) = &mut self.transition_path {
            // Check if done
            if path.is_completed(&self.current) {
                trace!(system = "Cia402Manager", "Cia402 TransitionPath completed",);
                self.transition_path = None;
            } else {
                match path.get_current_step() {
                    Ok(state) => {
                        debug!(
                            system = "Cia402Manager",
                            "Starting new cia402 transition step: {:?}", state
                        );
                        path.pending_flags = Cia402Flags::transition_flags(&self.current, state);
                    }
                    Err(e) => {
                        error!(
                            system = "Cia402Manager",
                            "Invalid path during path.get_current_step(): {:?}", e
                        );
                        todo!("Invalid path during path.get_current_step(): {:?}", e);
                    }
                };
            }
        }
    }

    /// Defines paths through the cia402 state machine from current state to target
    fn calculate_transition_path(&self, target: Cia402State) -> Result<&[Cia402State], MotorError> {
        use Cia402State::*;

        match (self.current, target) {
            (s, t) if s == t => Ok(&[]),
            (NotReadyToSwitchOn, SwitchOnDisabled) => Ok(&[]), // The device should handle this automagically

            (SwitchOnDisabled, ReadyToSwitchOn) => Ok(&[ReadyToSwitchOn]),
            (SwitchOnDisabled, SwitchedOn) => Ok(&[ReadyToSwitchOn, SwitchedOn]),
            (SwitchOnDisabled, OperationEnabled) => {
                Ok(&[ReadyToSwitchOn, SwitchedOn, OperationEnabled])
            }

            (ReadyToSwitchOn, OperationEnabled) => Ok(&[SwitchedOn, OperationEnabled]),
            (ReadyToSwitchOn, SwitchedOn) => Ok(&[SwitchedOn]),
            (ReadyToSwitchOn, SwitchOnDisabled) => Ok(&[SwitchOnDisabled]),

            (SwitchedOn, SwitchOnDisabled) => Ok(&[ReadyToSwitchOn, SwitchOnDisabled]),
            (SwitchedOn, ReadyToSwitchOn) => Ok(&[ReadyToSwitchOn]),
            (SwitchedOn, OperationEnabled) => Ok(&[OperationEnabled]),

            (OperationEnabled, SwitchedOn) => Ok(&[SwitchedOn]),
            (OperationEnabled, ReadyToSwitchOn) => Ok(&[SwitchedOn, ReadyToSwitchOn]),
            (OperationEnabled, SwitchOnDisabled) => {
                Ok(&[SwitchedOn, ReadyToSwitchOn, SwitchOnDisabled])
            }

            (Fault, _) => Ok(&[SwitchOnDisabled]),
            (QuickStopActive, _) => Ok(&[SwitchOnDisabled]),
            _ => Err(MotorError::Cia402InvalidTransition(self.current, target)),
        }
    }
}
