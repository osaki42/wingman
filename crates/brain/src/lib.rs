//! Wingman brain: talks to the model directly ([`direct`]). Pi is an optional helper.

pub mod bundle;
pub mod direct;
pub mod live;
pub mod pi;
pub mod protocol;
pub mod tools;

pub use bundle::{PiRuntime, Platform, paths_for, pi_dir_for, resolve, resolve_in};
pub use direct::{DirectBrain, DirectSpec};
pub use live::{LiveBrain, LiveOut, LiveSpec};
pub use pi::{PiSidecar, PiSpec, SidecarEvent, SidecarStatus, arguments};
pub use protocol::{LineSplitter, ModelChoice, PiEvent, TextAccumulator, parse_line};
