//! The units a job has taken on. A job holds its unit's lock while it starts
//! what the unit needs, which takes those units' locks: units that need each
//! other would have it wait for itself, or two jobs for each other, for good.

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::{Arc, Mutex};

use tokio::sync::{Mutex as Lock, OwnedMutexGuard};

tokio::task_local! {
    static HELD: BTreeSet<String>;
}

/// Whether the running job has taken on `id`.
pub(super) fn is_held(id: &str) -> bool {
    HELD.try_with(|h| h.contains(id)).unwrap_or(false)
}

/// How many units the running job has taken on, one for the other.
pub(super) fn depth() -> usize {
    HELD.try_with(BTreeSet::len).unwrap_or(0)
}

/// Run `f` as a part of the job that has taken on `id` too.
pub(super) async fn holding<F: Future>(id: &str, f: F) -> F::Output {
    let mut held = HELD.try_with(Clone::clone).unwrap_or_default();
    held.insert(id.to_string());
    HELD.scope(held, f).await
}

/// The jobs that wait for a unit's lock: what they hold, what they wait for.
#[derive(Default)]
pub struct Waits(Mutex<Vec<(Arc<BTreeSet<String>>, String)>>);

impl Waits {
    /// The lock of `id`; None if the job that has it waits, itself or through
    /// others, for a unit of this job.
    pub(super) async fn lock(&self, id: &str, lock: Arc<Lock<()>>) -> Option<OwnedMutexGuard<()>> {
        if let Ok(guard) = lock.clone().try_lock_owned() {
            return Some(guard);
        }
        let held = Arc::new(HELD.try_with(Clone::clone).unwrap_or_default());
        {
            let mut waits = self.0.lock().unwrap();
            if closes_circle(&waits, &held, id) {
                return None;
            }
            waits.push((held.clone(), id.to_string()));
        }
        let _entry = Entry(self, held);
        Some(lock.lock_owned().await)
    }
}

/// Whether a job with `held` waiting for `id` would wait for itself.
fn closes_circle(
    waits: &[(Arc<BTreeSet<String>>, String)],
    held: &BTreeSet<String>,
    id: &str,
) -> bool {
    let mut todo = vec![id];
    let mut seen = BTreeSet::new();
    while let Some(w) = todo.pop() {
        if held.contains(w) {
            return true;
        }
        if seen.insert(w) {
            let next = waits.iter().filter(|(h, _)| h.contains(w));
            todo.extend(next.map(|(_, wanted)| wanted.as_str()));
        }
    }
    false
}

/// A waiting job's entry, for as long as it waits.
struct Entry<'a>(&'a Waits, Arc<BTreeSet<String>>);

impl Drop for Entry<'_> {
    fn drop(&mut self) {
        let mut waits = self.0 .0.lock().unwrap();
        waits.retain(|(h, _)| !Arc::ptr_eq(h, &self.1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn jobs_that_need_each_other_end() {
        let waits = Arc::new(Waits::default());
        let (a, b) = (Arc::new(Lock::new(())), Arc::new(Lock::new(())));
        let job = |own: &'static str, first: Arc<Lock<()>>, other: &'static str, then| {
            let waits = waits.clone();
            async move {
                let _own = waits.lock(own, first).await.unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                holding(own, async {
                    assert!(is_held(own) && !is_held(other));
                    waits.lock(other, then).await.is_some()
                })
                .await
            }
        };
        let both = async {
            tokio::join!(
                job("a", a.clone(), "b", b.clone()),
                job("b", b.clone(), "a", a.clone())
            )
        };
        let (x, y) = tokio::time::timeout(std::time::Duration::from_secs(5), both)
            .await
            .expect("they wait for each other");
        // The one that would have closed the circle goes on without the lock.
        assert!(x != y);
        assert!(waits.0.lock().unwrap().is_empty());
        assert!(!is_held("a"));
    }

    #[test]
    fn a_circle_is_found_through_others() {
        let set = |l: &[&str]| Arc::new(l.iter().map(|s| s.to_string()).collect());
        let waits = [(set(&["b"]), "c".to_string()), (set(&["c"]), "a".into())];
        assert!(closes_circle(&waits, &set(&["a"]), "b"));
        assert!(!closes_circle(&waits, &set(&["x"]), "b"));
    }
}
