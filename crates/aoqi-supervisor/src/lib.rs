//! Multi-instance memory, responsiveness, and process lifecycle supervisor
//! for the pure-Rust Aoqi Legend suite.
//!
//! Modules:
//! - [`guard`]: deterministic [`MemoryGuard`], [`RestartCircuitBreaker`], and
//!   [`HangDetector`] state machines.
//! - [`supervisor`]: [`LaunchSpec`], [`SupervisorCommand`], and [`Supervisor`]
//!   managing `RustFlash`, `H5Fallback`, and `Mock` engine backends with Win32
//!   Job Object containment (or detached process-tree supervision for H5).
//! - [`multi_instance`]: [`InstanceManager`] enforcing per-account profile
//!   directory isolation across concurrent game instances.

pub mod guard;
pub mod multi_instance;
pub mod supervisor;

pub use guard::{
    GuardAction, HangAction, HangDetector, MemoryGuard, RestartCircuitBreaker,
    HANG_SAMPLES_TO_RESTART,
};
pub use multi_instance::{InstanceError, InstanceManager};
pub use supervisor::{
    initial_snapshot, sanitize_args, LaunchSpec, Supervisor, SupervisorCommand,
};
