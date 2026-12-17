//! D7 and F21: parallel frame rasterisation matches the sequential path byte for byte on every
//! Sola frame, emits strictly in frame order, and records worker errors or panics without
//! stranding the consumer.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test assertions index fixed fixture arrays and fail explicitly"
)]

mod common;

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use agents_motion::frame_pool::render_frames_ordered;
use agents_motion::{Film, RenderTarget, Stills};
use serde_json::Value;

const FORCED_WORKERS: [usize; 2] = [2, 4];

fn fixture_film() -> Film {
    let doc = common::fixture("motion-sola.json");
    let scene = doc.get("scene").cloned().unwrap_or(Value::Null);
    common::prepare_scene(&scene)
}

fn timeout_result<T: Send + 'static>(label: &str, run: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(run());
    });
    receiver
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| {
            panic!("{label} did not finish within 10s (stranded consumer)");
        })
}

#[test]
fn sola_parallel_and_sequential_frame_hashes_are_identical() {
    let film = fixture_film();
    assert_eq!(film.duration_frames(), 360);
    let stills = Stills::new();
    let target = RenderTarget {
        width: 1280,
        height: 720,
    };
    let mut sequential = Vec::with_capacity(360);
    for frame in 0..360 {
        let image = film
            .render(frame, &stills, target)
            .unwrap_or_else(|err| panic!("render {frame}: {err}"));
        sequential.push(common::sha256_hex(&image.data));
    }
    for workers in FORCED_WORKERS {
        let mut parallel = Vec::with_capacity(360);
        render_frames_ordered(
            &film,
            &stills,
            target,
            0..360,
            workers,
            |_frame, image| common::sha256_hex(&image.data),
            |frame, hash| {
                assert_eq!(frame, parallel.len() as u32);
                parallel.push(hash);
                true
            },
        )
        .unwrap_or_else(|err| panic!("parallel render with {workers} workers: {err}"));
        assert_eq!(parallel.len(), 360);
        for (frame, (expected, actual)) in sequential.iter().zip(parallel.iter()).enumerate() {
            assert_eq!(
                actual, expected,
                "parallel raster hash frame {frame} with {workers} workers"
            );
        }
    }
}

#[test]
fn delayed_first_frame_is_consumed_in_strict_frame_order() {
    let film = fixture_film();
    let stills = Stills::new();
    let target = RenderTarget {
        width: 320,
        height: 180,
    };
    for workers in FORCED_WORKERS {
        let completed = Arc::new((Mutex::new(Vec::<u32>::new()), Condvar::new()));
        let mut consumed = Vec::new();
        render_frames_ordered(
            &film,
            &stills,
            target,
            0..8,
            workers,
            |frame, _image| {
                let (lock, ready) = &*completed;
                if frame == 0 {
                    let guard = lock.lock().unwrap();
                    let (guard, _) = ready
                        .wait_timeout_while(guard, Duration::from_secs(5), |done| done.is_empty())
                        .unwrap();
                    assert!(!guard.is_empty(), "later frames never completed");
                } else {
                    let mut guard = lock.lock().unwrap();
                    guard.push(frame);
                    ready.notify_all();
                }
                frame
            },
            |frame, value| {
                assert_eq!(value, frame);
                consumed.push(frame);
                true
            },
        )
        .unwrap_or_else(|err| panic!("parallel render with {workers} workers: {err}"));
        assert_eq!(consumed, (0..8).collect::<Vec<_>>());
        let completion_order = completed.0.lock().unwrap().clone();
        assert!(
            completion_order.first() != Some(&0),
            "frame 0 was not delayed behind later frames: {completion_order:?}"
        );
    }
}

#[test]
fn worker_error_is_returned_in_frame_order() {
    let film = fixture_film();
    let stills = Stills::new();
    let target = RenderTarget {
        width: 320,
        height: 180,
    };
    for workers in FORCED_WORKERS {
        let film = film.clone();
        let stills = stills.clone();
        let (result, consumed) = timeout_result("error propagation", move || {
            let mut consumed = Vec::new();
            let result = render_frames_ordered(
                &film,
                &stills,
                target,
                358..362,
                workers,
                |frame, _image| frame,
                |frame, value| {
                    assert_eq!(frame, value);
                    consumed.push(frame);
                    true
                },
            );
            (result, consumed)
        });
        let err = result.expect_err("past-end frame must fail");
        assert_eq!(err.code(), "frame_out_of_range");
        assert_eq!(consumed, vec![358, 359]);
    }
}

#[test]
fn worker_panic_fails_closed_without_stranding_consumer() {
    let started = Instant::now();
    let result = timeout_result("panic propagation", || {
        let film = fixture_film();
        let stills = Stills::new();
        let target = RenderTarget {
            width: 320,
            height: 180,
        };
        for workers in FORCED_WORKERS {
            let outcome = render_frames_ordered(
                &film,
                &stills,
                target,
                0..8,
                workers,
                |frame, _image| {
                    if frame == 0 {
                        panic!("injected worker panic");
                    }
                    frame
                },
                |_frame, _value| true,
            );
            let err = outcome
                .err()
                .unwrap_or_else(|| panic!("panic with {workers} workers must surface as an error"));
            assert_eq!(err.code(), "internal");
        }
        true
    });
    assert!(result);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "panic propagation took too long"
    );
}

#[test]
fn consumer_stop_cancels_remaining_workers() {
    let film = fixture_film();
    let stills = Stills::new();
    let target = RenderTarget {
        width: 320,
        height: 180,
    };
    for workers in FORCED_WORKERS {
        let started = Instant::now();
        let mut consumed = Vec::new();
        render_frames_ordered(
            &film,
            &stills,
            target,
            0..20,
            workers,
            |frame, _image| frame,
            |frame, value| {
                assert_eq!(frame, value);
                consumed.push(frame);
                false
            },
        )
        .unwrap_or_else(|err| panic!("cancel with {workers} workers: {err}"));
        assert_eq!(consumed, vec![0]);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "cancelled pool kept working"
        );
    }
}
