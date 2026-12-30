//! The threads compiles of one kind share: a test run's files, or the programs
//! `core:eval` compiles. The two stay apart, since a thread keeps the snapshots
//! of only a few sets of imported modules at a time.
//!
//! A compile leaves the stdlib and dependency snapshots on its thread, a few
//! hundred MiB that the next one there seeds from. On the runtime's blocking
//! threads a compile lands on any of them, and in time each holds a copy. Here
//! a compile takes an idle thread before a new one starts, so a run that holds
//! a CPU permit around each has no more threads than permits.

use std::panic::resume_unwind;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread::JoinHandle;

use tokio::sync::oneshot;

use crate::COMPILER_STACK_SIZE;
use wado_host::sync::{join_in_drop, lock};

#[derive(Default)]
pub(crate) struct CompileThreads {
    idle: Mutex<Vec<Worker>>,
}

impl Drop for CompileThreads {
    fn drop(&mut self) {
        let idle = std::mem::take(self.idle.get_mut().unwrap_or_else(PoisonError::into_inner));
        // Every queue closes first, so the threads free what they hold at once.
        let ending: Vec<_> = idle.into_iter().map(Worker::abandoned).collect();
        for CompileThread { thread, .. } in ending {
            join_in_drop(thread);
        }
    }
}

impl CompileThreads {
    /// An idle thread, or a new one.
    pub(crate) fn take(&self) -> Worker {
        lock(&self.idle).pop().unwrap_or_else(Worker::spawn)
    }

    /// Leave `worker`, whose job has ended, to the next compile.
    pub(crate) fn put_back(&self, worker: Worker) {
        lock(&self.idle).push(worker);
    }

    /// What `job` returns, run on one of the threads. Its panic continues in
    /// the caller.
    pub(crate) async fn run<T: Send + 'static>(
        &self,
        job: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let worker = self.take();
        let report = worker.start(job);
        self.finish(worker, report).await
    }

    /// Run `job` on `count` threads at once, for what it leaves on each.
    pub(crate) async fn run_on_each(&self, count: usize, job: impl Fn() + Clone + Send + 'static) {
        let started: Vec<_> = (0..count)
            .map(|_| {
                let worker = self.take();
                let report = worker.start(job.clone());
                (worker, report)
            })
            .collect();
        for (worker, report) in started {
            self.finish(worker, report).await;
        }
    }

    async fn finish<T>(&self, worker: Worker, report: oneshot::Receiver<T>) -> T {
        match report.await {
            Ok(value) => {
                self.put_back(worker);
                value
            }
            Err(_unsent) => worker.resume_panic(),
        }
    }
}

/// A thread that compiles what its queue hands it, one compile at a time.
pub(crate) struct Worker {
    jobs: mpsc::Sender<Box<dyn FnOnce() + Send>>,
    thread: CompileThread,
}

impl Worker {
    fn spawn() -> Self {
        let (jobs, queue) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let panicked = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&panicked);
        let thread = std::thread::Builder::new()
            .name("wado-compile".to_string())
            .stack_size(COMPILER_STACK_SIZE)
            .spawn(move || {
                let _flag = PanicFlag(flag);
                for job in queue {
                    job();
                }
            })
            .expect("spawning a compile thread");
        Self {
            jobs,
            thread: CompileThread { thread, panicked },
        }
    }

    /// Start `job`, and report what it returns on the returned channel. A panic
    /// drops the sender unsent.
    pub(crate) fn start<T: Send + 'static>(
        &self,
        job: impl FnOnce() -> T + Send + 'static,
    ) -> oneshot::Receiver<T> {
        let (report, reported) = oneshot::channel();
        self.jobs
            .send(Box::new(move || {
                // Whoever stopped waiting drops the outcome.
                let _ = report.send(job());
            }))
            .expect("an idle compile thread takes jobs");
        reported
    }

    /// Continue, in the caller, the panic that ended this thread's job.
    pub(crate) fn resume_panic(self) -> ! {
        resume_unwind(
            self.thread
                .thread
                .join()
                .expect_err("only a panic ends the compile thread unreported"),
        )
    }

    /// The thread alone, which closing its queue ends once its job does.
    pub(crate) fn abandoned(self) -> CompileThread {
        self.thread
    }
}

/// A compile's thread, and whether a panic is unwinding out of it.
pub(crate) struct CompileThread {
    pub(crate) thread: JoinHandle<()>,
    panicked: Arc<AtomicBool>,
}

impl CompileThread {
    /// Whether joining it now waits at most for the end of an unwind.
    pub(crate) fn has_ended(&self) -> bool {
        self.thread.is_finished() || self.panicked.load(Ordering::Acquire)
    }
}

/// Raised as a panic unwinds out of the thread that holds it.
struct PanicFlag(Arc<AtomicBool>);

impl Drop for PanicFlag {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::thread::{ThreadId, current};

    use super::*;
    use wado_compiler::hashmap::IndexSet;
    use wado_host::sync::current_thread_runtime;

    #[test]
    fn a_job_takes_a_thread_an_earlier_one_left() {
        let threads = CompileThreads::default();
        let ran_on: IndexSet<ThreadId> = current_thread_runtime().block_on(async {
            let mut ran_on = IndexSet::default();
            for _ in 0..8 {
                ran_on.insert(threads.run(|| current().id()).await);
            }
            ran_on
        });
        assert_eq!(ran_on.len(), 1);
    }

    #[test]
    fn a_warmed_thread_is_the_one_a_job_takes() {
        let threads = CompileThreads::default();
        current_thread_runtime().block_on(async {
            let (seen, warmed) = mpsc::channel();
            threads
                .run_on_each(3, move || seen.send(current().id()).expect("a listener"))
                .await;
            let warmed: IndexSet<ThreadId> = warmed.iter().collect();
            assert_eq!(warmed.len(), 3);
            assert!(warmed.contains(&threads.run(|| current().id()).await));
        });
    }

    #[test]
    #[should_panic(expected = "from the job")]
    fn a_jobs_panic_continues_in_the_caller() {
        let threads = CompileThreads::default();
        current_thread_runtime().block_on(threads.run(|| panic!("from the job")));
    }
}
