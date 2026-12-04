//! Doing the same thing to many items on a few threads at once, so that
//! asking a service about each doesn't ask it everything at the same time.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

/// How many requests to a service may be under way at once: enough to be
/// quick, few enough that it doesn't turn them away for asking too fast.
pub const REQUESTS: usize = 4;

/// `work` done on each of `items`, on at most `workers` threads, the
/// results in the items' order. One that panics gives `None`.
pub fn map<T, R, F>(items: &[T], workers: usize, work: F) -> Vec<Option<R>>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    let next = AtomicUsize::new(0);
    let workers = workers.clamp(1, items.len().max(1));
    let done: Vec<Vec<(usize, R)>> = thread::scope(|scope| {
        let threads: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(i) else {
                            return done;
                        };
                        done.push((i, work(item)));
                    }
                })
            })
            .collect();
        // A thread that panicked loses the items it had done.
        threads.into_iter().filter_map(|t| t.join().ok()).collect()
    });
    let mut results: Vec<Option<R>> = items.iter().map(|_| None).collect();
    for (i, result) in done.into_iter().flatten() {
        results[i] = Some(result);
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn keeps_the_order() {
        let items: Vec<u64> = (0..50).collect();
        let doubled = map(&items, REQUESTS, |&n| {
            // Later items finish first.
            thread::sleep(Duration::from_millis(50 - n));
            n * 2
        });
        let expected: Vec<Option<u64>> = items.iter().map(|n| Some(n * 2)).collect();
        assert_eq!(doubled, expected);
    }

    #[test]
    fn runs_at_most_so_many_at_once() {
        let (running, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let items: Vec<usize> = (0..40).collect();
        map(&items, 3, |_| {
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            most.fetch_max(now, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(5));
            running.fetch_sub(1, Ordering::SeqCst);
        });
        let most = most.load(Ordering::SeqCst);
        assert!((1..=3).contains(&most), "{most} at once");
    }

    #[test]
    fn handles_no_items() {
        let none: Vec<Option<u8>> = map(&[] as &[u8], REQUESTS, |&n| n);
        assert!(none.is_empty());
        assert_eq!(map(&[7], 0, |&n| n + 1), vec![Some(8)]);
    }
}
