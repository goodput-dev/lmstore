//! Drop events delivered more than once.
//!
//! Push sources such as Cursor deliver at least once, and exporters retry.
//! Profiles give such events an `event_uid`; the [`Deduper`] remembers the
//! most recent uids per project (a bounded window, in memory, per server
//! process) and drops repeats. Events without a uid always pass.

use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;

/// A bounded set of recently seen `(project, event_uid)` keys.
pub struct Deduper {
    capacity: usize,
    inner: Mutex<Window>,
}

#[derive(Default)]
struct Window {
    seen: HashSet<String>,
    order: VecDeque<String>,
}

impl Deduper {
    /// Remember up to `capacity` keys (0 turns deduplication off).
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            inner: Mutex::new(Window::default()),
        }
    }

    /// True the first time a key is seen within the window.
    pub fn first_time(&self, project: &str, uid: &str) -> bool {
        if self.capacity == 0 {
            return true;
        }
        let key = format!("{project}\u{1f}{uid}");
        let mut w = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if w.seen.contains(&key) {
            return false;
        }
        w.seen.insert(key.clone());
        w.order.push_back(key);
        while w.order.len() > self.capacity {
            if let Some(old) = w.order.pop_front() {
                w.seen.remove(&old);
            }
        }
        true
    }
}

impl Default for Deduper {
    /// A window of 200 000 keys.
    fn default() -> Self {
        Self::new(200_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats_are_dropped_and_window_is_bounded() {
        let d = Deduper::new(2);
        assert!(d.first_time("p", "a"));
        assert!(!d.first_time("p", "a"));
        assert!(d.first_time("q", "a"), "projects are separate");
        assert!(d.first_time("p", "b"));
        // "p/a" fell out of the window
        assert!(d.first_time("p", "a"));
        assert!(Deduper::new(0).first_time("p", "a"));
        assert!(Deduper::new(0).first_time("p", "a"));
    }
}
