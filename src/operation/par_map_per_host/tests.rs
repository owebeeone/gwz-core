use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use super::par_map_per_host;

#[test]
fn a_panicking_worker_returns_its_global_and_host_slot() {
    // One global slot: a slot lost to the panic leaves every other item
    // waiting for ever, so the call runs on a thread of its own.
    let (done, finished) = mpsc::channel();
    let completed = std::sync::Arc::new(AtomicUsize::new(0));
    let seen = completed.clone();
    std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(|| {
            par_map_per_host(
                (0..6).collect(),
                1,
                2,
                |_| Some("host".to_owned()),
                |item: usize| {
                    assert_ne!(item, 0, "crashed worker");
                    seen.fetch_add(1, Ordering::SeqCst);
                },
            );
        });
        let _ = done.send(outcome.is_err());
    });
    let panicked = finished
        .recv_timeout(Duration::from_secs(5))
        .expect("the other items hang: a slot was not returned");
    assert!(panicked, "the panic still reaches the caller");
    assert_eq!(completed.load(Ordering::SeqCst), 5);
}

#[test]
fn threads_are_bounded_by_the_global_limit() {
    let threads = Mutex::new(HashSet::new());
    let results = par_map_per_host(
        (0..12).collect(),
        2,
        8,
        |item| Some(format!("host{}", item % 3)),
        |item: usize| {
            threads.lock().unwrap().insert(std::thread::current().id());
            std::thread::sleep(Duration::from_millis(5));
            item
        },
    );
    assert_eq!(results, (0..12).collect::<Vec<_>>());
    let used = threads.lock().unwrap().len();
    assert!(used <= 2, "{used} threads for a global limit of 2");
}
