//! # mpv-engine
//!
//! A small, safe Rust wrapper around [libmpv]'s client API and software
//! render API, built for the PlayNow media player but usable on its own.
//!
//! [libmpv]: https://mpv.io
//!
//! ## Design
//!
//! * A dedicated thread owns the `mpv_handle` and the render context (both
//!   APIs require single-threaded, serialized access; the render API also
//!   pins calls to the creating thread).
//! * The application sends [`Command`]s via [`Player`] methods and receives
//!   [`Event`]s (rendered frames, state changes, lifecycle, logs) through a
//!   callback.
//! * Video frames are rendered by mpv's software renderer directly into
//!   tightly packed BGRA buffers with opaque alpha — the exact byte layout
//!   GPUI's `RenderImage` consumes.
//!
//! ## Example
//!
//! ```no_run
//! use mpv_engine::{Event, Player, PlayerOptions};
//! use std::sync::mpsc::channel;
//!
//! let (tx, rx) = channel::<Event>();
//! let player = Player::new(
//!     PlayerOptions { audio: true, ..Default::default() },
//!     move |ev| { let _ = tx.send(ev); },
//! );
//! player.load("video.mp4");
//! // ... drain `rx` from the UI ...
//! player.shutdown();
//! ```

// All unsafe operations in this crate live inside `unsafe fn`s whose
// preconditions are documented at each call site; the player thread keeps
// every libmpv access serialized. Marking every single pointer operation
// with a redundant `unsafe {}` block would only add noise.
#![allow(unsafe_op_in_unsafe_fn)]

mod node;
mod player;
pub mod sys;

pub use player::{Event, Player, PlayerOptions, State, Track, TrackKind, VideoFrame};