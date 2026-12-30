//! Test-only helpers for `droppedneedle-sound`.

use crate::{Models, MusicnnEngine};

impl MusicnnEngine {
    /// An engine over models already loaded, for unload tests without
    /// decoding audio.
    #[must_use]
    pub fn from_models(models: Models) -> Self {
        Self {
            models: Some(models),
            resampler: std::sync::Mutex::new(None),
        }
    }

    /// Whether the ONNX models are currently resident in memory.
    #[must_use]
    pub fn is_loaded(&self) -> bool {
        self.models.is_some()
    }
}
