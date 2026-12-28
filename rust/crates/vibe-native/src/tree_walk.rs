//! A bounded worker pool over a tree that is discovered while it is processed.
//!
//! Directory trees do not fit a pre-split job list: the subdirectories are only
//! known once their parent has been read, and one `node_modules` entry can hold
//! as many files as all the others together. Here every visited node pushes its
//! children onto one shared stack, so idle workers always pick up whatever is
//! left, wherever in the tree it is.

use std::io;
use std::sync::{Condvar, Mutex, MutexGuard};

struct State<T> {
    pending: Vec<T>,
    /// Nodes popped but not finished; they may still push children.
    active: usize,
    error: Option<io::Error>,
}

struct Shared<T> {
    state: Mutex<State<T>>,
    changed: Condvar,
}

impl<T> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, State<T>> {
        // Poisoning is irrelevant: a panicking `visit` never holds the lock, and
        // `Finish` still has to run while such a panic unwinds.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Next node, or `None` once the tree is exhausted or a visit failed.
    fn next(&self) -> Option<T> {
        let mut state = self.lock();
        loop {
            if state.error.is_some() {
                return None;
            }
            if let Some(node) = state.pending.pop() {
                state.active += 1;
                return Some(node);
            }
            if state.active == 0 {
                return None;
            }
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Marks one node finished on drop, so a panicking `visit` wakes the other
/// workers instead of leaving them waiting for children that never come.
struct Finish<'a, T> {
    shared: &'a Shared<T>,
    children: Vec<T>,
    error: Option<io::Error>,
}

impl<T> Drop for Finish<'_, T> {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.pending.append(&mut self.children);
        state.active -= 1;
        if state.error.is_none() {
            state.error = self.error.take();
        }
        drop(state);
        self.shared.changed.notify_all();
    }
}

/// Visit `root` and everything `visit` discovers below it, on up to `workers`
/// threads, returning the first error.
///
/// `visit` receives one node and pushes that node's children. A parent is always
/// visited before its children; siblings run in no particular order. After an
/// error no further node is started.
pub fn visit_tree<T: Send>(
    root: T,
    workers: usize,
    visit: impl Fn(T, &mut Vec<T>) -> io::Result<()> + Sync,
) -> io::Result<()> {
    let shared = Shared {
        state: Mutex::new(State {
            pending: vec![root],
            active: 0,
            error: None,
        }),
        changed: Condvar::new(),
    };
    let work = || {
        while let Some(node) = shared.next() {
            let mut finish = Finish {
                shared: &shared,
                children: Vec::new(),
                error: None,
            };
            finish.error = visit(node, &mut finish.children).err();
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..workers {
            scope.spawn(work);
        }
        // The calling thread is a worker too, so `workers == 1` spawns nothing.
        work();
    });
    let error = shared.lock().error.take();
    error.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A complete binary tree, each node encoded as (depth, id).
    fn binary(
        (depth, id): (u32, usize),
        children: &mut Vec<(u32, usize)>,
        seen: &Mutex<Vec<usize>>,
    ) {
        seen.lock().unwrap().push(id);
        if depth > 0 {
            children.push((depth - 1, id * 2));
            children.push((depth - 1, id * 2 + 1));
        }
    }

    #[test]
    fn every_node_is_visited_exactly_once() {
        for workers in [1, 2, 8] {
            let seen = Mutex::new(vec![]);
            visit_tree((10, 1), workers, |node, children| {
                binary(node, children, &seen);
                Ok(())
            })
            .unwrap();
            let mut seen = seen.into_inner().unwrap();
            seen.sort_unstable();
            assert_eq!(seen, (1..2048).collect::<Vec<_>>(), "workers={workers}");
        }
    }

    #[test]
    fn the_first_error_stops_the_walk_and_is_returned() {
        let visited = AtomicUsize::new(0);
        let error = visit_tree(0usize, 4, |node, children| {
            visited.fetch_add(1, Ordering::Relaxed);
            if node == 5 {
                return Err(io::Error::other("node 5"));
            }
            children.push(node + 1);
            Ok(())
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "node 5");
        assert_eq!(visited.into_inner(), 6, "nothing runs after the failure");
    }

    #[test]
    fn a_panicking_visit_does_not_leave_the_other_workers_waiting() {
        let result = std::panic::catch_unwind(|| {
            visit_tree(0, 4, |_, _| -> io::Result<()> { panic!("visit") })
        });
        assert!(result.is_err());
    }
}
