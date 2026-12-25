//! Platform-independent part of the DeskBeam Windows receiver: DeskBeam Wire Protocol v2.1
//! (see `PROTOCOL.md`), config model, clipboard sync, update helpers, input mapping and audio jitter buffer.
//! Everything here is pure Rust and unit-tested on any OS.

pub mod audio_ring;
pub mod auth;
pub mod clipboard;
pub mod config;
pub mod endpoint;
pub mod frames;
pub mod icon;
pub mod keymap;
pub mod layout;
pub mod protocol;
pub mod secure;
pub mod sha256sums;
pub mod version;
