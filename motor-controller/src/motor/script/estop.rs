use crate::motor::script::ScriptStep;

/// Steps to take for ESTOP
pub const ESTOP_STEPS: [ScriptStep; 1] = [ScriptStep::QuickStop];
