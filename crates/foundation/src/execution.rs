//! Lock order: observation turn → persistent cache key lock → inference
//! permit.  A holder of a later item never waits for an earlier one.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    num::NonZeroUsize,
    rc::Rc,
    sync::{Arc, Condvar, Mutex, OnceLock},
};

#[derive(Debug)]
pub struct Semaphore {
    available: Mutex<usize>,
    changed: Condvar,
}

impl Semaphore {
    pub fn new(capacity: NonZeroUsize) -> Self {
        Self {
            available: Mutex::new(capacity.get()),
            changed: Condvar::new(),
        }
    }

    pub fn acquire(&self) -> SemaphorePermit<'_> {
        let available = self.available.lock().unwrap_or_else(|e| e.into_inner());
        let mut available = self
            .changed
            .wait_while(available, |n| *n == 0)
            .unwrap_or_else(|e| e.into_inner());
        *available -= 1;
        SemaphorePermit { semaphore: self }
    }

    fn release(&self) {
        let mut available = self.available.lock().unwrap_or_else(|e| e.into_inner());
        *available += 1;
        self.changed.notify_one();
    }
}

pub struct SemaphorePermit<'a> {
    semaphore: &'a Semaphore,
}

impl Drop for SemaphorePermit<'_> {
    fn drop(&mut self) {
        self.semaphore.release();
    }
}

static CLOUD_INFERENCE: OnceLock<Semaphore> = OnceLock::new();

pub fn cloud_inference_permit() -> SemaphorePermit<'static> {
    CLOUD_INFERENCE
        .get_or_init(|| Semaphore::new(NonZeroUsize::new(2).expect("two")))
        .acquire()
}

#[derive(Debug, Default)]
struct ObservationState {
    next: usize,
    completed: BTreeSet<usize>,
}

#[derive(Debug, Default)]
pub struct ObservationOrder {
    predecessors: Option<Vec<Vec<usize>>>,
    state: Mutex<ObservationState>,
    changed: Condvar,
}

impl ObservationOrder {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    pub fn by_sources<K: Ord>(sources: &[BTreeSet<K>]) -> Arc<Self> {
        let predecessors = sources
            .iter()
            .enumerate()
            .map(|(index, current)| {
                sources[..index]
                    .iter()
                    .enumerate()
                    .filter_map(|(earlier, sources)| {
                        (!current.is_disjoint(sources)).then_some(earlier)
                    })
                    .collect()
            })
            .collect();
        Arc::new(Self {
            predecessors: Some(predecessors),
            ..Self::default()
        })
    }

    fn wait(&self, index: usize) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let _state = self
            .changed
            .wait_while(state, |state| match &self.predecessors {
                Some(predecessors) => predecessors[index]
                    .iter()
                    .any(|earlier| *earlier >= state.next && !state.completed.contains(earlier)),
                None => index > state.next,
            })
            .unwrap_or_else(|e| e.into_inner());
    }

    fn complete(&self, index: usize) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if index < state.next || !state.completed.insert(index) {
            return;
        }
        loop {
            let next = state.next;
            if !state.completed.remove(&next) {
                break;
            }
            state.next = next + 1;
        }
        drop(state);
        self.changed.notify_all();
    }
}

#[derive(Clone, Copy)]
enum ObservationPhase {
    Pending,
    Active(usize),
    Complete,
}

struct TrackBinding {
    order: Arc<ObservationOrder>,
    index: usize,
    phase: Cell<ObservationPhase>,
}

impl TrackBinding {
    fn complete(&self) {
        self.phase.set(ObservationPhase::Complete);
        self.order.complete(self.index);
    }
}

thread_local! {
    static CURRENT_TRACK: RefCell<Vec<Rc<TrackBinding>>> = const { RefCell::new(Vec::new()) };
}

pub fn track_observation_guard(
    order: &Arc<ObservationOrder>,
    index: usize,
) -> TrackObservationGuard {
    let binding = Rc::new(TrackBinding {
        order: Arc::clone(order),
        index,
        phase: Cell::new(ObservationPhase::Pending),
    });
    CURRENT_TRACK.with(|tracks| tracks.borrow_mut().push(Rc::clone(&binding)));
    TrackObservationGuard { binding }
}

pub struct TrackObservationGuard {
    binding: Rc<TrackBinding>,
}

impl Drop for TrackObservationGuard {
    fn drop(&mut self) {
        CURRENT_TRACK.with(|tracks| {
            tracks
                .borrow_mut()
                .retain(|track| !Rc::ptr_eq(track, &self.binding))
        });
        if matches!(self.binding.phase.get(), ObservationPhase::Pending) {
            self.binding.complete();
        }
    }
}

/// Waits for earlier conflicting tracks and opens this track's observation
/// interval. Nested turns share the interval. Once closed, the track has no
/// further turn. Outside a bound track this returns `None`.
#[must_use = "the observation turn ends when the returned guard is dropped"]
pub fn observation_turn() -> Option<ObservationTurn> {
    let binding = CURRENT_TRACK.with(|tracks| tracks.borrow().last().cloned())?;
    let depth = match binding.phase.get() {
        ObservationPhase::Pending => {
            binding.order.wait(binding.index);
            1
        }
        ObservationPhase::Active(depth) => depth + 1,
        ObservationPhase::Complete => return None,
    };
    binding.phase.set(ObservationPhase::Active(depth));
    Some(ObservationTurn { binding })
}

pub struct ObservationTurn {
    binding: Rc<TrackBinding>,
}

impl Drop for ObservationTurn {
    fn drop(&mut self) {
        match self.binding.phase.get() {
            ObservationPhase::Active(depth) if depth > 1 => {
                self.binding.phase.set(ObservationPhase::Active(depth - 1));
            }
            _ => self.binding.complete(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, thread, time::Duration};

    #[test]
    fn semaphore_limits_concurrent_permits() {
        let semaphore = Arc::new(Semaphore::new(NonZeroUsize::new(1).unwrap()));
        let first = semaphore.acquire();
        let (tx, rx) = mpsc::channel();
        let worker = semaphore.clone();
        thread::spawn(move || {
            let _permit = worker.acquire();
            tx.send(()).unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_millis(30)).is_err());
        drop(first);
        rx.recv_timeout(Duration::from_secs(1)).unwrap();
    }

    #[test]
    fn observation_order_advances_past_unused_tracks() {
        let order = ObservationOrder::new();
        let (tx, rx) = mpsc::channel();
        let worker = Arc::clone(&order);
        let second = thread::spawn(move || {
            let _guard = track_observation_guard(&worker, 1);
            tx.send(()).unwrap();
            drop(observation_turn().expect("bound track"));
            tx.send(()).unwrap();
        });
        rx.recv_timeout(Duration::from_secs(1)).unwrap();
        drop(track_observation_guard(&order, 0));
        rx.recv_timeout(Duration::from_secs(1)).unwrap();
        second.join().unwrap();
    }

    #[test]
    fn observation_turn_releases_the_next_track_before_the_track_ends() {
        let order = ObservationOrder::new();
        let _first = track_observation_guard(&order, 0);
        let (tx, rx) = mpsc::channel();
        let worker = Arc::clone(&order);
        let second = thread::spawn(move || {
            let _guard = track_observation_guard(&worker, 1);
            let _turn = observation_turn().expect("bound track");
            tx.send(()).unwrap();
        });
        let turn = observation_turn().expect("bound track");
        assert!(rx.recv_timeout(Duration::from_millis(30)).is_err());
        drop(turn);
        assert!(observation_turn().is_none());
        rx.recv_timeout(Duration::from_secs(1)).unwrap();
        second.join().unwrap();
    }

    #[test]
    fn nested_turns_hold_the_next_track_until_the_outermost_turn_ends() {
        let order = ObservationOrder::new();
        let _first = track_observation_guard(&order, 0);
        let (tx, rx) = mpsc::channel();
        let worker = Arc::clone(&order);
        let second = thread::spawn(move || {
            let _guard = track_observation_guard(&worker, 1);
            let _turn = observation_turn().expect("bound track");
            tx.send(()).unwrap();
        });
        let outer = observation_turn().expect("bound track");
        for _ in 0..2 {
            drop(observation_turn().expect("bound track"));
            assert!(rx.recv_timeout(Duration::from_millis(30)).is_err());
        }
        drop(outer);
        rx.recv_timeout(Duration::from_secs(1)).unwrap();
        second.join().unwrap();
    }

    #[test]
    fn independent_orders_do_not_interfere_and_bindings_nest() {
        let outer = ObservationOrder::new();
        let inner = ObservationOrder::new();
        let outer_guard = track_observation_guard(&outer, 0);
        let (tx, rx) = mpsc::channel();
        let worker = Arc::clone(&outer);
        let next = thread::spawn(move || {
            let _guard = track_observation_guard(&worker, 1);
            tx.send("waiting").unwrap();
            let _turn = observation_turn().expect("bound next track");
            tx.send("observing").unwrap();
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), "waiting");

        let turn = {
            let inner_guard = track_observation_guard(&inner, 0);
            let inner_turn = observation_turn().expect("inner binding");
            drop(inner_guard);
            let outer_turn = observation_turn().expect("restored outer binding");
            drop(inner_turn);
            outer_turn
        };
        drop(outer_guard);
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(30)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        drop(turn);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            "observing"
        );
        next.join().unwrap();
        assert!(observation_turn().is_none());
    }
}
