//! Continuous, non-panicking business checks for simulation runs.
use crate::sim::ledger::Provenance;

#[derive(Clone, Debug)]
pub struct Violation {
    pub invariant: &'static str,
    pub at_ms: i64,
    pub context: String,
    pub kwh: f64,
}

#[derive(Default, Debug)]
pub struct InvariantLog {
    pub violations: Vec<Violation>,
}

impl InvariantLog {
    /// Preserve every observed failure. A de-duplication guard would make a
    /// minute-by-minute energy loss look like a one-off warning.
    pub fn record(&mut self, invariant: &'static str, at_ms: i64, context: String, kwh: f64) {
        self.violations.push(Violation {
            invariant,
            at_ms,
            context,
            kwh,
        });
    }

    pub fn has(&self, invariant: &str) -> bool {
        self.violations
            .iter()
            .any(|violation| violation.invariant == invariant)
    }

    pub fn count(&self, invariant: &str) -> usize {
        self.violations
            .iter()
            .filter(|violation| violation.invariant == invariant)
            .count()
    }
}

pub fn provenance_name(provenance: &Provenance) -> &'static str {
    match provenance {
        Provenance::Owner => "Owner",
        Provenance::Automation => "Automation",
        Provenance::Axle => "Axle",
    }
}
