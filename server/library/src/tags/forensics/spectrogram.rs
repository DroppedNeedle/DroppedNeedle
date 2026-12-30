//! On-demand pure-Rust "Spek"-style time-frequency spectrogram generator.
//!
//! Decodes an audio file in a single streaming pass with bounded O(1) memory
//! and zero disk writes, producing a compact `width x height` quantized `u8`
//! dBFS matrix (linear frequency axis `0 Hz .. Nyquist`, row-major from 0 Hz
//! at row 0 to Nyquist at row `height - 1`) encoded as standard base64.
//!
//! Compiled only under the `spectral-forensics` feature so `droppedneedle-tool`
//! stays free of `realfft`.

#[cfg(feature = "spectral-forensics")]
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
#[cfg(feature = "spectral-forensics")]
use std::time::Instant;

use serde::Serialize;
use tokio::sync::Notify;
use utoipa::ToSchema;

use crate::tags::TrackFile;

/// Default spectrogram width in time columns.
pub const DEFAULT_SPECTROGRAM_WIDTH: u32 = 240;
/// Default spectrogram height in linear frequency rows.
pub const DEFAULT_SPECTROGRAM_HEIGHT: u32 = 96;
/// Minimum/maximum spectrogram dimensions accepted from query parameters.
pub const MIN_SPECTROGRAM_WIDTH: u32 = 64;
pub const MAX_SPECTROGRAM_WIDTH: u32 = 480;
pub const MIN_SPECTROGRAM_HEIGHT: u32 = 32;
pub const MAX_SPECTROGRAM_HEIGHT: u32 = 192;

/// Minimum/maximum dBFS scale mapped linearly to `0..=255`.
pub const SPECTROGRAM_MIN_DB: f32 = -120.0;
pub const SPECTROGRAM_MAX_DB: f32 = 0.0;

/// Maximum entries retained in one in-memory LRU spectrogram cache.
pub const SPECTROGRAM_CACHE_CAP: usize = 16;

/// Maximum concurrent full-file spectrogram decode+FFT jobs per service.
pub const SPECTROGRAM_MAX_CONCURRENT: usize = 2;

/// Maximum time a request waits for a spectrogram concurrency permit before
/// failing fast with 503 Service Unavailable.
pub const SPECTROGRAM_PERMIT_TIMEOUT: Duration = Duration::from_secs(5);

/// Hard wall-clock decode budget per on-demand spectrogram request.
pub const SPECTROGRAM_TIMEOUT: Duration = Duration::from_secs(15);

/// Clamp requested spectrogram dimensions into the supported bounds.
#[must_use]
pub fn clamp_dimensions(width: u32, height: u32) -> (u32, u32) {
    (
        width.clamp(MIN_SPECTROGRAM_WIDTH, MAX_SPECTROGRAM_WIDTH),
        height.clamp(MIN_SPECTROGRAM_HEIGHT, MAX_SPECTROGRAM_HEIGHT),
    )
}

/// On-demand time-frequency spectrogram response payload.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct SpectrogramView {
    /// Number of time columns (`width`).
    pub width: u32,
    /// Number of linear frequency rows (`height`, row 0 = 0 Hz, row `height - 1` = `nyquist_hz`).
    pub height: u32,
    /// Decoded stream sample rate in Hz.
    pub sample_rate: u32,
    /// Decoded stream duration in milliseconds.
    pub duration_ms: u64,
    /// Nyquist frequency (`sample_rate / 2`) in Hz.
    pub nyquist_hz: u32,
    /// Stored or measured spectral cutoff frequency in Hz, when available.
    pub cutoff_hz: Option<i64>,
    /// dBFS value corresponding to byte `0` (`-120.0`).
    pub min_db: f32,
    /// dBFS value corresponding to byte `255` (`0.0`).
    pub max_db: f32,
    /// Standard base64-encoded `width * height` matrix of quantized `u8` dBFS
    /// intensities, row-major from 0 Hz (row 0) to `nyquist_hz` (row `height - 1`).
    pub data_base64: String,
}

/// Why an on-demand spectrogram could not be computed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SpectrogramError {
    #[error("file could not be read")]
    Unreadable,
    #[error("audio stream could not be decoded")]
    Undecodable,
    #[error("spectrogram generation timed out")]
    OutOfTime,
    #[error("spectrogram worker pool is busy")]
    Busy,
    #[error("spectral analysis is not compiled into this binary")]
    Unavailable,
}

struct PermitGate {
    active: Mutex<usize>,
    limit: usize,
    notify: Notify,
}

/// RAII concurrency guard holding one bounded spectrogram decode+FFT slot.
pub struct SpectrogramPermit {
    gate: Arc<PermitGate>,
}

impl Drop for SpectrogramPermit {
    fn drop(&mut self) {
        {
            let mut active = self.gate.active.lock().unwrap_or_else(|p| p.into_inner());
            *active = active.saturating_sub(1);
        }
        self.gate.notify.notify_one();
    }
}

/// Bounded in-memory LRU cache and concurrency gate for computed spectrograms,
/// keyed by `(entity_id, revision_or_mtime, clamped_width, clamped_height)`.
/// Never writes to disk.
#[derive(Clone)]
pub struct SpectrogramCache {
    inner: Arc<Mutex<VecDeque<(SpectrogramKey, SpectrogramView)>>>,
    permits: Arc<PermitGate>,
}

impl Default for SpectrogramCache {
    fn default() -> Self {
        Self::with_concurrency(SPECTROGRAM_MAX_CONCURRENT)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SpectrogramKey {
    id: String,
    revision: String,
    width: u32,
    height: u32,
}

impl SpectrogramCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Build a cache with an explicit concurrent-decode permit bound.
    #[must_use]
    pub fn with_concurrency(max_concurrent: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(VecDeque::new())),
            permits: Arc::new(PermitGate {
                active: Mutex::new(0),
                limit: max_concurrent.max(1),
                notify: Notify::new(),
            }),
        }
    }

    /// Acquire one bounded decode+FFT permit before entering the blocking pool.
    /// Fails fast with [`SpectrogramError::Busy`] when saturated past
    /// [`SPECTROGRAM_PERMIT_TIMEOUT`].
    pub async fn acquire_permit(&self) -> Result<SpectrogramPermit, SpectrogramError> {
        self.acquire_permit_with_timeout(SPECTROGRAM_PERMIT_TIMEOUT)
            .await
    }

    /// Acquire one bounded decode+FFT permit with an explicit timeout.
    pub async fn acquire_permit_with_timeout(
        &self,
        timeout: Duration,
    ) -> Result<SpectrogramPermit, SpectrogramError> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.permits.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut active = self
                    .permits
                    .active
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if *active < self.permits.limit {
                    *active += 1;
                    return Ok(SpectrogramPermit {
                        gate: Arc::clone(&self.permits),
                    });
                }
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(SpectrogramError::Busy);
            }
            if tokio::time::timeout(remaining, notified).await.is_err() {
                return Err(SpectrogramError::Busy);
            }
        }
    }

    /// Look up a cached spectrogram (normalizing `width`/`height` to clamped
    /// bounds), promoting it to most-recently-used.
    #[must_use]
    pub fn get(
        &self,
        id: &str,
        revision: &str,
        width: u32,
        height: u32,
    ) -> Option<SpectrogramView> {
        let (width, height) = clamp_dimensions(width, height);
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let pos = guard.iter().position(|(k, _)| {
            k.id == id && k.revision == revision && k.width == width && k.height == height
        })?;
        let entry = guard.remove(pos)?;
        let out = entry.1.clone();
        guard.push_back(entry);
        Some(out)
    }

    /// Insert or refresh a spectrogram (normalizing `width`/`height` to clamped
    /// bounds), evicting the oldest entry past `SPECTROGRAM_CACHE_CAP`.
    pub fn insert(
        &self,
        id: String,
        revision: String,
        width: u32,
        height: u32,
        view: SpectrogramView,
    ) {
        let (width, height) = clamp_dimensions(width, height);
        let key = SpectrogramKey {
            id,
            revision,
            width,
            height,
        };
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(pos) = guard.iter().position(|(k, _)| *k == key) {
            guard.remove(pos);
        }
        while guard.len() >= SPECTROGRAM_CACHE_CAP {
            guard.pop_front();
        }
        guard.push_back((key, view));
    }
}

/// Compute an on-demand time-frequency spectrogram for `at`.
#[cfg(feature = "spectral-forensics")]
pub fn compute_spectrogram(
    at: TrackFile<'_>,
    width: u32,
    height: u32,
    stored_cutoff_hz: Option<i64>,
    timeout: Duration,
) -> Result<SpectrogramView, SpectrogramError> {
    use base64::Engine as _;

    use crate::tags::format_for_path;
    use crate::tags::probe::decode_stream_raw;

    let (width, height) = clamp_dimensions(width, height);
    let format = format_for_path(at.path()).map_err(|_| SpectrogramError::Undecodable)?;
    let deadline = Instant::now() + timeout;

    let mut timed_out = false;
    let mut packets = 0u32;

    let decoded = decode_stream_raw(
        at,
        format,
        |meta| {
            SpectrogramAcc::new(
                meta.sample_rate.max(1),
                (meta.channels as usize).max(1),
                meta.expected_frames,
                width,
                height,
            )
        },
        |acc, rate, channels, _, planar| {
            if rate == 0 || channels == 0 {
                return false;
            }
            acc.feed_planar(planar);
            packets += 1;
            if packets.is_multiple_of(32) && Instant::now() > deadline {
                timed_out = true;
                return false;
            }
            true
        },
    );

    if timed_out {
        return Err(SpectrogramError::OutOfTime);
    }
    let (acc, end) = decoded.map_err(|err| match err {
        crate::tags::TagsError::Io { .. } => SpectrogramError::Unreadable,
        _ => SpectrogramError::Undecodable,
    })?;
    if end.transient_io {
        return Err(SpectrogramError::Unreadable);
    }
    if end.heard_frames == 0 {
        return Err(SpectrogramError::Undecodable);
    }
    let (sample_rate, total_frames, matrix) = acc.finish();
    let duration_ms = if sample_rate > 0 {
        ((total_frames as u128 * 1000) / u128::from(sample_rate)) as u64
    } else {
        0
    };
    let data_base64 = base64::engine::general_purpose::STANDARD.encode(&matrix);
    Ok(SpectrogramView {
        width,
        height,
        sample_rate,
        duration_ms,
        nyquist_hz: sample_rate / 2,
        cutoff_hz: stored_cutoff_hz,
        min_db: SPECTROGRAM_MIN_DB,
        max_db: SPECTROGRAM_MAX_DB,
        data_base64,
    })
}

#[cfg(not(feature = "spectral-forensics"))]
pub fn compute_spectrogram(
    _at: TrackFile<'_>,
    _width: u32,
    _height: u32,
    _stored_cutoff_hz: Option<i64>,
    _timeout: Duration,
) -> Result<SpectrogramView, SpectrogramError> {
    Err(SpectrogramError::Unavailable)
}

#[cfg(feature = "spectral-forensics")]
struct SpectrogramFftResources {
    size: usize,
    plan: Arc<dyn realfft::RealToComplex<f32>>,
    window: Vec<f32>,
    norm_factor: f64,
}

#[cfg(feature = "spectral-forensics")]
impl SpectrogramFftResources {
    fn new(size: usize) -> Self {
        let mut planner = realfft::RealFftPlanner::<f32>::new();
        let plan = planner.plan_fft_forward(size);
        let mut window = vec![0.0f32; size];
        let mut sum_w = 0.0f64;
        let denom = (size - 1) as f64;
        for (n, slot) in window.iter_mut().enumerate() {
            let phase = 2.0 * std::f64::consts::PI * n as f64 / denom;
            let w = 0.35875 - 0.48829 * phase.cos() + 0.14128 * (2.0 * phase).cos()
                - 0.01168 * (3.0 * phase).cos();
            *slot = w as f32;
            sum_w += w;
        }
        Self {
            size,
            plan,
            window,
            norm_factor: 4.0 / (sum_w * sum_w),
        }
    }

    fn cached_for_rate(sample_rate: u32) -> Arc<Self> {
        let (slot, size) = if sample_rate <= 48_000 {
            (0, 2048)
        } else if sample_rate <= 96_000 {
            (1, 4096)
        } else {
            (2, 8192)
        };
        thread_local! {
            static RESOURCES: RefCell<[Option<Arc<SpectrogramFftResources>>; 3]> =
                const { RefCell::new([None, None, None]) };
        }
        RESOURCES.with(|cell| {
            let mut cache = cell.borrow_mut();
            if let Some(existing) = &cache[slot] {
                return Arc::clone(existing);
            }
            let built = Arc::new(Self::new(size));
            cache[slot] = Some(Arc::clone(&built));
            built
        })
    }
}

#[cfg(feature = "spectral-forensics")]
struct SpectrogramAcc {
    sample_rate: u32,
    width: usize,
    height: usize,
    fft: Arc<SpectrogramFftResources>,
    active_channels: Vec<usize>,
    next_ch: usize,
    fft_in: Vec<f32>,
    fft_out: Vec<realfft::num_complex::Complex<f32>>,
    fft_scratch: Vec<realfft::num_complex::Complex<f32>>,
    window_buf: Vec<f32>,
    row_bins: Vec<(usize, usize)>,
    stride: usize,
    skip_remaining: usize,
    filled: usize,
    collecting_ch: usize,
    total_frames: u64,
    columns: Vec<Vec<u8>>,
    max_cols: usize,
}

#[cfg(feature = "spectral-forensics")]
impl SpectrogramAcc {
    fn new(
        sample_rate: u32,
        channels: usize,
        expected_frames: Option<u64>,
        width: u32,
        height: u32,
    ) -> Self {
        let fft = SpectrogramFftResources::cached_for_rate(sample_rate);
        let fft_size = fft.size;
        let fft_bins = fft_size / 2 + 1;
        let width = width as usize;
        let height = height as usize;

        let mut active_channels: Vec<usize> = (0..channels)
            .filter(|&c| !((channels == 6 || channels == 8) && c == 3))
            .collect();
        if active_channels.is_empty() {
            active_channels.push(0);
        }

        // Partition `[1..fft_bins)` linearly across `height` rows (0 Hz .. Nyquist).
        let mut row_bins = Vec::with_capacity(height);
        for row in 0..height {
            let lo = (row * (fft_bins - 1) / height).clamp(1, fft_bins - 1);
            let hi = (((row + 1) * (fft_bins - 1)) / height)
                .max(lo + 1)
                .clamp(lo + 1, fft_bins);
            row_bins.push((lo, hi));
        }

        // Target ~`width` columns when total length is known; for unknown-length
        // streams start at a tight stride and double-compact columns if needed.
        let stride = match expected_frames.filter(|&f| f > 0) {
            Some(total) => ((total / width as u64) as usize).max(fft_size),
            None => (sample_rate as usize / 4).max(fft_size),
        };
        let max_cols = (width * 2).max(256);
        let fft_out = fft.plan.make_output_vec();
        let fft_scratch = fft.plan.make_scratch_vec();
        let collecting_ch = active_channels[0];
        let next_ch = 1 % active_channels.len();

        Self {
            sample_rate,
            width,
            height,
            fft,
            active_channels,
            next_ch,
            fft_in: vec![0.0f32; fft_size],
            fft_out,
            fft_scratch,
            window_buf: vec![0.0f32; fft_size],
            row_bins,
            stride,
            skip_remaining: 0,
            filled: 0,
            collecting_ch,
            total_frames: 0,
            columns: Vec::with_capacity(width + 16),
            max_cols,
        }
    }

    fn feed_planar(&mut self, planar: &[Vec<f32>]) {
        let Some(frames) = planar.first().map(Vec::len) else {
            return;
        };
        if frames == 0 {
            return;
        }
        self.total_frames = self.total_frames.saturating_add(frames as u64);
        let mut offset = 0usize;
        while offset < frames {
            if self.skip_remaining > 0 {
                let skip = self.skip_remaining.min(frames - offset);
                offset += skip;
                self.skip_remaining -= skip;
                if self.skip_remaining == 0 {
                    self.collecting_ch = self.active_channels[self.next_ch];
                    self.next_ch = (self.next_ch + 1) % self.active_channels.len();
                    self.filled = 0;
                }
                continue;
            }
            let Some(plane) = planar.get(self.collecting_ch) else {
                return;
            };
            let need = self.fft.size - self.filled;
            let take = need.min(frames - offset);
            self.window_buf[self.filled..self.filled + take]
                .copy_from_slice(&plane[offset..offset + take]);
            offset += take;
            self.filled += take;
            if self.filled == self.fft.size {
                self.process_column();
                self.filled = 0;
                let skip_after = self.stride.saturating_sub(self.fft.size);
                if skip_after == 0 {
                    self.collecting_ch = self.active_channels[self.next_ch];
                    self.next_ch = (self.next_ch + 1) % self.active_channels.len();
                } else {
                    self.skip_remaining = skip_after;
                }
            }
        }
    }

    fn process_column(&mut self) {
        for i in 0..self.fft.size {
            self.fft_in[i] = self.window_buf[i] * self.fft.window[i];
        }
        if self
            .fft
            .plan
            .process_with_scratch(&mut self.fft_in, &mut self.fft_out, &mut self.fft_scratch)
            .is_err()
        {
            return;
        }
        let norm = self.fft.norm_factor;
        let span = SPECTROGRAM_MAX_DB - SPECTROGRAM_MIN_DB;
        let mut col = Vec::with_capacity(self.height);
        for &(lo, hi) in &self.row_bins {
            let mut max_p = 0.0f64;
            for c in &self.fft_out[lo..hi] {
                let re = f64::from(c.re);
                let im = f64::from(c.im);
                let p = (re * re + im * im) * norm;
                if p > max_p {
                    max_p = p;
                }
            }
            let db = (10.0 * max_p.max(1e-18).log10()) as f32;
            let q = (((db - SPECTROGRAM_MIN_DB) / span) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8;
            col.push(q);
        }
        self.columns.push(col);
        if self.columns.len() >= self.max_cols {
            let half = self.columns.len() / 2;
            let mut merged = Vec::with_capacity(half + 16);
            for i in 0..half {
                let a = &self.columns[2 * i];
                let b = &self.columns[2 * i + 1];
                let mut m = Vec::with_capacity(self.height);
                for r in 0..self.height {
                    m.push(a[r].max(b[r]));
                }
                merged.push(m);
            }
            self.columns = merged;
            self.stride = self.stride.saturating_mul(2);
        }
    }

    fn finish(mut self) -> (u32, u64, Vec<u8>) {
        // If the track was shorter than one FFT window, zero-pad and render one column.
        if self.columns.is_empty() && self.filled > 0 {
            self.window_buf[self.filled..].fill(0.0);
            self.process_column();
        }
        let mut matrix = vec![0u8; self.width * self.height];
        let src_len = self.columns.len();
        if src_len > 0 {
            for x in 0..self.width {
                let start = (x * src_len) / self.width;
                let end = (((x + 1) * src_len) / self.width)
                    .max(start + 1)
                    .min(src_len);
                for y in 0..self.height {
                    let mut peak = 0u8;
                    for col in &self.columns[start..end] {
                        if col[y] > peak {
                            peak = col[y];
                        }
                    }
                    matrix[y * self.width + x] = peak;
                }
            }
        }
        (self.sample_rate, self.total_frames, matrix)
    }
}
