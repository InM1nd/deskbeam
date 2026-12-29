//! Platform-independent part of the DeskBeam Windows receiver: DeskBeam Wire Protocol v3
//! (see `PROTOCOL.md`), config model, clipboard sync, update helpers, input mapping and audio jitter buffer.
//! Everything here is pure Rust and unit-tested on any OS.

pub mod annexb;
pub mod audio_ring;
pub mod clipboard;
pub mod config;
pub mod cursor;
pub mod endpoint;
pub mod frames;
pub mod hotkey;
pub mod icon;
pub mod keymap;
pub mod layout;
pub mod pc;
pub mod pcm;
pub mod protocol;
pub mod secure;
pub mod sha256sums;
pub mod version;
