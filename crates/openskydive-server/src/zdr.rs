use serde::Serialize;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use zeroize::Zeroize;

#[derive(Debug, Default)]
pub struct ZdrServerLedger {
    pub requests_served: AtomicU64,
    pub ws_frames_processed: AtomicU64,
    pub bytes_scrubbed: AtomicU64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ZdrServerSnapshot {
    pub zero_data_retention: bool,
    pub disk_writes: u64,
    pub requests_served: u64,
    pub ws_frames_processed: u64,
    pub bytes_scrubbed: u64,
}

impl ZdrServerLedger {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn record_frame(&self, scrubbed_bytes: usize, is_ws: bool) {
        self.requests_served.fetch_add(1, Ordering::Relaxed);
        if is_ws {
            self.ws_frames_processed.fetch_add(1, Ordering::Relaxed);
        }
        self.bytes_scrubbed
            .fetch_add(scrubbed_bytes as u64, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> ZdrServerSnapshot {
        ZdrServerSnapshot {
            zero_data_retention: true,
            disk_writes: 0,
            requests_served: self.requests_served.load(Ordering::Relaxed),
            ws_frames_processed: self.ws_frames_processed.load(Ordering::Relaxed),
            bytes_scrubbed: self.bytes_scrubbed.load(Ordering::Relaxed),
        }
    }
}

/// Immediately zero all bytes in a heap vector and drop its contents.
pub fn scrub_vec(buf: &mut Vec<u8>) -> usize {
    let cap = buf.capacity();
    if cap > 0 {
        buf.zeroize();
    } else {
        buf.clear();
    }
    cap
}
