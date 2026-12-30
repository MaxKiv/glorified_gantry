use tracing::{error, trace};

use crate::{
    axis::GantryAxis,
    gantry::{
        cfg::GantryCfg, feedback::GantryFeedback, setpoint::GantrySetpoint, skew::GantrySkew,
    },
    motor::ctx::TickCtx,
};

pub mod cfg;
pub mod feedback;
pub mod setpoint;
pub mod skew;

pub struct Gantry {
    x: Option<GantryAxis>,
    y: Option<GantryAxis>,
    z: Option<GantryAxis>,
}

impl Gantry {
    pub fn with_cfg(gantry_cfg: GantryCfg) -> Self {
        // Start all axi
        let x = gantry_cfg.x.map(|c| GantryAxis::start_parametrised(c));
        let y = gantry_cfg.y.map(|c| GantryAxis::start_parametrised(c));
        let z = gantry_cfg.z.map(|c| GantryAxis::start_parametrised(c));

        Gantry { x, y, z }
    }

    /// Get a shared ref to all axi in this gantry
    pub fn get_axi_ref(&self) -> impl Iterator<Item = &GantryAxis> {
        [self.x.as_ref(), self.y.as_ref(), self.z.as_ref()]
            .into_iter()
            .flatten()
    }

    /// Get a mut ref to all axi in this gantry
    pub fn get_axi_mut(&mut self) -> impl Iterator<Item = &mut GantryAxis> {
        [self.x.as_mut(), self.y.as_mut(), self.z.as_mut()]
            .into_iter()
            .flatten()
    }

    /// Get axi skew
    pub fn get_axi_skew(&mut self) -> GantrySkew {
        GantrySkew {
            x: {
                if let Some(ref x) = self.x {
                    x.skew()
                } else {
                    None
                }
            },
            y: {
                if let Some(ref y) = self.y {
                    y.skew()
                } else {
                    None
                }
            },
            z: {
                if let Some(ref z) = self.z {
                    z.skew()
                } else {
                    None
                }
            },
        }
    }

    /// Performs an Emergency Stop of the gantry
    pub fn do_e_stop(&mut self) {
        error!(system = "Gantry", "ESTOP TRIGGERED",);

        for axis in self.get_axi_mut() {
            axis.do_e_stop();
        }
    }

    /// Clear the emergency-stop latch on every motor.
    pub fn reset_estop(&mut self) {
        for axis in self.get_axi_mut() {
            axis.reset_estop();
        }
    }

    pub fn is_estopped(&self) -> bool {
        self.get_axi_ref().any(|axis| axis.is_estopped())
    }

    pub fn tick(&mut self, ctx: &mut TickCtx) {
        trace!(system = "Gantry", "tick()",);
        for axis in self.get_axi_mut() {
            axis.tick(ctx);
        }
    }

    pub fn on_cycle_start(&mut self) {
        for axis in self.get_axi_mut() {
            axis.on_cycle_start();
        }
    }

    pub fn all_cycle_tpdo_received(&self) -> bool {
        for axis in self.get_axi_ref() {
            if !axis.all_cycle_tpdo_received() {
                return false;
            }
        }

        true
    }

    /// Push a newly received setpoint to each of the gantry axis
    pub fn new_gantry_setpoint(&mut self, setpoint: GantrySetpoint) {
        if let Some(axis) = &mut self.x
            && let Some(setpoint) = setpoint.x
        {
            axis.new_axis_setpoint(setpoint)
        }

        if let Some(axis) = &mut self.y
            && let Some(setpoint) = setpoint.y
        {
            axis.new_axis_setpoint(setpoint)
        }

        if let Some(axis) = &mut self.z
            && let Some(setpoint) = setpoint.z
        {
            axis.new_axis_setpoint(setpoint)
        }
    }

    pub fn all_motors_operational(&self) -> bool {
        self.get_axi_ref().all(|a| a.all_motors_operational())
    }

    pub fn all_motors_home_complete(&self) -> bool {
        self.get_axi_ref().all(|a| a.all_motors_home_complete())
    }

    pub fn all_motors_profile_position_complete(&self) -> bool {
        self.get_axi_ref()
            .all(|a| a.all_motors_profile_position_complete())
    }

    pub fn all_motors_setpoint_complete(&self) -> bool {
        self.get_axi_ref().all(|a| a.all_motors_setpoint_complete())
    }

    pub fn all_motors_in_cyclic_mode(&self) -> bool {
        self.get_axi_ref().all(|a| a.all_motors_in_cyclic_mode())
    }

    pub fn all_motors_in_active_opmode(&self) -> bool {
        self.get_axi_ref().all(|a| a.all_motors_in_active_opmode())
    }

    pub fn all_motors_deenergised(&self) -> bool {
        self.get_axi_ref().all(|a| a.all_motors_deenergised())
    }

    pub fn all_motors_velocity_complete(&self) -> bool {
        self.get_axi_ref().all(|a| a.all_motors_velocity_complete())
    }

    pub fn all_motors_torque_complete(&self) -> bool {
        self.get_axi_ref().all(|a| a.all_motors_torque_complete())
    }

    pub fn get_gantry_feedback(&self) -> GantryFeedback {
        GantryFeedback {
            x: self.x.as_ref().map(|axis| axis.get_axis_feedback()),
            y: self.y.as_ref().map(|axis| axis.get_axis_feedback()),
            z: self.z.as_ref().map(|axis| axis.get_axis_feedback()),
        }
    }
}
