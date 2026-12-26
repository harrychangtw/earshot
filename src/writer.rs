//! The thread that owns the model: transcribes recordings, hands the text to the main thread
//! for insertion, and frees the model after a while without work.

use crate::config::Config;
use crate::insert::{copy_only, insert};
use crate::model::Model;
use crate::session::{Event, Problem};
use crate::text;
use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

pub enum Job {
    /// Load the model if it is not in memory: a recording has just begun.
    Warm,
    Write {
        samples: Vec<f32>,
        released: Instant,
        /// The app in front at the release; unused when `copy`.
        target: Option<i32>,
        /// Put the text on the clipboard only, without typing it.
        copy: bool,
    },
}

struct Writer {
    model: Option<Model>,
    prompt: Option<String>,
    replacements: Vec<(String, String)>,
    unload_after: Option<Duration>,
    events: Sender<Event>,
}

/// Starts the thread, which reports each finished job to `events`.
pub fn spawn(config: Config, events: Sender<Event>) -> Sender<Job> {
    let (tx, rx) = channel();
    let writer = Writer {
        model: None,
        prompt: config.prompt(),
        unload_after: config.unload_after(),
        replacements: config.replacements.into_iter().collect(),
        events,
    };
    std::thread::Builder::new()
        .name("earshot-writer".into())
        .spawn(move || writer.run(rx))
        .expect("a thread");
    tx
}

impl Writer {
    fn run(mut self, jobs: Receiver<Job>) {
        loop {
            // Without a model there is nothing to free, so sleep until the next job.
            let job = match self.unload_after.filter(|_| self.model.is_some()) {
                Some(after) => jobs.recv_timeout(after),
                None => jobs.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match job {
                Ok(Job::Warm) => {
                    if let Err(e) = self.warm() {
                        eprintln!("earshot: {e}");
                    }
                }
                Ok(Job::Write {
                    samples,
                    released,
                    target,
                    copy,
                }) => self.write(samples, released, target, copy),
                Err(RecvTimeoutError::Timeout) => self.model = None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn warm(&mut self) -> Result<&mut Model, String> {
        if self.model.is_none() {
            let t = Instant::now();
            self.model = Some(Model::load(self.prompt.clone())?);
            eprintln!("earshot: model ready in {} ms", t.elapsed().as_millis());
        }
        self.model.as_mut().ok_or_else(|| "no model".into())
    }

    fn write(&mut self, samples: Vec<f32>, released: Instant, target: Option<i32>, copy: bool) {
        let transcript = self.warm().and_then(|m| m.transcribe(&samples));
        let text = match transcript {
            Ok(raw) => text::finish(&raw, &self.replacements).ok_or(Problem::NoSpeech),
            Err(e) => Err(Problem::Failed(e)),
        };
        let seconds = samples.len() as f64 / crate::audio::SAMPLE_RATE as f64;
        let events = self.events.clone();
        DispatchQueue::main().exec_async(move || {
            let mtm = MainThreadMarker::new().expect("the main queue");
            let done = text.and_then(|t| {
                if copy {
                    copy_only(&t, mtm)
                } else {
                    insert(&t, target, mtm)
                }
            });
            let outcome = match (&done, copy) {
                (Ok(()), true) => "copied",
                (Ok(()), false) => "pasted",
                (Err(_), true) => "not copied",
                (Err(_), false) => "not pasted",
            };
            // Times only: what was said is never logged.
            eprintln!(
                "earshot: {seconds:.1} s of sound, {outcome} {} ms after release",
                released.elapsed().as_millis()
            );
            let _ = events.send(Event::Done(done));
        });
    }
}
