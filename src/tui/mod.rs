//! The dashboard.
//!
//! Three parts with one job each: [`model`] holds the state and decides what
//! each event means, [`view`] draws a model, and [`runtime`] owns the
//! terminal and carries out the effects the model asks for. The first two
//! touch neither the terminal nor the network, which is what makes them
//! testable.

pub mod model;
pub mod runtime;
pub mod view;

pub use runtime::run;
