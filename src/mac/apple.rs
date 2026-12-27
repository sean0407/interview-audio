//! Apple's speech recognition (SpeechAnalyzer), which only has a Swift
//! interface: a small program of its own, one for each `Hearing`.

use std::sync::Arc;

use crate::{Engine, Hearing, Lang, Result};

pub struct Apple {}

/// macOS's own speech recognition, on this computer.
pub fn apple() -> Arc<Apple> {
    Arc::new(Apple {})
}

impl Engine for Apple {
    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>> {
        let _ = lang;
        todo!("W1")
    }
}
