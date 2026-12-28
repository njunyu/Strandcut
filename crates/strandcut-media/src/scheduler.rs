//! Frame/task scheduling priorities (FilmCraft study #8).
//!
//! One ordering discipline for every piece of decode work:
//!
//! 1. [`Priority::Screen`] — the frame the user is looking at
//!    right now (scrub still / playhead preview). Never rejected,
//!    never queued behind background work.
//! 2. [`Priority::Prefetch`] — playback decode-ahead. May exceed
//!    the byte budget rather than stall playback, but evicts
//!    background work first.
//! 3. [`Priority::Background`] — timeline thumbnails and waveform
//!    peak scans. First to be evicted under memory pressure,
//!    rejected when a single job exceeds the whole budget, and
//!    cancellable when the visible window moves on.
//!
//! [`PriorityQueue`] is the pure, unit-tested core: priority +
//! FIFO-within-priority ordering, a byte budget with eviction of
//! strictly-lower-priority work, generation cancellation, and
//! deadline expiry (late work is dropped, never executed stale).
//! [`ForegroundGate`] carries the same discipline across threads:
//! screen/prefetch activity stamps the gate, and background
//! workers yield while it is hot (bounded by a starvation limit
//! so thumbnails still appear during long playback).
//! [`ByteLruCache`] bounds the result caches (decoded thumbnail
//! images, waveform peak data) by bytes, not entry count.
//!
//! Design note: the priority tiers and late-drop discipline are
//! adapted from the *design* of FilmCraft's frame scheduler
//! (storytold/filmcraft, MIT OR Apache-2.0; see
//! docs/filmcraft-study.md). No FilmCraft code is copied; this is
//! an independent implementation. See NOTICE.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Scheduling priority. Declaration order is importance order:
/// `Screen < Prefetch < Background` (lower = sooner).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
    /// Frame for the current playhead/scrub position.
    Screen,
    /// Playback decode-ahead.
    Prefetch,
    /// Thumbnails, waveform scans, other deferrable work.
    Background,
}

impl Priority {
    /// Foreground work stamps the [`ForegroundGate`]; background
    /// work yields to it.
    pub fn is_foreground(self) -> bool {
        matches!(self, Priority::Screen | Priority::Prefetch)
    }
}

/// Cooperative cancellation for one queued/running job. The
/// queue cancels tokens of evicted/expired jobs; workers check
/// the token between steps (and kill ffmpeg subprocesses).
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        CancelToken(Arc::new(AtomicBool::new(false)))
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// One queued job with its scheduling metadata.
#[derive(Debug)]
pub struct Scheduled<T> {
    pub priority: Priority,
    /// Caller generation (seek/viewport epoch). Jobs from a
    /// superseded generation are cancelled wholesale.
    pub generation: u64,
    /// Estimated result size, charged against the byte budget
    /// while queued (decoded frame / peak data estimate).
    pub est_bytes: u64,
    /// Drop instead of running when popped after this instant.
    pub deadline: Option<Instant>,
    pub token: CancelToken,
    pub enqueued_at: Instant,
    seq: u64,
    pub payload: T,
}

/// What happened to a pushed job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    /// Queued within budget.
    Queued,
    /// Queued after evicting this many lower-priority jobs.
    QueuedEvicting(usize),
    /// Queued over budget (screen/prefetch are never rejected;
    /// playback correctness beats the budget).
    QueuedOverBudget,
    /// Not queued: background job that does not fit and cannot
    /// evict anything of lower priority.
    Rejected,
}

/// Counters for diagnostics/tests.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SchedulerStats {
    pub pushed: u64,
    pub popped: u64,
    pub evicted: u64,
    pub rejected: u64,
    pub dropped_cancelled: u64,
    pub dropped_expired: u64,
    pub cancelled_by_generation: u64,
}

/// Priority queue with a byte budget. Not internally
/// synchronized; owners wrap it in a Mutex (+ Condvar) or use it
/// on one thread (decode-thread command coalescing).
#[derive(Debug)]
pub struct PriorityQueue<T> {
    entries: Vec<Scheduled<T>>,
    byte_budget: u64,
    queued_bytes: u64,
    next_seq: u64,
    pub stats: SchedulerStats,
}

impl<T> PriorityQueue<T> {
    pub fn new(byte_budget: u64) -> Self {
        PriorityQueue {
            entries: Vec::new(),
            byte_budget,
            queued_bytes: 0,
            next_seq: 0,
            stats: SchedulerStats::default(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn queued_bytes(&self) -> u64 {
        self.queued_bytes
    }

    pub fn byte_budget(&self) -> u64 {
        self.byte_budget
    }

    /// Queue one job. Eviction policy: while over budget, evict
    /// the oldest job of strictly lower priority than the new
    /// one (background yields to prefetch/screen; prefetch
    /// yields to screen). If nothing can be evicted, background
    /// jobs are rejected and foreground jobs queue over budget.
    pub fn push(
        &mut self,
        priority: Priority,
        generation: u64,
        est_bytes: u64,
        deadline: Option<Instant>,
        token: CancelToken,
        payload: T,
    ) -> PushOutcome {
        self.stats.pushed += 1;
        let mut evicted = 0usize;
        while self.queued_bytes + est_bytes > self.byte_budget {
            // Oldest entry with the lowest importance that is
            // still strictly less important than the new job.
            let victim = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| e.priority > priority)
                .max_by(|(_, a), (_, b)| {
                    a.priority.cmp(&b.priority).then_with(|| b.seq.cmp(&a.seq))
                })
                .map(|(index, _)| index);
            match victim {
                Some(index) => {
                    let gone = self.entries.remove(index);
                    gone.token.cancel();
                    self.queued_bytes -= gone.est_bytes;
                    self.stats.evicted += 1;
                    evicted += 1;
                }
                None => break,
            }
        }
        let over_budget = self.queued_bytes + est_bytes > self.byte_budget;
        if over_budget && priority == Priority::Background {
            self.stats.rejected += 1;
            token.cancel();
            return PushOutcome::Rejected;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        self.queued_bytes += est_bytes;
        self.entries.push(Scheduled {
            priority,
            generation,
            est_bytes,
            deadline,
            token,
            enqueued_at: Instant::now(),
            seq,
            payload,
        });
        if over_budget {
            PushOutcome::QueuedOverBudget
        } else if evicted > 0 {
            PushOutcome::QueuedEvicting(evicted)
        } else {
            PushOutcome::Queued
        }
    }

    /// Next job to run: highest priority, FIFO within it.
    /// Cancelled and deadline-expired jobs are dropped (and
    /// counted) instead of returned — late work never runs.
    pub fn pop(&mut self) -> Option<Scheduled<T>> {
        self.pop_at(Instant::now())
    }

    /// [`PriorityQueue::pop`] with an explicit clock (tests).
    pub fn pop_at(&mut self, now: Instant) -> Option<Scheduled<T>> {
        loop {
            let index = self
                .entries
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    a.priority.cmp(&b.priority).then_with(|| a.seq.cmp(&b.seq))
                })
                .map(|(index, _)| index)?;
            let entry = self.entries.remove(index);
            self.queued_bytes -= entry.est_bytes;
            if entry.token.is_cancelled() {
                self.stats.dropped_cancelled += 1;
                continue;
            }
            if entry.deadline.map(|d| now > d).unwrap_or(false) {
                entry.token.cancel();
                self.stats.dropped_expired += 1;
                continue;
            }
            self.stats.popped += 1;
            return Some(entry);
        }
    }

    /// Cancel and remove every queued job of `generation`
    /// (superseded seek/viewport). Returns how many.
    pub fn cancel_generation(&mut self, generation: u64) -> usize {
        let removed = self.cancel_where(|entry| entry.generation == generation);
        self.stats.cancelled_by_generation += removed.len() as u64;
        removed.len()
    }

    /// Cancel and remove queued jobs matching `pred`, returning
    /// them so the caller can clean up its own bookkeeping
    /// (dedupe sets etc.).
    pub fn cancel_where(&mut self, pred: impl Fn(&Scheduled<T>) -> bool) -> Vec<Scheduled<T>> {
        let mut removed = Vec::new();
        let mut kept = Vec::with_capacity(self.entries.len());
        for entry in self.entries.drain(..) {
            if pred(&entry) {
                entry.token.cancel();
                self.queued_bytes -= entry.est_bytes;
                removed.push(entry);
            } else {
                kept.push(entry);
            }
        }
        self.entries = kept;
        removed
    }

    /// Priority of the next job that would run, if any.
    pub fn peek_priority(&self) -> Option<Priority> {
        self.entries.iter().map(|e| e.priority).min()
    }

    pub fn clear(&mut self) {
        for entry in self.entries.drain(..) {
            entry.token.cancel();
        }
        self.queued_bytes = 0;
    }
}

/// Cross-thread foreground-activity gate. Screen/prefetch
/// producers call [`ForegroundGate::note_foreground`];
/// background workers call [`ForegroundGate::should_yield`]
/// before starting a job and wait while it returns true.
#[derive(Debug, Clone)]
pub struct ForegroundGate {
    base: Instant,
    last_foreground_ms: Arc<AtomicU64>,
    /// Priority of the most recent foreground stamp (0 none,
    /// 1 screen, 2 prefetch) for diagnostics.
    last_priority: Arc<AtomicU64>,
}

impl Default for ForegroundGate {
    fn default() -> Self {
        Self::new()
    }
}

impl ForegroundGate {
    pub fn new() -> Self {
        ForegroundGate {
            base: Instant::now(),
            last_foreground_ms: Arc::new(AtomicU64::new(0)),
            last_priority: Arc::new(AtomicU64::new(0)),
        }
    }

    fn now_ms(&self) -> u64 {
        self.base.elapsed().as_millis() as u64
    }

    /// Stamp foreground activity. Background stamps are ignored
    /// (background work never blocks itself).
    pub fn note_foreground(&self, priority: Priority) {
        if !priority.is_foreground() {
            return;
        }
        // +1 so a stamp at t=0 is distinguishable from "never".
        self.last_foreground_ms
            .store(self.now_ms() + 1, Ordering::SeqCst);
        self.last_priority.store(
            match priority {
                Priority::Screen => 1,
                Priority::Prefetch => 2,
                Priority::Background => 0,
            },
            Ordering::SeqCst,
        );
    }

    /// Forget foreground activity (project switch, tests).
    pub fn clear(&self) {
        self.last_foreground_ms.store(0, Ordering::SeqCst);
        self.last_priority.store(0, Ordering::SeqCst);
    }

    /// Time since the last foreground stamp, if any.
    pub fn since_foreground(&self) -> Option<Duration> {
        let stamp = self.last_foreground_ms.load(Ordering::SeqCst);
        if stamp == 0 {
            None
        } else {
            Some(Duration::from_millis(
                self.now_ms().saturating_sub(stamp - 1),
            ))
        }
    }

    /// Should a background job that has already waited
    /// `waited` yield once more? Yields while foreground
    /// activity is fresher than `hot_window`, but never past
    /// `max_wait` (starvation bound: thumbnails/waveforms must
    /// eventually appear even during continuous playback).
    pub fn should_yield(&self, waited: Duration, hot_window: Duration, max_wait: Duration) -> bool {
        if waited >= max_wait {
            return false;
        }
        match self.since_foreground() {
            Some(since) => since < hot_window,
            None => false,
        }
    }
}

/// Byte-budgeted LRU cache for decoded results. `get` touches;
/// `insert` evicts least-recently-used entries until the new
/// entry fits. A single entry larger than the whole budget is
/// not stored (the caller still has the value; it just is not
/// cached).
#[derive(Debug)]
pub struct ByteLruCache<K, V> {
    entries: HashMap<K, (V, u64, u64)>, // value, bytes, last-use seq
    byte_budget: u64,
    bytes: u64,
    next_seq: u64,
    pub evictions: u64,
}

impl<K: Eq + Hash + Clone, V> ByteLruCache<K, V> {
    pub fn new(byte_budget: u64) -> Self {
        ByteLruCache {
            entries: HashMap::new(),
            byte_budget,
            bytes: 0,
            next_seq: 0,
            evictions: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn byte_budget(&self) -> u64 {
        self.byte_budget
    }

    pub fn contains(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }

    /// Look up and mark most-recently-used.
    pub fn get(&mut self, key: &K) -> Option<&V> {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.entries.get_mut(key).map(|(value, _, used)| {
            *used = seq;
            &*value
        })
    }

    /// Insert; returns false when the entry alone exceeds the
    /// budget (not stored). Replacing an existing key frees its
    /// old bytes first.
    pub fn insert(&mut self, key: K, value: V, bytes: u64) -> bool {
        if let Some((_, old_bytes, _)) = self.entries.remove(&key) {
            self.bytes -= old_bytes;
        }
        if bytes > self.byte_budget {
            return false;
        }
        while self.bytes + bytes > self.byte_budget {
            let victim = self
                .entries
                .iter()
                .min_by_key(|(_, (_, _, used))| *used)
                .map(|(k, _)| k.clone());
            match victim {
                Some(victim) => {
                    if let Some((_, victim_bytes, _)) = self.entries.remove(&victim) {
                        self.bytes -= victim_bytes;
                        self.evictions += 1;
                    }
                }
                None => break,
            }
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        self.bytes += bytes;
        self.entries.insert(key, (value, bytes, seq));
        true
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        self.entries.remove(key).map(|(value, bytes, _)| {
            self.bytes -= bytes;
            value
        })
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(budget: u64) -> PriorityQueue<&'static str> {
        PriorityQueue::new(budget)
    }

    #[test]
    fn screen_beats_prefetch_beats_background_fifo_within() {
        let mut q = queue(1_000_000);
        q.push(Priority::Background, 1, 10, None, CancelToken::new(), "bg1");
        q.push(Priority::Prefetch, 1, 10, None, CancelToken::new(), "pf1");
        q.push(Priority::Background, 1, 10, None, CancelToken::new(), "bg2");
        q.push(Priority::Screen, 1, 10, None, CancelToken::new(), "sc1");
        q.push(Priority::Prefetch, 1, 10, None, CancelToken::new(), "pf2");
        q.push(Priority::Screen, 1, 10, None, CancelToken::new(), "sc2");
        assert_eq!(q.peek_priority(), Some(Priority::Screen));
        let order: Vec<_> = std::iter::from_fn(|| q.pop()).map(|j| j.payload).collect();
        assert_eq!(order, ["sc1", "sc2", "pf1", "pf2", "bg1", "bg2"]);
        assert_eq!(q.stats.popped, 6);
        assert!(q.is_empty());
        assert_eq!(q.queued_bytes(), 0);
    }

    #[test]
    fn byte_budget_evicts_background_for_foreground() {
        let mut q = queue(100);
        let bg_token = CancelToken::new();
        assert_eq!(
            q.push(Priority::Background, 1, 60, None, bg_token.clone(), "bg"),
            PushOutcome::Queued
        );
        assert_eq!(
            q.push(Priority::Background, 1, 60, None, CancelToken::new(), "bg2"),
            PushOutcome::Rejected,
            "background cannot evict background"
        );
        // Screen evicts the queued background job.
        assert_eq!(
            q.push(Priority::Screen, 1, 60, None, CancelToken::new(), "sc"),
            PushOutcome::QueuedEvicting(1)
        );
        assert!(bg_token.is_cancelled(), "evicted job token cancelled");
        assert_eq!(q.stats.evicted, 1);
        assert_eq!(q.stats.rejected, 1);
        assert_eq!(q.pop().unwrap().payload, "sc");
    }

    #[test]
    fn foreground_never_rejected_even_over_budget() {
        let mut q = queue(10);
        assert_eq!(
            q.push(Priority::Screen, 1, 5_000, None, CancelToken::new(), "sc"),
            PushOutcome::QueuedOverBudget
        );
        assert_eq!(
            q.push(Priority::Prefetch, 1, 5_000, None, CancelToken::new(), "pf"),
            PushOutcome::QueuedOverBudget
        );
        // Oversize background is rejected outright.
        assert_eq!(
            q.push(
                Priority::Background,
                1,
                5_000,
                None,
                CancelToken::new(),
                "bg"
            ),
            PushOutcome::Rejected
        );
        assert_eq!(q.pop().unwrap().payload, "sc");
        assert_eq!(q.pop().unwrap().payload, "pf");
        assert!(q.pop().is_none());
    }

    #[test]
    fn cancelled_and_expired_jobs_are_dropped_not_run() {
        let mut q = queue(1_000);
        let token = CancelToken::new();
        q.push(Priority::Screen, 1, 10, None, token.clone(), "cancelled");
        token.cancel();
        let past = Instant::now() - Duration::from_secs(1);
        q.push(
            Priority::Screen,
            1,
            10,
            Some(past),
            CancelToken::new(),
            "expired",
        );
        q.push(Priority::Background, 1, 10, None, CancelToken::new(), "ok");
        assert_eq!(q.pop().unwrap().payload, "ok");
        assert_eq!(q.stats.dropped_cancelled, 1);
        assert_eq!(q.stats.dropped_expired, 1);
    }

    #[test]
    fn generation_and_predicate_cancellation() {
        let mut q = queue(1_000);
        q.push(
            Priority::Background,
            1,
            10,
            None,
            CancelToken::new(),
            "old1",
        );
        q.push(
            Priority::Background,
            1,
            10,
            None,
            CancelToken::new(),
            "old2",
        );
        q.push(Priority::Background, 2, 10, None, CancelToken::new(), "new");
        assert_eq!(q.cancel_generation(1), 2);
        assert_eq!(q.stats.cancelled_by_generation, 2);
        assert_eq!(q.len(), 1);
        let removed = q.cancel_where(|e| e.payload == "new");
        assert_eq!(removed.len(), 1);
        assert!(removed[0].token.is_cancelled());
        assert!(q.is_empty());
        q.push(Priority::Background, 3, 10, None, CancelToken::new(), "x");
        q.clear();
        assert!(q.is_empty());
        assert_eq!(q.queued_bytes(), 0);
    }

    #[test]
    fn foreground_gate_yields_background_with_starvation_bound() {
        let gate = ForegroundGate::new();
        assert!(gate.since_foreground().is_none());
        assert!(!gate.should_yield(
            Duration::ZERO,
            Duration::from_millis(250),
            Duration::from_secs(5)
        ));
        gate.note_foreground(Priority::Background); // ignored
        assert!(gate.since_foreground().is_none());
        gate.note_foreground(Priority::Screen);
        assert!(gate.since_foreground().is_some());
        assert!(gate.should_yield(
            Duration::ZERO,
            Duration::from_millis(250),
            Duration::from_secs(5)
        ));
        // Starvation bound: waited too long, run anyway.
        assert!(!gate.should_yield(
            Duration::from_secs(5),
            Duration::from_millis(250),
            Duration::from_secs(5)
        ));
        // Cold gate: foreground long ago.
        std::thread::sleep(Duration::from_millis(30));
        assert!(!gate.should_yield(
            Duration::ZERO,
            Duration::from_millis(10),
            Duration::from_secs(5)
        ));
        // Clones share state.
        let clone = gate.clone();
        clone.note_foreground(Priority::Prefetch);
        assert!(gate.should_yield(
            Duration::ZERO,
            Duration::from_millis(250),
            Duration::from_secs(5)
        ));
    }

    #[test]
    fn byte_lru_evicts_least_recently_used() {
        let mut cache: ByteLruCache<u64, &'static str> = ByteLruCache::new(100);
        assert!(cache.is_empty());
        assert!(cache.insert(1, "a", 40));
        assert!(cache.insert(2, "b", 40));
        assert_eq!(cache.bytes(), 80);
        // Touch 1 so 2 becomes LRU.
        assert_eq!(cache.get(&1), Some(&"a"));
        assert!(cache.insert(3, "c", 40));
        assert!(cache.contains(&1));
        assert!(!cache.contains(&2), "LRU entry evicted");
        assert!(cache.contains(&3));
        assert_eq!(cache.evictions, 1);
        assert_eq!(cache.len(), 2);
        // Replace frees old bytes.
        assert!(cache.insert(1, "a2", 10));
        assert_eq!(cache.bytes(), 50);
        assert_eq!(cache.get(&1), Some(&"a2"));
        // Oversize single entry is not stored.
        assert!(!cache.insert(9, "huge", 101));
        assert!(!cache.contains(&9));
        assert_eq!(cache.remove(&3), Some("c"));
        assert_eq!(cache.bytes(), 10);
        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.byte_budget(), 100);
    }
}
