//! Fixture-backed inverter simulator.  This module is deliberately compiled
//! only for tests and the `sim` feature; it cannot affect the live poll loop.
// These are the public surface for later simulator phases. The production
// binary deliberately does not call them when merely built with `--features sim`.
#[allow(dead_code)]
pub mod clock;
#[allow(dead_code)]
pub mod device;
#[allow(dead_code)]
pub mod fixtures;
#[allow(dead_code)]
pub mod harness;
#[allow(dead_code)]
pub mod invariants;
#[allow(dead_code)]
pub mod ledger;
#[allow(dead_code)]
pub mod physics;

#[cfg(test)]
mod calibration;
