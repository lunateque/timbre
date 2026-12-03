//! Step-driven pull `Chunks` with 1-step blocking prefetch and zero parked threads.

use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use timbre_kernel::http::Chunks;
use timbre_kernel::{BoxFuture, Ctx, Fallible};

use crate::ledger::Ledger;
use crate::permits::PermitGuard;

/// One step produced by a blocking audio producer (direct file read or transcode).
pub(crate) struct PullStep {
    pub(crate) bytes: Vec<u8>,
    pub(crate) eof: bool,
}

/// Blocking producer polled one step at a time inside `ctx.blocking`.
pub(crate) trait StepProducer: Send + Unpin + 'static {
    fn next_step(&mut self, ctx: &Ctx) -> Fallible<PullStep>;
}

type StepFuture<P> = BoxFuture<Fallible<(P, Fallible<PullStep>, Arc<PermitGuard>)>>;

enum StreamState<P> {
    Idle(P),
    /// Wrapped in `Mutex` solely to satisfy `Chunks: Sync`; `poll_chunk` takes
    /// `&mut self` and reads via `Mutex::get_mut()` with zero locking.
    Fetching(Mutex<StepFuture<P>>),
    Done,
}

/// Pull-driven `Chunks` stream shared by direct delivery and transcoding.
pub(crate) struct StepStream<P: StepProducer> {
    ctx: Ctx,
    ready: Option<Vec<u8>>,
    state: StreamState<P>,
    ledger: Ledger,
    permit: Arc<PermitGuard>,
}

impl<P: StepProducer> StepStream<P> {
    /// Start a stream with no pre-encoded chunk yet (direct delivery).
    pub(crate) fn new(ctx: Ctx, producer: P, ledger: Ledger, permit: Arc<PermitGuard>) -> Self {
        Self {
            ctx,
            ready: None,
            state: StreamState::Idle(producer),
            ledger,
            permit,
        }
    }

    /// Start a stream with an eagerly primed first step (transcoding).
    pub(crate) fn primed(
        ctx: Ctx,
        producer: P,
        first: PullStep,
        mut ledger: Ledger,
        permit: Arc<PermitGuard>,
    ) -> Self {
        let ready = if first.bytes.is_empty() {
            None
        } else {
            Some(first.bytes)
        };
        let state = if first.eof {
            if ready.is_none() {
                ledger.mark_done();
            }
            StreamState::Done
        } else {
            StreamState::Idle(producer)
        };
        Self {
            ctx,
            ready,
            state,
            ledger,
            permit,
        }
    }

    fn start_prefetch(&mut self) {
        let state = std::mem::replace(&mut self.state, StreamState::Done);
        if let StreamState::Idle(mut producer) = state {
            let step_ctx = self.ctx.clone();
            // Tuple drops left-to-right on cancellation, so `producer` releases
            // its file descriptor and encoder before `hold` returns the permit.
            let hold = Arc::clone(&self.permit);
            let fut = self.ctx.blocking(move || {
                let res = producer.next_step(&step_ctx);
                (producer, res, hold)
            });
            self.state = StreamState::Fetching(Mutex::new(fut));
        } else {
            self.state = state;
        }
    }
}

impl<P: StepProducer> Chunks for StepStream<P> {
    fn poll_chunk(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Fallible<Vec<u8>>>> {
        let this = self.get_mut();
        loop {
            if let Some(chunk) = this.ready.take() {
                this.ledger.record_bytes(chunk.len());
                if matches!(this.state, StreamState::Done) {
                    this.ledger.mark_done();
                } else {
                    this.start_prefetch();
                }
                return Poll::Ready(Some(Ok(chunk)));
            }

            match &mut this.state {
                StreamState::Done => {
                    this.ledger.mark_done();
                    return Poll::Ready(None);
                }
                StreamState::Idle(_) => {
                    this.start_prefetch();
                }
                StreamState::Fetching(mutex) => {
                    let fut = mutex.get_mut().unwrap_or_else(PoisonError::into_inner);
                    match fut.as_mut().poll(cx) {
                        Poll::Pending => return Poll::Pending,
                        Poll::Ready(Err(panic_err)) => {
                            this.state = StreamState::Done;
                            this.ledger.mark_error();
                            return Poll::Ready(Some(Err(panic_err)));
                        }
                        Poll::Ready(Ok((_producer, Err(step_err), _hold))) => {
                            this.state = StreamState::Done;
                            this.ledger.mark_error();
                            return Poll::Ready(Some(Err(step_err)));
                        }
                        Poll::Ready(Ok((producer, Ok(step), _hold))) => {
                            if step.eof {
                                this.state = StreamState::Done;
                                if step.bytes.is_empty() {
                                    this.ledger.mark_done();
                                    return Poll::Ready(None);
                                }
                                this.ledger.record_bytes(step.bytes.len());
                                this.ledger.mark_done();
                                return Poll::Ready(Some(Ok(step.bytes)));
                            }
                            this.state = StreamState::Idle(producer);
                            if !step.bytes.is_empty() {
                                this.ready = Some(step.bytes);
                            }
                        }
                    }
                }
            }
        }
    }
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    struct Dummy;
    impl StepProducer for Dummy {
        fn next_step(&mut self, _: &Ctx) -> Fallible<PullStep> {
            Ok(PullStep {
                bytes: Vec::new(),
                eof: true,
            })
        }
    }
    assert_send_sync::<StepStream<Dummy>>();
};
