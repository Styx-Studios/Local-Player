//! The sound output of the tests: there is none (`output.rs`, which has the real one, is not compiled there).

use std::sync::Arc;
use std::sync::mpsc::Sender;

use super::Event;
use super::error::EngineError;
use super::ring::SampleRing;

pub(super) struct Output {
    pub ring: Arc<SampleRing>,
    pub rate: u32,
}

pub(super) fn start(_tx: Sender<Event>) -> Result<Output, EngineError> {
    Err(EngineError::NoDevice("a test has no sound output".into()))
}
