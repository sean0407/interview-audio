//! From what the devices hand over to one stream of 48 kHz mono a side, all on
//! one timeline. Nothing here knows a device or an operating system: that is in
//! `mac`, which reads the system's buffers with [`decode`] and sends them on as
//! [`Caught`].
//!
//! Times are seconds on the computer's own clock (the host clock on a Mac), the
//! same for all devices. A device's own clock may run a little fast or slow:
//! where its sound belongs is told by the time of each packet, not by how many
//! samples came before.

use std::sync::mpsc::Receiver;

use crate::Why;

#[cfg(test)]
mod tests;

pub(crate) const RATE: f64 = 48000.0;
/// 20 ms, as `Session` takes it.
pub(crate) const FRAME: usize = 960;
/// Sound of a side that hasn't come this many seconds after its time counts as
/// silence, so that the other side goes on and sentences get settled: some
/// devices hand over nothing while it is quiet.
pub(crate) const WAIT: f64 = 0.5;
/// At most this many seconds are held for a side, whatever comes in.
pub(crate) const KEEP: f64 = 10.0;

/// How the samples in a system buffer are laid out (LPCM, little-endian).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Layout {
    pub float: bool,
    /// 32 or 64 for `float`, else 16, 24 (packed) or 32.
    pub bits: u32,
    pub channels: usize,
    /// A buffer for each channel, instead of all in one.
    pub planar: bool,
}

/// `frames` samples of mono: the mean of the first two channels, as OpenIV does
/// it. None for a layout it can't read; what a buffer is short of is silence.
pub(crate) fn decode(layout: Layout, buffers: &[&[u8]], frames: usize) -> Option<Vec<f32>> {
    let _ = (layout, buffers, frames);
    todo!("W1")
}

/// What a device hands over at once.
#[derive(Clone, Debug)]
pub(crate) struct Packet {
    /// When its first sample was heard.
    pub at: f64,
    /// Samples a second, as the device calls it.
    pub rate: f64,
    pub samples: Vec<f32>,
}

/// Puts the packets of one or two sides where they belong.
pub(crate) struct Timeline {}

impl Timeline {
    /// Its first sample is at `t0`; sound from before that is left out.
    pub fn new(t0: f64, sides: usize) -> Timeline {
        let _ = (t0, sides);
        todo!("W1")
    }

    /// Never fails: a packet whose time or rate makes no sense mustn't harm
    /// what comes after it. At 48 kHz the samples stay as they are.
    pub fn push(&mut self, side: usize, packet: Packet) {
        let _ = (side, packet);
        todo!("W1")
    }

    /// What comes next is from another device, with a clock and perhaps a rate
    /// of its own. What came before stays.
    pub fn new_device(&mut self, side: usize) {
        let _ = side;
        todo!("W1")
    }

    /// Nothing more comes for this side: silence, without waiting for it.
    pub fn end(&mut self, side: usize) {
        let _ = side;
        todo!("W1")
    }

    /// The next `FRAME` samples of every side, once all of them are there or
    /// `now` is `WAIT` past them. None until then: call it until it says so.
    pub fn pull(&mut self, now: f64) -> Option<Vec<Vec<f32>>> {
        let _ = now;
        todo!("W1")
    }

    /// Samples held at the moment, all sides and what waits in filters
    /// together.
    pub fn held(&self) -> usize {
        todo!("W1")
    }

    /// Seconds of sound left out because too much was held. It is silence in
    /// what comes out; everything else stays in its place.
    pub fn lost(&self) -> f64 {
        todo!("W1")
    }
}

/// What a capture reports, by side.
#[derive(Debug)]
pub(crate) enum Caught {
    Sound(usize, Packet),
    NewDevice(usize),
    Lost(usize, Why),
}

#[derive(Debug, PartialEq)]
pub(crate) enum Out {
    /// `FRAME` samples of every side.
    Frame(Vec<Vec<f32>>),
    Lost(usize, Why),
}

/// Runs `timeline` from what comes in `from` until `ending` says so or no side
/// is left. If `from` is disconnected before that, every side that is left is
/// `Lost`. Each side is `Lost` at most once. `now` is the devices' clock.
pub(crate) fn run(timeline: Timeline, sides: usize, from: &Receiver<Caught>, now: impl Fn() -> f64, ending: impl Fn() -> bool, out: impl FnMut(Out)) {
    let _ = (timeline, sides, from, now(), ending(), out);
    todo!("W1")
}
