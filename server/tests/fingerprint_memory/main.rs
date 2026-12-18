//! Fingerprinting holds a bounded amount of memory, whatever the file's
//! rate and length. A binary of its own: the allocator that measures it is
//! process-wide, and no other test may allocate while it counts.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use droppedneedle_library::tags::{TrackFile, generate_fingerprint};

/// The system allocator, counting the bytes live now and at the peak.
struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes straight to the system allocator; the counters
// only observe the sizes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's layout is passed on unchanged.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(live, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the pointer came from `alloc` with this layout.
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller's pointer, layout and size are passed on.
        let moved = unsafe { System.realloc(ptr, layout, new_size) };
        if !moved.is_null() {
            if new_size >= layout.size() {
                let live = LIVE.fetch_add(new_size - layout.size(), Ordering::Relaxed) + new_size
                    - layout.size();
                PEAK.fetch_max(live, Ordering::Relaxed);
            } else {
                LIVE.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
            }
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// A 24-bit stereo 192 kHz WAV of `seconds` gliding tone, written a second
/// at a time.
fn write_wav(path: &Path, seconds: u32) {
    const RATE: u32 = 192_000;
    let data = u64::from(seconds) * u64::from(RATE) * 2 * 3;
    let mut file = std::io::BufWriter::new(std::fs::File::create(path).expect("creates"));
    for part in [
        b"RIFF".as_slice(),
        &((36 + data) as u32).to_le_bytes(),
        b"WAVEfmt ",
        &16u32.to_le_bytes(),
        &1u16.to_le_bytes(),
        &2u16.to_le_bytes(),
        &RATE.to_le_bytes(),
        &(RATE * 6).to_le_bytes(),
        &6u16.to_le_bytes(),
        &24u16.to_le_bytes(),
        b"data",
        &(data as u32).to_le_bytes(),
    ] {
        file.write_all(part).expect("writes");
    }
    let mut second = vec![0u8; RATE as usize * 6];
    let mut phase = 0.0f64;
    for at in 0..seconds {
        for (frame, bytes) in second.as_chunks_mut::<6>().0.iter_mut().enumerate() {
            let time = f64::from(at) + frame as f64 / f64::from(RATE);
            phase += std::f64::consts::TAU * (220.0 + 30.0 * time) / f64::from(RATE);
            let left = ((0.4 * phase.sin()) * 8_388_607.0) as i32;
            let right = ((0.4 * (phase + 1.0).sin()) * 8_388_607.0) as i32;
            bytes[..3].copy_from_slice(&left.to_le_bytes()[..3]);
            bytes[3..].copy_from_slice(&right.to_le_bytes()[..3]);
        }
        file.write_all(&second).expect("writes");
    }
    file.flush().expect("flushes");
}

/// A 300 MB, 260 s hi-res file is printed within 64 MB of heap. Holding
/// the 120 s window as decoded samples took about 300 MB for this one, and
/// more again for every core printing a file of the same album.
#[test]
fn a_large_hi_res_file_prints_in_bounded_memory() {
    let dir = std::env::temp_dir().join(format!("dn-fingerprint-memory-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch");
    let path = dir.join("large.wav");
    write_wav(&path, 260);
    assert!(std::fs::metadata(&path).expect("written").len() > 290_000_000);

    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let print = generate_fingerprint(TrackFile::new(&dir, &path)).expect("prints");
    let grew = PEAK.load(Ordering::Relaxed) - before;
    let _ = std::fs::remove_dir_all(&dir);

    assert!(print.raw_items > 0);
    assert_eq!(print.duration_seconds, 260);
    assert!(
        grew < 64 * 1024 * 1024,
        "printing held {} MiB at its peak",
        grew / (1024 * 1024)
    );
}
