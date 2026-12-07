//! Pinned Cancun forks and historical parent-plus-prefix replay: `fork/`.
//!
//! validation  canonical field validation and the supported mainnet interval
//! rpc         read-only metadata transport with endpoint redaction
//! metadata    block ancestry, strict transaction envelopes and receipt identities
//! headers     retained header/environment consistency for offline replay
//! execution   noninteractive native transaction drain and receipt comparison
//! plans       replay/fork plans, deterministic chains and baseline results
//! capture     versioned credential-free offline bundles

pub mod capture;
pub mod execution;
pub mod headers;
pub mod metadata;
pub mod plans;
pub mod rpc;
pub mod validation;

#[cfg(test)]
mod p3_tests;

pub use capture::{load_capture, save_capture};
pub use plans::{BaselineResult, ForkPlan, PlanError, prepare_fork, prepare_replay};
pub use validation::ForkError;
