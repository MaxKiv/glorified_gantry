pub use crate::telemetry::{BusStatistics, TrackingError};
use crate::{
    gantry::{feedback::GantryFeedback, skew::GantrySkew},
    rt::timekeeper::CycleTiming,
};

#[derive(Debug, Clone, PartialEq)]
pub struct CycleFeedback {
    cycle: CycleTiming,
    skew: GantrySkew,
    gantry: GantryFeedback,
    bus: BusStatistics,
}
impl CycleFeedback {
    pub fn new(cycle: CycleTiming, skew: GantrySkew, gantry: GantryFeedback) -> Self {
        Self::new_with_statistics(cycle, skew, gantry, BusStatistics::default())
    }

    pub fn new_with_statistics(
        cycle: CycleTiming,
        skew: GantrySkew,
        gantry: GantryFeedback,
        bus: BusStatistics,
    ) -> Self {
        Self {
            cycle,
            skew,
            gantry,
            bus,
        }
    }

    pub fn cycle(&self) -> &CycleTiming {
        &self.cycle
    }

    pub fn timing(&self) -> &CycleTiming {
        &self.cycle
    }

    pub fn skew(&self) -> &GantrySkew {
        &self.skew
    }

    pub fn gantry(&self) -> &GantryFeedback {
        &self.gantry
    }

    pub fn bus(&self) -> &BusStatistics {
        &self.bus
    }

    pub fn bus_statistics(&self) -> &BusStatistics {
        &self.bus
    }

    pub fn statistics(&self) -> &BusStatistics {
        &self.bus
    }

    pub fn bus_load_percent(&self) -> f64 {
        self.bus.bus_load_percent
    }

    /// Tracking error of the X axis master motor, if configured.
    pub fn tracking_error(&self) -> Option<TrackingError> {
        self.gantry
            .x
            .as_ref()
            .map(|axis| axis.master.tracking_error)
    }
}

impl std::fmt::Display for CycleFeedback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} skew={} {}", self.cycle, self.skew, self.bus)
    }
}
