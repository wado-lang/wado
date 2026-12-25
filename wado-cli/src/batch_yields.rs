//! Runs a store's event loop through several of its yields in one executor
//! poll.
//!
//! wasmtime yields to the executor before it starts each call the host makes
//! into a guest. A worker that returned to tokio at each of those would switch
//! between tasks once per request, and lose the cache every time. A guest
//! yields too, to give the host a turn, so one yield reaches tokio for each of
//! the guest's.
//!
//! FIXME: this works around how wasmtime 52 fixed
//! bytecodealliance/wasmtime#14769, which queues those calls at low priority
//! and yields before each low-priority item. Reconsider this module once
//! wasmtime yields per batch of them instead.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};

use futures::task::AtomicWaker;

/// How many times the executor's one poll may poll the future. The executor
/// runs nothing else on this thread in between, the connections included. So a
/// larger bound holds the connections up longer, and a smaller one switches
/// tasks more often. The `http_routing` benchmark is what to sweep it on, at
/// one worker and at four.
const MAX_TURNS: usize = 16;

/// Nobody is polling: a wake goes to the executor.
const PARKED: u8 = 0;
/// A poll is running, and nothing has woken the future since it began.
const POLLING: u8 = 1;
/// The future was woken while its poll was running.
const WOKEN: u8 = 2;

/// The waker the future sees. It holds back a wake that arrives during a poll,
/// which [`BatchYields`] answers.
struct TurnWaker {
    state: AtomicU8,
    executor: AtomicWaker,
}

impl Wake for TurnWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let held = self
            .state
            .compare_exchange(POLLING, WOKEN, Ordering::AcqRel, Ordering::Acquire);
        if held == Err(PARKED) {
            self.executor.wake();
        }
    }
}

/// The calls the host has started whose yield is still to come.
#[derive(Clone, Default)]
pub(crate) struct HostCalls(Arc<AtomicUsize>);

impl HostCalls {
    pub(crate) fn started(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    /// Takes one yield as a call's. False where every call started has had one.
    /// wasmtime does not say whose a yield is, so a guest's may be taken for
    /// that of a call queued behind it. The call's then reaches tokio instead.
    fn take_yield(&self) -> bool {
        self.0
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |calls| {
                calls.checked_sub(1)
            })
            .is_ok()
    }
}

/// Polls `F` again when it yielded for a host call, up to [`MAX_TURNS`] times
/// in all.
pub(crate) struct BatchYields<F> {
    future: Pin<Box<F>>,
    calls: HostCalls,
    turn: Arc<TurnWaker>,
    waker: Waker,
}

impl<F: Future> BatchYields<F> {
    pub(crate) fn new(future: F, calls: HostCalls) -> Self {
        let turn = Arc::new(TurnWaker {
            state: AtomicU8::new(PARKED),
            executor: AtomicWaker::new(),
        });
        Self {
            future: Box::pin(future),
            calls,
            waker: Waker::from(Arc::clone(&turn)),
            turn,
        }
    }
}

impl<F: Future> Future for BatchYields<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = &mut *self;
        this.turn.executor.register(cx.waker());
        let mut turn_cx = Context::from_waker(&this.waker);
        for _ in 0..MAX_TURNS {
            this.turn.state.store(POLLING, Ordering::Release);
            if let Poll::Ready(output) = this.future.as_mut().poll(&mut turn_cx) {
                return Poll::Ready(output);
            }
            if this.turn.state.swap(PARKED, Ordering::AcqRel) == POLLING {
                return Poll::Pending;
            }
            if !this.calls.take_yield() {
                break;
            }
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::sync::Mutex;

    use super::*;

    /// Counts the wakes that reach the executor.
    #[derive(Default)]
    struct Executor {
        wakes: AtomicUsize,
    }

    impl Wake for Executor {
        fn wake(self: Arc<Self>) {
            self.wakes.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl Executor {
        fn poll<F: Future>(self: &Arc<Self>, future: &mut BatchYields<F>) -> Poll<F::Output> {
            let waker = Waker::from(Arc::clone(self));
            Pin::new(future).poll(&mut Context::from_waker(&waker))
        }

        fn wakes(&self) -> usize {
            self.wakes.load(Ordering::Relaxed)
        }
    }

    /// `calls` host calls, already started.
    fn calls_started(calls: usize) -> HostCalls {
        let started = HostCalls::default();
        for _ in 0..calls {
            started.started();
        }
        started
    }

    /// Yields `yields` times, then ends.
    async fn yielding(yields: usize) {
        let mut left = yields;
        poll_fn(move |cx| {
            if left == 0 {
                return Poll::Ready(());
            }
            left -= 1;
            cx.waker().wake_by_ref();
            Poll::Pending
        })
        .await;
    }

    #[test]
    fn the_yields_of_host_calls_take_one_executor_poll() {
        let executor = Arc::new(Executor::default());
        let yields = MAX_TURNS - 1;
        let mut future = BatchYields::new(yielding(yields), calls_started(yields));
        assert!(executor.poll(&mut future).is_ready());
        assert_eq!(executor.wakes(), 0);
    }

    #[test]
    fn a_yield_no_host_call_made_reaches_the_executor() {
        let executor = Arc::new(Executor::default());
        let mut future = BatchYields::new(yielding(3), calls_started(1));
        for wakes in 1..=2 {
            assert!(executor.poll(&mut future).is_pending());
            assert_eq!(executor.wakes(), wakes);
        }
        assert!(executor.poll(&mut future).is_ready());
    }

    #[test]
    fn a_batch_past_the_bound_goes_back_to_the_executor() {
        let executor = Arc::new(Executor::default());
        let calls = calls_started(MAX_TURNS);
        let mut future = BatchYields::new(yielding(MAX_TURNS), calls.clone());
        assert!(executor.poll(&mut future).is_pending());
        assert_eq!(executor.wakes(), 1);
        assert!(!calls.take_yield(), "each call's yield has been taken");
        assert!(executor.poll(&mut future).is_ready());
    }

    #[test]
    fn a_wake_between_polls_reaches_the_executor() {
        let executor = Arc::new(Executor::default());
        let polls = AtomicUsize::new(0);
        let inner: Mutex<Option<Waker>> = Mutex::new(None);
        let waiting = poll_fn(|cx| {
            polls.fetch_add(1, Ordering::Relaxed);
            *inner.lock().unwrap() = Some(cx.waker().clone());
            Poll::<()>::Pending
        });
        let mut future = BatchYields::new(waiting, HostCalls::default());
        assert!(executor.poll(&mut future).is_pending());
        assert_eq!(polls.load(Ordering::Relaxed), 1);
        assert_eq!(executor.wakes(), 0);

        inner.lock().unwrap().take().unwrap().wake();
        assert_eq!(executor.wakes(), 1);
    }
}
