//! Ordered parallel frame rasterisation for the render child.
//!
//! A frame is a pure function of the film, stills, target and frame number (D1, D7), so workers
//! can rasterise independently. Results are consumed strictly in frame order, and at most
//! `2 * workers` frames are claimed ahead of the consumer, which bounds the RGBA buffers held at
//! once.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use crate::error::EngineError;
use crate::eval::Film;
use crate::raster::{RenderTarget, RgbaFrame, Stills};

struct OrderedState<T> {
    next_claim: u32,
    window_start: u32,
    end: u32,
    window: u32,
    cancelled: bool,
    failed: bool,
    active_workers: u32,
    results: BTreeMap<u32, Result<T, EngineError>>,
}

fn lock_state<T>(state: &Mutex<OrderedState<T>>) -> MutexGuard<'_, OrderedState<T>> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn wait_state<'a, T>(
    ready: &Condvar,
    guard: MutexGuard<'a, OrderedState<T>>,
) -> MutexGuard<'a, OrderedState<T>> {
    ready.wait(guard).unwrap_or_else(PoisonError::into_inner)
}

fn cancel<T>(state: &Mutex<OrderedState<T>>, ready: &Condvar) {
    let mut guard = lock_state(state);
    guard.cancelled = true;
    ready.notify_all();
}

fn fail<T>(state: &Mutex<OrderedState<T>>, ready: &Condvar) {
    let mut guard = lock_state(state);
    guard.failed = true;
    guard.cancelled = true;
    ready.notify_all();
}

struct ActiveWorker<'a, T> {
    state: &'a Mutex<OrderedState<T>>,
    ready: &'a Condvar,
}

impl<T> Drop for ActiveWorker<'_, T> {
    fn drop(&mut self) {
        let mut guard = lock_state(self.state);
        if std::thread::panicking() {
            // A panic leaves an unfillable frame hole; fail the pool and wake the consumer.
            guard.failed = true;
            guard.cancelled = true;
        }
        guard.active_workers = guard.active_workers.saturating_sub(1);
        self.ready.notify_all();
    }
}

/// Worker count for frame pooling: available logical CPUs capped by the child's CPU setting.
#[must_use]
pub fn render_workers(cpu_limit: usize) -> usize {
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .min(cpu_limit.max(1))
        .max(1)
}

/// Renders `frames` across `workers` threads and calls `consume` on the calling thread in
/// strict frame order. `prepare` runs inside the worker that rendered the frame. Returning
/// `false` from `consume` stops early and cancels the remaining work.
///
/// # Errors
/// Returns the first frame's `EngineError` in frame order, or `internal` if workers stop early.
pub fn render_frames_ordered<T, P, C>(
    film: &Film,
    stills: &Stills,
    target: RenderTarget,
    frames: Range<u32>,
    workers: usize,
    prepare: P,
    mut consume: C,
) -> Result<(), EngineError>
where
    T: Send,
    P: Fn(u32, RgbaFrame) -> T + Sync,
    C: FnMut(u32, T) -> bool,
{
    let start = frames.start;
    let end = frames.end;
    if start >= end {
        return Ok(());
    }
    let workers = workers.max(1);
    let window = u32::try_from(workers.saturating_mul(2))
        .unwrap_or(u32::MAX)
        .max(1);
    let state = Mutex::new(OrderedState::<T> {
        next_claim: start,
        window_start: start,
        end,
        window,
        cancelled: false,
        failed: false,
        active_workers: u32::try_from(workers).unwrap_or(u32::MAX),
        results: BTreeMap::new(),
    });
    let ready = Condvar::new();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let state = &state;
            let ready = &ready;
            let prepare = &prepare;
            scope.spawn(move || worker_loop(film, stills, target, state, ready, prepare));
        }
        let mut next_emit = start;
        while next_emit < end {
            let result = {
                let mut guard = lock_state(&state);
                loop {
                    if let Some(result) = guard.results.remove(&next_emit) {
                        guard.window_start = next_emit.saturating_add(1);
                        ready.notify_all();
                        break result;
                    }
                    if guard.failed || guard.active_workers == 0 {
                        break Err(EngineError::new("internal"));
                    }
                    guard = wait_state(&ready, guard);
                }
            };
            match result {
                Ok(value) => {
                    if !consume(next_emit, value) {
                        cancel(&state, &ready);
                        return Ok(());
                    }
                }
                Err(err) => {
                    cancel(&state, &ready);
                    return Err(err);
                }
            }
            next_emit = next_emit.saturating_add(1);
        }
        Ok(())
    })
}

fn worker_loop<T, P>(
    film: &Film,
    stills: &Stills,
    target: RenderTarget,
    state: &Mutex<OrderedState<T>>,
    ready: &Condvar,
    prepare: &P,
) where
    T: Send,
    P: Fn(u32, RgbaFrame) -> T + Sync,
{
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        worker_body(film, stills, target, state, ready, prepare);
    }));
    if caught.is_err() {
        fail(state, ready);
    }
}

fn worker_body<T, P>(
    film: &Film,
    stills: &Stills,
    target: RenderTarget,
    state: &Mutex<OrderedState<T>>,
    ready: &Condvar,
    prepare: &P,
) where
    T: Send,
    P: Fn(u32, RgbaFrame) -> T + Sync,
{
    let _exit = ActiveWorker { state, ready };
    loop {
        let frame = {
            let mut guard = lock_state(state);
            loop {
                if guard.cancelled || guard.next_claim >= guard.end {
                    break None;
                }
                if guard.next_claim.saturating_sub(guard.window_start) >= guard.window {
                    guard = wait_state(ready, guard);
                    continue;
                }
                let frame = guard.next_claim;
                guard.next_claim = guard.next_claim.saturating_add(1);
                break Some(frame);
            }
        };
        let Some(frame) = frame else {
            break;
        };
        let result = film
            .render(frame, stills, target)
            .map(|image| prepare(frame, image));
        let mut guard = lock_state(state);
        if guard.cancelled {
            break;
        }
        guard.results.insert(frame, result);
        ready.notify_all();
    }
}
