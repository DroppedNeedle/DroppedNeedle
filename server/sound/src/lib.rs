//! The sound analysis engine: each library file's audio, prepared as
//! [`front`] says and run through the `MSD_musicnn` model ([`net`]) one
//! patch at a time. The library's sound loop drives it through
//! [`SoundEngine`]; storage, the loop and search stay in
//! `droppedneedle_library::sound`.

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

/// The MusiCNN engine. Its models are loaded on first use and released
/// when the loop is caught up or switched off.
#[derive(Debug, Default)]
pub struct MusicnnEngine {
    models: Option<Models>,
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
        analyse_file(file, models, deadline, stop)
    }
}
