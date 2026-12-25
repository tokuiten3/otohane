use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, OnceLock},
};

#[derive(Debug)]
pub struct SingleFlight<K, V> {
    entries: Mutex<BTreeMap<K, Arc<Flight<V>>>>,
}

impl<K, V> Default for SingleFlight<K, V> {
    fn default() -> Self {
        Self {
            entries: Mutex::new(BTreeMap::new()),
        }
    }
}

#[derive(Debug)]
struct Flight<V> {
    initializing: Mutex<()>,
    ready: OnceLock<Arc<V>>,
}

impl<K: Ord, V> SingleFlight<K, V> {
    pub fn get_or_try_init<E>(
        &self,
        key: K,
        init: impl FnOnce() -> Result<V, E>,
    ) -> Result<Arc<V>, E> {
        let flight = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key)
            .or_insert_with(|| {
                Arc::new(Flight {
                    initializing: Mutex::new(()),
                    ready: OnceLock::new(),
                })
            })
            .clone();
        let _guard = flight
            .initializing
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(value) = flight.ready.get() {
            return Ok(value.clone());
        }
        let value = Arc::new(init()?);
        Ok(flight.ready.get_or_init(|| value).clone())
    }

    pub fn get_ready(&self, key: &K) -> Option<Arc<V>> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)?
            .ready
            .get()
            .cloned()
    }

    pub fn values(&self) -> Vec<V>
    where
        V: Clone,
    {
        let ready: Vec<_> = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter_map(|flight| flight.ready.get().cloned())
            .collect();
        ready.into_iter().map(|value| (*value).clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc, Arc,
        },
        thread,
        time::Duration,
    };

    #[test]
    fn same_key_is_initialized_once() {
        let cache = SingleFlight::default();
        let calls = AtomicUsize::new(0);
        let barrier = std::sync::Barrier::new(8);
        let work = || {
            barrier.wait();
            cache
                .get_or_try_init(7, || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    thread::sleep(Duration::from_millis(20));
                    Ok::<_, ()>(42)
                })
                .unwrap()
        };
        thread::scope(|scope| {
            let mut threads: Vec<_> = (0..8).map(|_| scope.spawn(work)).collect();
            let first = threads.pop().unwrap().join().unwrap();
            assert!(threads
                .into_iter()
                .all(|t| Arc::ptr_eq(&first, &t.join().unwrap())));
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn different_keys_do_not_share_a_global_compute_lock() {
        let cache = SingleFlight::default();
        let barrier = std::sync::Barrier::new(2);
        let work = |key| {
            cache
                .get_or_try_init(key, || {
                    barrier.wait();
                    Ok::<_, ()>(key)
                })
                .unwrap()
        };
        thread::scope(|scope| {
            scope.spawn(|| work(0));
            work(1);
        });
    }

    #[test]
    fn failures_are_not_cached() {
        let cache = SingleFlight::<u32, u32>::default();
        let error = cache
            .get_or_try_init(1, || Err::<u32, _>(std::io::ErrorKind::PermissionDenied))
            .unwrap_err();
        assert_eq!(error, std::io::ErrorKind::PermissionDenied);
        assert_eq!(
            cache
                .get_or_try_init(1, || Ok::<_, ()>(9))
                .unwrap()
                .as_ref(),
            &9
        );
    }

    #[test]
    fn panic_releases_waiters() {
        let cache = Arc::new(SingleFlight::<u32, u32>::default());
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker = {
            let cache = cache.clone();
            thread::spawn(move || {
                let _ = cache.get_or_try_init(1, || -> Result<u32, ()> {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    panic!("expected test panic");
                });
            })
        };
        started_rx.recv().unwrap();
        let waiter = {
            let cache = cache.clone();
            thread::spawn(move || cache.get_or_try_init(1, || Ok::<_, ()>(11)).unwrap())
        };
        release_tx.send(()).unwrap();
        assert_eq!(waiter.join().unwrap().as_ref(), &11);
        assert!(worker.join().is_err());
    }
}
