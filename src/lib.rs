//! Wingman Rune app: UI shell, orb, status menu and app state machine.
//!
//! The binary (`src/main.rs`) only parses host flags and hands the window factory to Rune;
//! everything else lives here so it can be unit tested.

#![forbid(unsafe_code)]

pub mod orb;
pub mod quick;
pub mod runtime;
pub mod state;
pub mod tray;
pub mod ui;
pub mod window;
