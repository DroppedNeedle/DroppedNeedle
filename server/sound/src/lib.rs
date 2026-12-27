//! The sound analysis engine: each library file's audio, prepared as
//! [`front`] says and run through the `MSD_musicnn` model ([`net`]) one
//! patch at a time. The library's sound loop drives it through
//! [`SoundEngine`]; storage, the loop and search stay in
//! `droppedneedle_library::sound`.

use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use droppedneedle_library::sound::{SoundEngine, TrackSound, Unanalysed};
use droppedneedle_library::tags::TrackFile;

pub mod analyse;
pub mod front;
pub mod net;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

pub use analyse::{Analyser, analyse_file};
pub use net::Models;

/// The MusiCNN engine. Its models and last-used sample-rate resampler are
/// loaded on first use and released when the loop is caught up or switched off.
#[derive(Default)]
pub struct MusicnnEngine {
    models: Option<Models>,
    resampler: Mutex<Option<front::Resample>>,
}

impl fmt::Debug for MusicnnEngine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cached_rate = self
            .resampler
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(front::Resample::rate));
        formatter
            .debug_struct("MusicnnEngine")
            .field("loaded", &self.models.is_some())
            .field("cached_resampler_rate", &cached_rate)
            .finish()
    }
}

impl MusicnnEngine {
    /// An engine with no models loaded yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl SoundEngine for MusicnnEngine {
    fn ensure_loaded(&mut self) -> Result<(), String> {
        if self.models.is_none() {
            self.models = Some(Models::load().map_err(|error| error.to_string())?);
        }
        Ok(())
    }

    fn unload(&mut self) {
        self.models = None;
        *self
            .resampler
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }

    fn analyse_file(
        &self,
        file: TrackFile<'_>,
        deadline: Instant,
        stop: &dyn Fn() -> bool,
    ) -> Result<TrackSound, Unanalysed> {
        let models = self
            .models
            .as_ref()
            .ok_or_else(|| Unanalysed::Model("not loaded".to_owned()))?;
        let mut cached = self
            .resampler
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let result = analyse::analyse_file_reusing(file, models, &mut cached, deadline, stop);
        *self
            .resampler
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = cached;
        result
    }
}
