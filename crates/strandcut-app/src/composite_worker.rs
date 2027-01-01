//! Off-thread preview compositing (feature `libav`).
//!
//! CPU alpha-over at preview canvas size (≤960x540) plus effect
//! chains is the heaviest per-tick cost on the GUI thread. This
//! worker owns that work: the UI thread hands over owned layer
//! frames and polls for the newest finished composite without
//! blocking. At most one request is queued and one result buffered,
//! so a slow worker drops intermediate frames instead of piling up
//! memory or adding latency.

use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};

use strandcut_core::{Effect, EvaluatedProps};
use strandcut_media::compose::{apply_effects, composite, Layer};
use strandcut_media::decode::RgbaFrame;

/// One compositing layer, with everything needed to evaluate
/// effects and keyframed properties on the worker thread.
pub struct CompositeLayer {
    pub frame: RgbaFrame,
    pub evaluated: EvaluatedProps,
    pub weight: f64,
    pub effects: Vec<Effect>,
}

pub struct CompositeRequest {
    /// Playback generation; results from older seeks are discarded.
    pub generation: u64,
    pub canvas_w: u32,
    pub canvas_h: u32,
    pub layers: Vec<CompositeLayer>,
}

pub struct CompositeResult {
    pub generation: u64,
    pub frame: RgbaFrame,
    /// Last effect-chain error (missing LUT etc.), surfaced once
    /// by the GUI status bar; the frame stays visible un-effected.
    pub effect_error: Option<String>,
}

pub struct CompositeWorker {
    tx: Option<SyncSender<CompositeRequest>>,
    rx: Receiver<CompositeResult>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl CompositeWorker {
    pub fn new() -> Self {
        let (tx, req_rx) = sync_channel::<CompositeRequest>(1);
        let (res_tx, rx) = sync_channel::<CompositeResult>(1);
        let thread = std::thread::Builder::new()
            .name("strandcut-composite".into())
            .spawn(move || {
                // Effect-applied copy of each layer frame, keyed by
                // pts so a static frame under a blur is not
                // re-blurred every composite.
                let mut effect_cache: Vec<Option<(f64, RgbaFrame)>> = Vec::new();
                while let Ok(req) = req_rx.recv() {
                    effect_cache.resize(req.layers.len(), None);
                    let mut owned: Vec<RgbaFrame> = Vec::with_capacity(req.layers.len());
                    let mut effect_error = None;
                    for (index, layer) in req.layers.iter().enumerate() {
                        if layer.effects.iter().any(|effect| effect.is_active()) {
                            let stale = effect_cache[index]
                                .as_ref()
                                .map(|(pts, _)| *pts != layer.frame.pts_secs)
                                .unwrap_or(true);
                            if stale {
                                match apply_effects(&layer.frame, &layer.effects) {
                                    Ok(effected) => {
                                        effect_cache[index] =
                                            Some((layer.frame.pts_secs, effected.into_owned()));
                                    }
                                    Err(message) => {
                                        effect_error = Some(message);
                                        effect_cache[index] =
                                            Some((layer.frame.pts_secs, layer.frame.clone()));
                                    }
                                }
                            }
                            owned.push(effect_cache[index].as_ref().unwrap().1.clone());
                        } else {
                            effect_cache[index] = None;
                            owned.push(layer.frame.clone());
                        }
                    }
                    let layers: Vec<Layer<'_>> = req
                        .layers
                        .iter()
                        .zip(&owned)
                        .map(|(layer, frame)| Layer {
                            frame,
                            opacity: layer.evaluated.opacity * layer.weight,
                            scale: layer.evaluated.scale,
                            offset_x: layer.evaluated.offset_x,
                            offset_y: layer.evaluated.offset_y,
                        })
                        .collect();
                    let frame = composite(req.canvas_w, req.canvas_h, &layers);
                    // Never block on the result channel: if the UI
                    // has not consumed the previous frame yet, this
                    // intermediate composite is stale anyway, and a
                    // blocking send would deadlock Player::drop.
                    let _ = res_tx.try_send(CompositeResult {
                        generation: req.generation,
                        frame,
                        effect_error,
                    });
                }
            })
            .expect("spawn composite thread");
        CompositeWorker {
            tx: Some(tx),
            rx,
            thread: Some(thread),
        }
    }

    /// Queue a composite request; returns false when the queue is
    /// already full or the worker is gone (intermediate frames are
    /// intentionally dropped — only the newest frame matters).
    pub fn submit(&self, request: CompositeRequest) -> bool {
        match &self.tx {
            Some(tx) => !matches!(tx.try_send(request), Err(TrySendError::Full(_))),
            None => false,
        }
    }

    /// Take the newest finished composite without blocking.
    pub fn take_result(&self) -> Option<CompositeResult> {
        self.rx.try_recv().ok()
    }
}

impl Drop for CompositeWorker {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_composites_off_thread_and_respects_generation() {
        let worker = CompositeWorker::new();
        let frame = RgbaFrame {
            width: 4,
            height: 4,
            data: vec![255, 0, 0, 255].repeat(16),
            pts_secs: 0.0,
        };
        let req = CompositeRequest {
            generation: 7,
            canvas_w: 4,
            canvas_h: 4,
            layers: vec![CompositeLayer {
                frame,
                evaluated: EvaluatedProps {
                    opacity: 1.0,
                    scale: 1.0,
                    offset_x: 0.0,
                    offset_y: 0.0,
                    volume: 1.0,
                    speed: 1.0,
                },
                weight: 1.0,
                effects: Vec::new(),
            }],
        };
        assert!(worker.submit(req));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut result = None;
        while result.is_none() && std::time::Instant::now() < deadline {
            result = worker.take_result();
            if result.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        let result = result.expect("composite result");
        assert_eq!(result.generation, 7);
        assert_eq!((result.frame.width, result.frame.height), (4, 4));
        assert_eq!(result.frame.pixel(0, 0), [255, 0, 0, 255]);
    }
}
