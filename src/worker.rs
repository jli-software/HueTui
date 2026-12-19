//! Sends changes in the background.
//!
//! Dragging a slider creates far more changes than a bridge can take, so only
//! the newest one per target is kept and each target gets its own pace.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::hue::{Bridge, SendError};
use crate::model::{Change, Target};

#[derive(Debug)]
pub enum Job {
    Change(Target, Change),
    Scene(String),
}

pub struct Worker {
    jobs: Option<Sender<Job>>,
    thread: Option<JoinHandle<()>>,
}

fn pace(target: &Target) -> Duration {
    match target {
        Target::Light(_) => Duration::from_millis(100),
        // a group command reaches many lamps by radio, the bridge wants more air
        Target::Group(_) => Duration::from_millis(500),
    }
}

impl Worker {
    pub fn start(bridge: Arc<dyn Bridge>, on_error: impl Fn(String) + Send + 'static) -> Self {
        let (jobs, inbox) = channel();
        let thread = std::thread::spawn(move || run(bridge.as_ref(), &inbox, &on_error));
        Self {
            jobs: Some(jobs),
            thread: Some(thread),
        }
    }

    pub fn send(&self, job: Job) {
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(job);
        }
    }
}

impl Drop for Worker {
    /// Send what is still waiting, so the last change before quitting counts.
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Waiting {
    target: Target,
    change: Change,
    due: Instant,
}

fn run(bridge: &dyn Bridge, inbox: &Receiver<Job>, on_error: &dyn Fn(String)) {
    let mut queue: Vec<Waiting> = Vec::new();
    let mut sent: Vec<(Target, Instant)> = Vec::new();
    let mut open = true;
    while open || !queue.is_empty() {
        let next = queue.iter().map(|w| w.due).min();
        let job = match next {
            _ if !open => {
                let wait = next.map(|d| d.saturating_duration_since(Instant::now()));
                std::thread::sleep(wait.unwrap_or_default());
                None
            }
            None => inbox.recv().map_err(|_| open = false).ok(),
            Some(due) => match inbox.recv_timeout(due.saturating_duration_since(Instant::now())) {
                Ok(job) => Some(job),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => {
                    open = false;
                    None
                }
            },
        };
        match job {
            Some(Job::Change(target, change)) => {
                if let Some(waiting) = queue.iter_mut().find(|w| w.target == target) {
                    waiting.change.merge(&change);
                } else {
                    let last = sent.iter().find(|(t, _)| *t == target);
                    let due = last.map_or_else(Instant::now, |(t, at)| *at + pace(t));
                    queue.push(Waiting {
                        target,
                        change,
                        due,
                    });
                }
                // take in everything that has piled up before sending
                if queue.iter().all(|w| w.due > Instant::now()) {
                    continue;
                }
            }
            Some(Job::Scene(id)) => {
                // earlier changes first, so the scene has the last word
                for waiting in queue.drain(..) {
                    let _ = bridge.change(&waiting.target, &waiting.change);
                }
                let mut result = bridge.recall(&id);
                for _ in 0..3 {
                    if !matches!(result, Err(SendError::Busy)) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(400));
                    result = bridge.recall(&id);
                }
                if let Err(error) = result {
                    on_error(error.to_string());
                }
                continue;
            }
            None => {}
        }
        let now = Instant::now();
        let Some(at) = queue.iter().position(|w| w.due <= now) else {
            continue;
        };
        let mut waiting = queue.remove(at);
        match bridge.change(&waiting.target, &waiting.change) {
            Ok(()) => {}
            Err(SendError::Busy) if open => {
                waiting.due = Instant::now() + Duration::from_millis(700);
                queue.push(waiting);
                continue;
            }
            Err(error) => on_error(error.to_string()),
        }
        sent.retain(|(t, _)| *t != waiting.target);
        sent.push((waiting.target, Instant::now()));
    }
}
