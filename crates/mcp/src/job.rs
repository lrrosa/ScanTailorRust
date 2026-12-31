//! Long work (`analyze`, `process`, `export_pdf`) on a thread of its own. MCP clients give up on
//! a tool call after a minute or a few, and some start the server again then, which loses the
//! open project; a book takes longer than that. So the call that starts the work waits for it
//! only for a while, and then answers how far it is; `job_status` waits for the rest.
//!
//! The work runs on a copy of the project, and sends what it finds and writes to the server as
//! it goes ([`Event`]). The tools that change the project are refused meanwhile, so the two
//! stay the same.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use scantailor_core::{ImageAnalysis, OutputRecord};
use serde_json::Value;

/// How far the work is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
    pub message: String,
}

/// What the work tells the server.
pub enum Event {
    /// The analysis of these images.
    Analyzed(Vec<(usize, ImageAnalysis)>),
    /// Output files were written.
    Written(Vec<OutputRecord>),
    /// The end of the work: the result of its tool.
    Done(Result<Value>),
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    progress: Mutex<Progress>,
}

/// The side of the work: what it can do besides computing its result.
pub struct Work {
    shared: Arc<Shared>,
    events: Sender<Event>,
}

impl Work {
    pub fn progress(&self, done: usize, total: usize, message: String) {
        log::info!("{message}");
        *self
            .shared
            .progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Progress {
            done,
            total,
            message,
        };
    }

    /// Whether the work was told to stop.
    pub fn stopped(&self) -> bool {
        self.shared.stop.load(Ordering::SeqCst)
    }

    pub fn send(&self, event: Event) {
        // Without a server there is nobody to tell.
        let _ = self.events.send(event);
    }
}

/// The side of the server.
pub struct Job {
    /// The tool that started it.
    pub tool: &'static str,
    pub started: Instant,
    shared: Arc<Shared>,
    events: Receiver<Event>,
    thread: Option<JoinHandle<()>>,
}

impl Job {
    pub fn start(
        tool: &'static str,
        work: impl FnOnce(&Work) -> Result<Value> + Send + 'static,
    ) -> Result<Self> {
        let shared = Arc::new(Shared::default());
        let (tx, rx) = channel();
        let side = Work {
            shared: shared.clone(),
            events: tx,
        };
        let thread = std::thread::Builder::new()
            .name(tool.into())
            .stack_size(16 << 20)
            .spawn(move || {
                let result = catch_unwind(AssertUnwindSafe(|| work(&side)))
                    .unwrap_or_else(|p| Err(anyhow!("internal error: {}", panic_message(&*p))));
                side.send(Event::Done(result));
            })
            .context("cannot start a thread")?;
        Ok(Self {
            tool,
            started: Instant::now(),
            shared,
            events: rx,
            thread: Some(thread),
        })
    }

    /// Tells the work to stop at the next occasion; it still sends its end.
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
    }

    pub fn progress(&self) -> Progress {
        self.shared
            .progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The next event, waiting for it up to `wait`.
    pub fn next(&self, wait: Duration) -> Option<Event> {
        let lost = || Event::Done(Err(anyhow!("internal error: the work ended early")));
        if wait.is_zero() {
            return match self.events.try_recv() {
                Ok(e) => Some(e),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(lost()),
            };
        }
        match self.events.recv_timeout(wait) {
            Ok(e) => Some(e),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(lost()),
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The message of a panic.
pub fn panic_message(panic: &(dyn Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn end(job: &Job) -> Result<Value> {
        loop {
            if let Some(Event::Done(r)) = job.next(Duration::from_secs(30)) {
                return r;
            }
        }
    }

    #[test]
    fn work_ends_with_its_result_an_error_or_a_panic() {
        let job = Job::start("a", |w| {
            w.progress(1, 2, "half".into());
            Ok(json!(7))
        })
        .unwrap();
        assert_eq!(end(&job).unwrap(), json!(7));
        assert_eq!(job.progress().message, "half");
        let job = Job::start("b", |_| Err(anyhow!("no"))).unwrap();
        assert_eq!(end(&job).unwrap_err().to_string(), "no");
        let job = Job::start("c", |_| panic!("oh")).unwrap();
        assert!(end(&job).unwrap_err().to_string().contains("oh"));
    }

    #[test]
    fn work_stops_when_told_to() {
        let job = Job::start("a", |w| {
            while !w.stopped() {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(json!("stopped"))
        })
        .unwrap();
        assert!(job.next(Duration::ZERO).is_none());
        job.stop();
        assert_eq!(end(&job).unwrap(), json!("stopped"));
    }
}
