use std::{
    any::Any,
    collections::BTreeMap,
    num::NonZeroUsize,
    ops::Range,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{mpsc, Condvar, Mutex},
    thread,
};

struct WorkQueue {
    ready: Mutex<Option<Range<usize>>>,
    changed: Condvar,
}

impl WorkQueue {
    fn pop(&self) -> Option<usize> {
        let state = self.ready.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = self
            .changed
            .wait_while(state, |ready| ready.as_ref().is_some_and(|r| r.is_empty()))
            .unwrap_or_else(|e| e.into_inner());
        state.as_mut()?.next()
    }

    fn enqueue(&self, index: usize) {
        let mut state = self.ready.lock().unwrap_or_else(|e| e.into_inner());
        state.as_mut().expect("commit loop is active").end = index + 1;
        self.changed.notify_one();
    }
}
struct CommitSession<'a> {
    queue: &'a WorkQueue,
    undispatched: Range<usize>,
}

impl CommitSession<'_> {
    fn advance(&mut self) {
        if let Some(index) = self.undispatched.next() {
            self.queue.enqueue(index);
        }
    }
}

impl Drop for CommitSession<'_> {
    fn drop(&mut self) {
        *self.queue.ready.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.queue.changed.notify_all();
    }
}

#[derive(Debug)]
pub(super) enum ExecutionError<E> {
    Commit(E),
    Panic(Box<dyn Any + Send>),
}

pub(super) fn execute_ordered<T: Sync, R: Send, E>(
    inputs: &[T],
    jobs: NonZeroUsize,
    compute: impl Fn(usize, &T) -> R + Sync,
    mut commit: impl FnMut(usize, R) -> Result<(), E>,
) -> Result<(), ExecutionError<E>> {
    if inputs.is_empty() {
        return Ok(());
    }
    let jobs = jobs.get().min(inputs.len());
    let queue = WorkQueue {
        ready: Mutex::new(Some(0..jobs)),
        changed: Condvar::new(),
    };
    let (tx, rx) = mpsc::channel();
    thread::scope(|scope| {
        let mut session = CommitSession {
            queue: &queue,
            undispatched: jobs..inputs.len(),
        };
        for _ in 0..jobs {
            let queue = &queue;
            let tx = tx.clone();
            let compute = &compute;
            scope.spawn(move || {
                while let Some(index) = queue.pop() {
                    let result = catch_unwind(AssertUnwindSafe(|| compute(index, &inputs[index])));
                    let panicked = result.is_err();
                    if tx.send((index, result)).is_err() || panicked {
                        return;
                    }
                }
            });
        }
        drop(tx);
        let mut next_commit = 0;
        let mut pending = BTreeMap::<usize, R>::new();
        while next_commit < inputs.len() {
            let (index, result) = rx
                .recv()
                .expect("workers are alive during ordered execution");
            pending.insert(index, result.map_err(ExecutionError::Panic)?);
            while let Some(value) = pending.remove(&next_commit) {
                commit(next_commit, value).map_err(ExecutionError::Commit)?;
                next_commit += 1;
                session.advance();
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

    #[test]
    fn executor_bounds_pending_results_and_continues_after_values() {
        let jobs = NonZeroUsize::new(2).unwrap();
        let (release, blocked) = mpsc::channel();
        let blocked = Mutex::new(blocked);
        let (started, starts) = mpsc::channel();
        let (complete, done) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut order = Vec::new();
            let result = execute_ordered(
                &[0, 1, 2, 3, 4],
                jobs,
                |index, _| {
                    started.send(index).unwrap();
                    if index == 0 {
                        blocked.lock().unwrap().recv_timeout(DEADLINE).unwrap();
                        Err("track failed")
                    } else {
                        Ok(index)
                    }
                },
                |index, result| {
                    order.push((index, result));
                    Ok::<_, ()>(())
                },
            );
            complete.send((result, order)).unwrap();
        });
        let mut first = [
            starts.recv_timeout(DEADLINE).unwrap(),
            starts.recv_timeout(DEADLINE).unwrap(),
        ];
        first.sort_unstable();
        assert_eq!(first, [0, 1]);
        assert_eq!(
            starts.recv_timeout(std::time::Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        release.send(()).unwrap();
        let (result, order) = done.recv_timeout(DEADLINE).unwrap();
        worker.join().unwrap();
        result.unwrap();
        assert_eq!(
            order,
            [
                (0, Err("track failed")),
                (1, Ok(1)),
                (2, Ok(2)),
                (3, Ok(3)),
                (4, Ok(4))
            ]
        );
    }

    #[test]
    fn executor_stops_commits_after_command_error() {
        let inputs = [0, 1, 2, 3];
        let mut committed = Vec::new();
        let result = execute_ordered(
            &inputs,
            NonZeroUsize::new(4).unwrap(),
            |index, _| index,
            |_, index| {
                committed.push(index);
                if index == 1 {
                    Err("fatal")
                } else {
                    Ok(())
                }
            },
        );
        assert!(matches!(result, Err(ExecutionError::Commit("fatal"))));
        assert_eq!(committed, [0, 1]);
    }

    #[test]
    fn executor_worker_panic_is_returned_and_stops_later_commits() {
        let inputs = [0, 1, 2, 3];
        let mut committed = Vec::new();
        let result = execute_ordered(
            &inputs,
            NonZeroUsize::new(4).unwrap(),
            |index, _| {
                if index == 1 {
                    panic!("expected worker panic");
                }
                index
            },
            |_, index| {
                committed.push(index);
                Ok::<_, ()>(())
            },
        );
        let Err(ExecutionError::Panic(payload)) = result else {
            panic!("worker panic must be returned to the caller");
        };
        assert_eq!(
            payload.downcast_ref::<&str>(),
            Some(&"expected worker panic")
        );
        assert!(committed.len() <= 1);
    }

    #[test]
    fn executor_commit_panic_wakes_idle_workers() {
        let (finished, done) = mpsc::channel();
        let worker = thread::spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| {
                execute_ordered(
                    &[0, 1, 2],
                    NonZeroUsize::new(2).unwrap(),
                    |index, _| index,
                    |_, _| -> Result<(), ()> { panic!("expected commit panic") },
                )
            }));
            finished.send(result.is_err()).unwrap();
        });
        assert!(done.recv_timeout(DEADLINE).unwrap());
        worker.join().unwrap();
    }

    #[test]
    fn executor_handles_empty_and_excess_jobs() {
        let empty: [u8; 0] = [];
        execute_ordered(
            &empty,
            NonZeroUsize::new(4).unwrap(),
            |_, _| (),
            |_, _| Ok::<_, ()>(()),
        )
        .unwrap();
        let computations = AtomicUsize::new(0);
        let mut results = Vec::new();
        execute_ordered(
            &[0, 1],
            NonZeroUsize::new(8).unwrap(),
            |_, index| {
                computations.fetch_add(1, Ordering::SeqCst);
                *index
            },
            |_, index| {
                results.push(index);
                Ok::<_, ()>(())
            },
        )
        .unwrap();
        assert_eq!(computations.load(Ordering::SeqCst), 2);
        assert_eq!(results, [0, 1]);
    }
}
