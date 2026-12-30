pub mod estop;
pub mod opmode_switch;
pub mod parametrisation;

use std::time::{Duration, Instant};

use crate::{
    canopen::{
        frame::NodeId,
        nmt::{NmtCommandSpecifier, NmtState},
        sdo::manager::SdoCommand,
    },
    oms::OperationMode,
};

#[derive(Debug, Clone)]
pub enum Purpose {
    Startup,
    OpModeSwitch(OperationMode),
    Estop,
}

/// Single step in a [`Script`]
/// Performs a single Cia402 related action
#[derive(Debug, Clone)]
pub enum ScriptStep {
    Nmt {
        cmd: NmtCommandSpecifier,
        expect: NmtState,
    },
    Sdo(SdoCommand),  // one expedited write
    QuickStop,        // Cia402 Quickstop
    EnableOperation,  // Cia402 walk to OperationEnabled
    DisableOperation, // startup ends here
    Settle(Duration),
}

impl ScriptStep {
    pub fn sdo_write(node: NodeId, index: u16, sub: u8, data: &[u8], len: usize) -> ScriptStep {
        let cmd = SdoCommand::download_raw(node, index, sub, data, len);
        ScriptStep::Sdo(cmd)
    }

    pub fn timeout(&self) -> Duration {
        match self {
            ScriptStep::Sdo(_) => Duration::from_millis(1_000),
            ScriptStep::Nmt { .. } => Duration::from_millis(1_000),
            ScriptStep::QuickStop | ScriptStep::EnableOperation | ScriptStep::DisableOperation => {
                Duration::from_millis(3_000)
            }
            ScriptStep::Settle(duration) => *duration + Duration::from_millis(1_000),
        }
    }
}

/// Collection of chronologically related [`ScriptStep`]
/// A list of actions to perform sequentially
#[derive(Debug, Clone)]
pub struct Script {
    pub steps: Box<[ScriptStep]>,
    pub cursor: usize,
    pub started: Instant, // reset by enter_step() when a step is entered
    pub purpose: Purpose,
}

impl Script {
    // TODO: avoid rebuilding at runtime by allowing for const scripts
    pub fn from_vec(steps: Vec<ScriptStep>, purpose: Purpose) -> Self {
        Self {
            steps: steps.into_boxed_slice(),
            cursor: 0,
            started: Instant::now(),
            purpose,
        }
    }

    pub fn current(&self) -> Option<&ScriptStep> {
        self.steps.get(self.cursor)
    }
    pub fn is_done(&self) -> bool {
        self.cursor >= self.steps.len()
    }
}
