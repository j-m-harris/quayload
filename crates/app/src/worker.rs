//! Runs phone work on its own thread, so the window never waits for USB.

use anyhow::Result;
use futures::channel::oneshot;
use futures::future::{Either, select};
use gpui_kit::{Context, Task};
use quayload_sync::browse::{self, Downloaded, Listing};
use quayload_sync::execute::Event;
use quayload_sync::progress::Tracker;
use quayload_sync::remove::{self, Removal, Removed, Survey};
use quayload_sync::session::{Comparison, NotReady, Request, Source, apply, compare};
use quayload_sync::usage::{self, Usage};
use std::cell::Cell;
use std::ops::ControlFlow;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

/// How often progress is redrawn.
const REFRESH: Duration = Duration::from_millis(100);

/// How often to look for a phone that was disconnected.
const RECHECK: Duration = Duration::from_secs(1);

/// Set while either tab is using the phone, which accepts one connection at a time.
pub type PhoneInUse = Rc<Cell<bool>>;

/// A job, shared between its thread and the window.
#[derive(Clone)]
pub struct Work {
    tracker: Arc<Mutex<Tracker>>,
    stop: Arc<AtomicBool>,
}

/// A started job, and where its result arrives.
pub struct Job<T> {
    pub work: Work,
    result: oneshot::Receiver<Result<T>>,
}

impl Work {
    pub fn tracker(&self) -> MutexGuard<'_, Tracker> {
        self.tracker.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends the job after the current step, or partway through a file.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn on(&self, event: Event) -> ControlFlow<()> {
        self.tracker().on(&event, Instant::now());
        if self.stopping() {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }
}

impl<T: Send + 'static> Job<T> {
    fn start(
        source: Source,
        tracker: Tracker,
        run: impl FnOnce(&Work, &Runtime) -> Result<T> + Send + 'static,
    ) -> Self {
        let work = Work {
            tracker: Arc::new(Mutex::new(tracker)),
            stop: Arc::new(AtomicBool::new(false)),
        };
        let (sender, result) = oneshot::channel();
        let shared = work.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime needs only a few file handles");
            let result = run(&shared, &runtime);
            // Without a phone, what exactly failed doesn't matter.
            let result = result.map_err(|e| match NotReady::from_error(&source, &e) {
                Some(why) => why.into(),
                None => e,
            });
            shared.tracker().end(result.is_ok(), Instant::now());
            let _ = sender.send(result);
        });
        Self { work, result }
    }

    /// Call `tick` regularly while the job runs, then `ended` once. The phone counts as in use until then.
    pub fn follow<V: 'static>(
        self,
        phone: &PhoneInUse,
        cx: &mut Context<V>,
        tick: fn(&mut V, &Work, &mut Context<V>),
        ended: fn(&mut V, &Work, Result<T>, &mut Context<V>),
    ) {
        let Self { work, mut result } = self;
        let phone = phone.clone();
        phone.set(true);
        cx.spawn(async move |this, cx| {
            loop {
                let timer = cx.background_executor().timer(REFRESH);
                if let Either::Left((result, _)) = select(&mut result, timer).await {
                    phone.set(false);
                    let result = result.unwrap_or_else(|_| {
                        Err(anyhow::anyhow!("something went wrong inside the app"))
                    });
                    let _ = this.update(cx, |this, cx| {
                        ended(this, &work, result, cx);
                        cx.notify();
                    });
                    break;
                }
                let updated = this.update(cx, |this, cx| {
                    tick(this, &work, cx);
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }
}

/// Whether a job failed only for want of a phone.
pub fn needs_phone(error: &anyhow::Error) -> bool {
    error.is::<NotReady>()
}

/// Call `back` once the phone can be used. Dropping the task gives up.
pub fn when_ready<V: 'static>(
    source: &Source,
    phone: &PhoneInUse,
    cx: &mut Context<V>,
    back: fn(&mut V, &mut Context<V>),
) -> Task<()> {
    /// Frees the phone even if the wait is given up partway through a check.
    struct InUse(PhoneInUse);
    impl Drop for InUse {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }
    let (source, phone) = (source.clone(), phone.clone());
    cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor().timer(RECHECK).await;
            let asked = source.clone();
            let look = cx
                .background_executor()
                .spawn(async move { asked.is_present() });
            if !look.await || phone.get() {
                continue;
            }
            phone.set(true);
            let in_use = InUse(phone.clone());
            let asked = source.clone();
            let (sender, ready) = oneshot::channel();
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime needs only a few file handles");
                let _ = sender.send(runtime.block_on(asked.is_ready()));
            });
            let ready = ready.await.unwrap_or(false);
            drop(in_use);
            if ready {
                let _ = this.update(cx, |this, cx| {
                    back(this, cx);
                    cx.notify();
                });
                break;
            }
        }
    })
}

pub fn start_compare(request: Request) -> Job<Comparison> {
    let tracker = Tracker::compare(&request, Instant::now());
    Job::start(request.source.clone(), tracker, move |work, runtime| {
        runtime.block_on(compare(request, |event| work.on(event)))
    })
}

pub fn start_sync(comparison: Arc<Comparison>) -> Job<()> {
    let tracker = Tracker::sync(&comparison, Instant::now());
    Job::start(
        comparison.request.source.clone(),
        tracker,
        move |work, runtime| runtime.block_on(apply(&comparison, |event| work.on(event))),
    )
}

pub fn start_list(source: Source, path: String) -> Job<Listing> {
    let tracker = Tracker::list(&source, &path, Instant::now());
    Job::start(source.clone(), tracker, move |work, runtime| {
        runtime.block_on(browse::list(&source, &path, |event| work.on(event)))
    })
}

pub fn start_download(request: browse::Request) -> Job<Downloaded> {
    let tracker = Tracker::download(&request.source, Instant::now());
    Job::start(request.source.clone(), tracker, move |work, runtime| {
        runtime.block_on(browse::download(&request, |event| work.on(event)))
    })
}

pub fn start_survey(request: remove::Request) -> Job<Survey> {
    let tracker = Tracker::survey(&request.source, Instant::now());
    Job::start(request.source.clone(), tracker, move |work, runtime| {
        runtime.block_on(remove::survey(request, |event| work.on(event)))
    })
}

pub fn start_remove(removal: Arc<Removal>) -> Job<Removed> {
    let tracker = Tracker::remove(&removal, Instant::now());
    Job::start(
        removal.request.source.clone(),
        tracker,
        move |work, runtime| runtime.block_on(remove::remove(&removal, |event| work.on(event))),
    )
}

/// `usage` fills in while this runs.
pub fn start_scan(source: Source, usage: Arc<Mutex<Usage>>) -> Job<()> {
    let tracker = Tracker::scan(&source, Instant::now());
    Job::start(source.clone(), tracker, move |work, runtime| {
        runtime.block_on(usage::scan(&source, &usage, |event| work.on(event)))
    })
}

/// Sent by the tabs that change the phone.
pub enum PhoneChanged {
    Deleted(Vec<String>),
    Synced,
}
