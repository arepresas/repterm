//! Bounded background workers for non-PTY work.
//!
//! Git status probes, branch loading and diff generation share one dedicated
//! worker (`SingleWorker`) with a bounded queue. Other short background jobs
//! (chat requests, model discovery, panel refreshes and project environment
//! loading) share a bounded pool. Submitting when the queue is full returns
//! [`JobError::QueueFull`] immediately instead of creating another OS thread.
//!
//! Limits are explicit and documented in `docs/ARCHITECTURE.md`:
//! - Git: [`GIT_QUEUE_CAPACITY`] queued jobs and one worker thread.
//! - Other short tasks: [`TASK_WORKERS`] worker threads and
//!   [`TASK_QUEUE_CAPACITY`] queued jobs.
//!
//! Shell and PTY jobs never use these workers. Jobs carry a cancellation flag;
//! queued jobs whose flag is set are skipped, and UI polling layers discard
//! results that no longer match the active picker, directory, or request.
//! Shutting down rejects new work and cancels and discards queued jobs;
//! running jobs are left on detached threads so a blocked external command
//! cannot prevent process exit.

use std::collections::VecDeque;
use std::fmt;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

/// Maximum number of worker threads for general non-PTY background jobs.
pub const TASK_WORKERS: usize = 4;
/// Maximum number of queued jobs waiting for a general worker.
pub const TASK_QUEUE_CAPACITY: usize = 16;
/// Maximum number of queued jobs waiting for the single Git worker.
pub const GIT_QUEUE_CAPACITY: usize = 8;

/// Shared cancellation flag passed to a background job.
pub type CancelFlag = Arc<AtomicBool>;

/// Reason a background job could not be queued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobError {
    QueueFull,
    Shutdown,
}

impl fmt::Display for JobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::QueueFull => f.write_str("background job queue is full"),
            Self::Shutdown => f.write_str("background workers are shutting down"),
        }
    }
}

impl std::error::Error for JobError {}

/// Handle to a submitted job's cancellation flag.
pub struct JobHandle {
    cancel: CancelFlag,
}

impl JobHandle {
    /// Clones the cancellation flag so a cooperating job can observe it.
    pub fn flag(&self) -> CancelFlag {
        Arc::clone(&self.cancel)
    }

    /// Requests cancellation. Queued jobs are skipped before running; running
    /// jobs decide how quickly they observe the flag.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
}

struct QueuedJob {
    cancel: CancelFlag,
    run: Box<dyn FnOnce(CancelFlag) + Send + 'static>,
}

#[derive(Default)]
struct PoolState {
    queue: VecDeque<QueuedJob>,
    shutting_down: bool,
}

struct PoolShared {
    state: Mutex<PoolState>,
    ready: Condvar,
    capacity: usize,
}

impl PoolShared {
    fn lock(&self) -> std::sync::MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(|err| err.into_inner())
    }
}

fn worker_loop(shared: Arc<PoolShared>) {
    loop {
        let job = {
            let mut state = shared.lock();
            loop {
                if state.shutting_down {
                    // Shutdown already discarded the queue; make sure no job
                    // is left behind if a worker raced with it.
                    state.queue.clear();
                    return;
                }
                if let Some(job) = state.queue.pop_front() {
                    break job;
                }
                state = shared
                    .ready
                    .wait(state)
                    .unwrap_or_else(|err| err.into_inner());
            }
        };
        let QueuedJob { cancel, run } = job;
        if cancel.load(Ordering::SeqCst) {
            continue;
        }
        if std::panic::catch_unwind(AssertUnwindSafe(move || run(cancel))).is_err() {
            log::error!("background job panicked");
        }
    }
}

/// A fixed-size pool of worker threads with a bounded job queue.
pub struct JobPool {
    shared: Arc<PoolShared>,
    workers: Vec<thread::JoinHandle<()>>,
}

impl JobPool {
    /// Creates `workers` worker threads and a queue bounded by
    /// `queue_capacity` waiting jobs (running jobs are not counted).
    pub fn new(name: &str, workers: usize, queue_capacity: usize) -> Self {
        assert!(workers > 0, "a background pool needs at least one worker");
        let shared = Arc::new(PoolShared {
            state: Mutex::new(PoolState::default()),
            ready: Condvar::new(),
            capacity: queue_capacity,
        });
        let mut handles = Vec::with_capacity(workers);
        for index in 0..workers {
            let thread_name = if workers == 1 {
                name.to_owned()
            } else {
                format!("{name}-{}", index + 1)
            };
            let worker_shared = Arc::clone(&shared);
            let handle = thread::Builder::new()
                .name(thread_name)
                .spawn(move || worker_loop(worker_shared))
                .expect("spawn background worker");
            handles.push(handle);
        }
        Self {
            shared,
            workers: handles,
        }
    }

    /// Queues a job without blocking. Returns [`JobError::QueueFull`] when the
    /// bounded queue is saturated and [`JobError::Shutdown`] after shutdown.
    pub fn submit<F>(&self, job: F) -> Result<JobHandle, JobError>
    where
        F: FnOnce(CancelFlag) + Send + 'static,
    {
        let mut state = self.shared.lock();
        if state.shutting_down {
            return Err(JobError::Shutdown);
        }
        if state.queue.len() >= self.shared.capacity {
            return Err(JobError::QueueFull);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        state.queue.push_back(QueuedJob {
            cancel: Arc::clone(&cancel),
            run: Box::new(job),
        });
        self.shared.ready.notify_one();
        Ok(JobHandle { cancel })
    }

    /// Rejects new jobs and discards queued ones. Running jobs are detached so
    /// shutdown itself never waits on a blocked external command.
    pub fn shutdown(&self) {
        let dropped = {
            let mut state = self.shared.lock();
            if state.shutting_down {
                return;
            }
            state.shutting_down = true;
            let dropped = std::mem::take(&mut state.queue);
            self.shared.ready.notify_all();
            dropped
        };
        for job in dropped {
            job.cancel.store(true, Ordering::SeqCst);
            drop(job);
        }
    }
}

impl Drop for JobPool {
    fn drop(&mut self) {
        self.shutdown();
        // Handles are dropped, detaching workers that are still finishing an
        // in-flight external command instead of blocking process exit.
        self.workers.clear();
    }
}

/// One dedicated worker thread with a bounded queue, used for Git work.
pub struct SingleWorker {
    pool: JobPool,
}

impl SingleWorker {
    pub fn new(name: &str, queue_capacity: usize) -> Self {
        Self {
            pool: JobPool::new(name, 1, queue_capacity),
        }
    }

    pub fn submit<F>(&self, job: F) -> Result<JobHandle, JobError>
    where
        F: FnOnce(CancelFlag) + Send + 'static,
    {
        self.pool.submit(job)
    }

    pub fn shutdown(&self) {
        self.pool.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn recv_with_timeout<T>(rx: &mpsc::Receiver<T>) -> T {
        rx.recv_timeout(Duration::from_secs(2))
            .expect("timed out waiting for background job")
    }

    #[test]
    fn normal_jobs_complete_on_bounded_workers() {
        let pool = JobPool::new("test-jobs", 2, 8);
        let (tx, rx) = mpsc::channel();
        for value in 0..4 {
            let tx = tx.clone();
            pool.submit(move |_| {
                tx.send(value * 2).expect("send result");
            })
            .expect("queue has room");
        }
        drop(tx);
        let mut results: Vec<i32> = (0..4).map(|_| recv_with_timeout(&rx)).collect();
        results.sort();
        assert_eq!(results, vec![0, 2, 4, 6]);
    }

    #[test]
    fn queue_saturation_is_rejected_without_spawning_more_threads() {
        let pool = JobPool::new("test-full", 1, 1);
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (_done_tx, done_rx) = mpsc::channel::<()>();
        pool.submit(move |_| {
            let _ = started_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(2));
        })
        .expect("first job starts");
        recv_with_timeout(&started_rx);

        let (_queued_tx, queued_rx) = mpsc::channel::<()>();
        pool.submit(move |_| {
            let _ = _queued_tx.send(());
        })
        .expect("queue has one slot");

        let rejected = pool.submit(|_| {});
        assert!(matches!(rejected, Err(JobError::QueueFull)));

        release_tx.send(()).expect("release running job");
        recv_with_timeout(&queued_rx);
        assert!(done_rx.try_recv().is_err());
    }

    #[test]
    fn cancelled_queued_job_is_skipped_and_running_job_observes_flag() {
        let pool = JobPool::new("test-cancel", 1, 2);
        let (started_tx, started_rx) = mpsc::channel();
        let (observed_tx, observed_rx) = mpsc::channel::<()>();
        let running = pool
            .submit(move |cancel| {
                let _ = started_tx.send(());
                while !cancel.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(5));
                }
                let _ = observed_tx.send(());
            })
            .expect("running job queued");
        recv_with_timeout(&started_rx);

        let (skipped_tx, skipped_rx) = mpsc::channel::<()>();
        let queued = pool
            .submit(move |_| {
                let _ = skipped_tx.send(());
            })
            .expect("queued job");
        queued.cancel();

        let (marker_tx, marker_rx) = mpsc::channel::<()>();
        pool.submit(move |_| {
            let _ = marker_tx.send(());
        })
        .expect("marker job");

        running.cancel();
        recv_with_timeout(&observed_rx);
        recv_with_timeout(&marker_rx);
        assert!(skipped_rx.try_recv().is_err());
        assert!(running.is_cancelled());
    }

    #[test]
    fn shutdown_rejects_new_jobs_and_returns_while_a_job_is_blocked() {
        let worker = SingleWorker::new("test-shutdown", 2);
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        worker
            .submit(move |_| {
                let _ = started_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(2));
            })
            .expect("blocked job queued");
        recv_with_timeout(&started_rx);

        let (queued_tx, queued_rx) = mpsc::channel::<()>();
        let queued = worker
            .submit(move |_| {
                let _ = queued_tx.send(());
            })
            .expect("queued job accepted");
        worker.shutdown();
        assert!(matches!(worker.submit(|_| {}), Err(JobError::Shutdown)));
        assert!(queued.is_cancelled());
        assert!(queued_rx.recv_timeout(Duration::from_millis(50)).is_err());

        release_tx.send(()).expect("release blocked job");
    }
}
