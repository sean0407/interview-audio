//! All that only macOS has. (A trial, to be undone.)

mod access;
mod apple;
mod sound;

pub(crate) use access::{access, ask, microphones};
pub use apple::{Apple, apple};
pub(crate) use sound::Mac;
