//! What the Mac plays and its microphones, with ScreenCaptureKit.

use std::sync::mpsc::SyncSender;

use crate::Result;
use crate::capture::Caught;

/// A capture that runs. Dropping it ends it within 2 seconds, with the mark
/// macOS shows for it.
pub(crate) struct Capture {}

/// What to listen to, and which side of [`Caught`] it is.
pub(crate) struct Wanted {
    pub system: Option<usize>,
    /// The microphone's ID, or None for the Mac's own choice.
    pub mic: Option<(usize, Option<String>)>,
}

/// Never waits for `to`. A side that can't be had is `Caught::Lost`, with
/// `NoPermission` or `NoDevice` if that is why; an error if none can.
pub(crate) fn listen(wanted: Wanted, to: SyncSender<Caught>) -> Result<Capture> {
    let _ = (wanted, to);
    todo!("W1")
}

/// The clock of the packets' times.
pub(crate) fn now() -> f64 {
    todo!("W1")
}
