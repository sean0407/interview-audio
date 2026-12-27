//! The scheduling behind `Session`: not written yet.

use std::sync::Arc;
use std::sync::mpsc::Receiver;

use crate::{Engine, Event, Input, Lang, Result};

pub(crate) struct Session {}

impl Session {
    pub(crate) fn start(_input: Input, _lang: Lang, _engine: Arc<dyn Engine>) -> Result<Session> {
        todo!("Session::start")
    }

    pub(crate) fn events(&self) -> &Receiver<Event> {
        todo!("Session::events")
    }

    pub(crate) fn set_lang(&self, _lang: Lang) {
        todo!("Session::set_lang")
    }

    pub(crate) fn stop(self) -> Vec<Event> {
        todo!("Session::stop")
    }
}
