//! Writes that nobody waits for.
//!
//! Saving a design or a conversation is a request to the store, which may be on
//! another machine. Whoever asks for it hands it to a [`Writer`] and goes on; one
//! thread sends the writes in the order they were made. A write given a key
//! replaces one with the same key that has not been sent yet, so ten saves of a
//! board being dragged about cost one request.

use crate::Api;
use anyhow::Result;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

type Job = Box<dyn FnOnce(&dyn Api) -> Result<()> + Send>;

#[derive(Default)]
struct Queue {
    waiting: VecDeque<(Option<String>, Job)>,
    /// A write is on its way to the store now.
    sending: bool,
    /// What the last write that failed said.
    failed: Option<String>,
}

struct Shared {
    queue: Mutex<Queue>,
    changed: Condvar,
}

/// Cheap to clone; every clone feeds the same queue.
#[derive(Clone)]
pub struct Writer(Arc<Shared>);

impl Writer {
    pub fn new(api: Arc<dyn Api>) -> Writer {
        let shared = Arc::new(Shared { queue: Mutex::new(Queue::default()), changed: Condvar::new() });
        let theirs = shared.clone();
        // The thread lives as long as the program: a writer is made once, when the store is.
        std::thread::Builder::new()
            .name("mantis-store-writer".into())
            .spawn(move || {
                loop {
                    let job = {
                        let mut queue = theirs.queue.lock().unwrap();
                        loop {
                            if let Some((_, job)) = queue.waiting.pop_front() {
                                queue.sending = true;
                                break job;
                            }
                            queue = theirs.changed.wait(queue).unwrap();
                        }
                    };
                    let outcome = job(api.as_ref());
                    let mut queue = theirs.queue.lock().unwrap();
                    queue.sending = false;
                    if let Err(e) = outcome {
                        eprintln!("mantis: a change could not be saved: {e:#}");
                        queue.failed = Some(format!("{e:#}"));
                    }
                    theirs.changed.notify_all();
                }
            })
            .expect("the writer thread starts");
        Writer(shared)
    }

    /// Send `job` after everything already waiting. With a key, it takes the place of a
    /// waiting write that has the same one.
    pub fn submit(&self, key: Option<String>, job: impl FnOnce(&dyn Api) -> Result<()> + Send + 'static) {
        let mut queue = self.0.queue.lock().unwrap();
        let job: Job = Box::new(job);
        match key.as_ref().and_then(|k| queue.waiting.iter().position(|(other, _)| other.as_ref() == Some(k))) {
            Some(at) => queue.waiting[at].1 = job,
            None => queue.waiting.push_back((key, job)),
        }
        self.0.changed.notify_all();
    }

    /// Wait until everything handed over has been sent, for at most this long. True if it has.
    pub fn flush(&self, within: Duration) -> bool {
        let until = Instant::now() + within;
        let mut queue = self.0.queue.lock().unwrap();
        while !queue.waiting.is_empty() || queue.sending {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            queue = self.0.changed.wait_timeout(queue, left).unwrap().0;
        }
        true
    }

    /// What the last failed write said, once.
    pub fn take_failure(&self) -> Option<String> {
        self.0.queue.lock().unwrap().failed.take()
    }
}

