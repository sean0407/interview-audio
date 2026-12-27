//! What Windows plays, and its microphones, with WASAPI. All decisions are in
//! `listen`, which knows no Windows and is tested everywhere with a made-up
//! computer; `wasapi` only does what it is told.

#[cfg(windows)]
mod access;
#[cfg_attr(not(windows), allow(dead_code))]
mod listen;
#[cfg(windows)]
mod wasapi;

#[cfg(windows)]
pub(crate) use access::{access, ask, microphones};
#[cfg(windows)]
pub(crate) use wasapi::Windows;
