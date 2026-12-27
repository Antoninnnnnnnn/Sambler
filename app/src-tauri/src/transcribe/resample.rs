//! The live dictation resampler (`platform/pcm.rs`) for files, where writing a
//! sample can fail or be cancelled. It retains phase across decoder blocks, and
//! flushes only the filter delay.

use super::decode::{AudioError, RATE};
use crate::platform::pcm;

pub(super) struct Resampler(pcm::Resampler);

impl Resampler {
    pub fn new(input_rate: u32) -> Self {
        Self(pcm::Resampler::new(input_rate, RATE))
    }

    pub fn push(
        &mut self,
        sample: f32,
        emit: &mut impl FnMut(f32) -> Result<(), AudioError>,
    ) -> Result<(), AudioError> {
        let mut result = Ok(());
        self.0.push(sample, |sample| {
            if result.is_ok() {
                result = emit(sample);
            }
        });
        result
    }

    pub fn finish(
        &mut self,
        mut emit: impl FnMut(f32) -> Result<(), AudioError>,
    ) -> Result<(), AudioError> {
        for _ in 0..self.0.delay() {
            self.push(0.0, &mut emit)?;
        }
        Ok(())
    }
}
