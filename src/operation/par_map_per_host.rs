use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Condvar, Mutex};

/// The unclaimed items of one host (or of the hostless items), in input order,
/// with the number running and the most that may run.
struct Group {
    waiting: VecDeque<usize>,
    active: usize,
    limit: usize,
}

/// Applies `f` to each item across scoped worker threads, bounding concurrency
/// both globally (`global_limit`, the `--jobs` ceiling) and per host
/// (`per_host_limit`). Items are keyed by `host_of`; `None` means no parseable
/// host (local) and is bounded only by the global ceiling. Different hosts run
/// concurrently, and results preserve input order. At most `global_limit`
/// threads are started. A panic in `f` gives back its slot, lets the other
/// items run, and then reaches the caller. `f` runs on workers, so anything it
/// borrows (sink, backend, workspace root) must be `Sync`.
pub fn par_map_per_host<T, R, K, F>(
    items: Vec<T>,
    global_limit: usize,
    per_host_limit: usize,
    host_of: K,
    f: F,
) -> Vec<R>
where
    T: Send,
    R: Send,
    K: Fn(&T) -> Option<String>,
    F: Fn(T) -> R + Sync,
{
    let count = items.len();
    let workers = count.min(global_limit.max(1));
    let mut grouped: HashMap<Option<String>, VecDeque<usize>> = HashMap::new();
    for (index, item) in items.iter().enumerate() {
        grouped.entry(host_of(item)).or_default().push_back(index);
    }
    let groups: Mutex<Vec<Group>> = Mutex::new(
        grouped
            .into_iter()
            .map(|(host, waiting)| Group {
                waiting,
                active: 0,
                // Local items are bounded only by the global ceiling.
                limit: if host.is_some() {
                    per_host_limit.max(1)
                } else {
                    workers
                },
            })
            .collect(),
    );
    let freed = Condvar::new();
    let slots: Vec<Mutex<Option<T>>> = items
        .into_iter()
        .map(|item| Mutex::new(Some(item)))
        .collect();
    let results: Vec<Mutex<Option<R>>> = (0..count).map(|_| Mutex::new(None)).collect();
    let crash = Mutex::new(None);

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while let Some((group, index)) = claim(&groups, &freed) {
                    let item = slots[index]
                        .lock()
                        .expect("par_map slot poisoned")
                        .take()
                        .expect("each item is taken once");
                    match catch_unwind(AssertUnwindSafe(|| f(item))) {
                        Ok(result) => {
                            *results[index].lock().expect("par_map result poisoned") = Some(result);
                        }
                        Err(panic) => {
                            crash
                                .lock()
                                .expect("par_map panic poisoned")
                                .get_or_insert(panic);
                        }
                    }
                    groups.lock().expect("par_map queue poisoned")[group].active -= 1;
                    freed.notify_all();
                }
            });
        }
    });

    if let Some(panic) = crash.into_inner().expect("par_map panic poisoned") {
        resume_unwind(panic);
    }
    results
        .into_iter()
        .map(|cell| {
            cell.into_inner()
                .expect("par_map result poisoned")
                .expect("every index produces a result")
        })
        .collect()
}

/// Take the earliest waiting item whose host has a free slot, waiting for one if
/// every such host is full. `None` once nothing is waiting.
fn claim(groups: &Mutex<Vec<Group>>, freed: &Condvar) -> Option<(usize, usize)> {
    let mut queue = groups.lock().expect("par_map queue poisoned");
    loop {
        if queue.iter().all(|group| group.waiting.is_empty()) {
            return None;
        }
        let ready = queue
            .iter()
            .enumerate()
            .filter(|(_, group)| group.active < group.limit)
            .filter_map(|(at, group)| group.waiting.front().map(|&index| (index, at)))
            .min();
        if let Some((index, at)) = ready {
            queue[at].waiting.pop_front();
            queue[at].active += 1;
            return Some((at, index));
        }
        queue = freed.wait(queue).expect("par_map queue poisoned");
    }
}

cfg_if::cfg_if! {
    if #[cfg(test)] {
        mod tests;
    }
}
