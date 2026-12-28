//! Background scope computation (study #12: counting
//! grids computed off the UI thread). Latest-wins: while a
//! computation is in flight, new requests are dropped (the
//! next preview frame re-requests), so scrubbing can never
//! queue stale work.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

use strandcut_media::decode::RgbaFrame;
use strandcut_media::scopes::{compute_scopes, render_histogram, render_waveform, ScopeData};

/// Rendered scope images + the grids they came from.
pub struct ScopeResult {
    pub data: ScopeData,
    pub histogram: RgbaFrame,
    pub waveform: RgbaFrame,
}

/// Scope image render size (the pane stretches to fit).
pub const SCOPE_IMAGE_WIDTH: u32 = 512;
pub const SCOPE_IMAGE_HEIGHT: u32 = 160;

pub struct ScopesWorker {
    requests: Sender<RgbaFrame>,
    results: Receiver<ScopeResult>,
    busy: Arc<AtomicBool>,
}

impl Default for ScopesWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl ScopesWorker {
    pub fn new() -> Self {
        let (request_tx, request_rx) = std::sync::mpsc::channel::<RgbaFrame>();
        let (result_tx, result_rx) = std::sync::mpsc::channel::<ScopeResult>();
        let busy = Arc::new(AtomicBool::new(false));
        let worker_busy = busy.clone();
        std::thread::Builder::new()
            .name("strandcut-scopes".into())
            .spawn(move || {
                while let Ok(frame) = request_rx.recv() {
                    let data = compute_scopes(&frame);
                    let histogram = render_histogram(&data, SCOPE_IMAGE_WIDTH, SCOPE_IMAGE_HEIGHT);
                    let waveform = render_waveform(&data, SCOPE_IMAGE_WIDTH, SCOPE_IMAGE_HEIGHT);
                    worker_busy.store(false, Ordering::SeqCst);
                    if result_tx
                        .send(ScopeResult {
                            data,
                            histogram,
                            waveform,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .expect("spawn scopes worker");
        ScopesWorker {
            requests: request_tx,
            results: result_rx,
            busy,
        }
    }

    /// Queue a frame for scope computation. Returns false
    /// when a computation is already in flight (dropped;
    /// caller re-requests on the next frame).
    pub fn request(&self, frame: RgbaFrame) -> bool {
        if self.busy.swap(true, Ordering::SeqCst) {
            return false;
        }
        if self.requests.send(frame).is_err() {
            self.busy.store(false, Ordering::SeqCst);
            return false;
        }
        true
    }

    /// Latest finished result, if any (drains older ones).
    pub fn poll(&self) -> Option<ScopeResult> {
        let mut latest = None;
        while let Ok(result) = self.results.try_recv() {
            latest = Some(result);
        }
        latest
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn worker_computes_and_drops_while_busy() {
        let worker = ScopesWorker::new();
        let frame = RgbaFrame {
            width: 4,
            height: 4,
            data: [200, 100, 50, 255].repeat(16),
            pts_secs: 0.0,
        };
        assert!(worker.request(frame.clone()));
        // Second request while busy may be dropped (or the
        // first already finished — either is acceptable,
        // but a result must arrive).
        let _ = worker.request(frame);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut result = None;
        while Instant::now() < deadline {
            if let Some(r) = worker.poll() {
                result = Some(r);
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let result = result.expect("scope result arrives");
        assert_eq!(result.data.sampled, 16);
        assert_eq!(result.histogram.width, SCOPE_IMAGE_WIDTH);
        assert_eq!(result.waveform.height, SCOPE_IMAGE_HEIGHT);
    }
}
