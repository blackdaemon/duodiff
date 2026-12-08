//! A confirmed copy of a Directory Tree entry, run on a blocking thread so
//! the screen keeps drawing: what it will copy, how far it got, and the task
//! that writes it. Writing itself goes through `write`.

use crate::event::AppEvent;
use crate::write::Copied;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How often a running copy reports its progress at most.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);

/// How long a copy runs before its progress popup appears, so a quick copy
/// does not flash one.
const POPUP_DELAY: Duration = Duration::from_millis(300);

/// A copy the user confirmed, with everything it needs to run on its own.
#[derive(Clone, Debug)]
pub(crate) struct CopyJob {
    /// The entry's path relative to both roots, rescanned once it is copied.
    pub relative_path: PathBuf,
    /// The source's name, for the progress popup and the toast.
    pub name: String,
    pub source: PathBuf,
    pub destination: PathBuf,
    pub destination_root: PathBuf,
    /// For a directory, exactly the entries the scan listed under it
    /// (Issue #235); `None` for a single file or symlink.
    pub entries: Option<Vec<(PathBuf, bool)>>,
    /// What the scan listed: the copy's progress is measured against it.
    pub total: Copied,
}

/// The copy in flight, if any. Only one runs at a time: Commands that would
/// start another are refused until it finishes.
#[derive(Debug, Default)]
pub struct CopyState {
    running: Option<Running>,
}

#[derive(Debug)]
struct Running {
    name: String,
    total: Copied,
    done: Copied,
    started: Instant,
}

impl CopyState {
    pub(crate) fn in_progress(&self) -> bool {
        self.running.is_some()
    }

    /// Mark `job` as running, with nothing copied yet.
    pub(crate) fn begin(&mut self, job: &CopyJob) {
        self.running = Some(Running {
            name: job.name.clone(),
            total: job.total,
            done: Copied::default(),
            started: Instant::now(),
        });
    }

    pub(crate) fn progress(&mut self, done: Copied) {
        if let Some(running) = &mut self.running {
            running.done = done;
        }
    }

    pub(crate) fn finish(&mut self) {
        self.running = None;
    }

    /// For the progress popup, once the running copy has taken longer than
    /// [`POPUP_DELAY`]: its name, what it has done, what it will do, and the
    /// seconds since it started.
    pub(crate) fn popup(&self) -> Option<(&str, Copied, Copied, u64)> {
        let running = self.running.as_ref()?;
        (running.started.elapsed() >= POPUP_DELAY).then(|| {
            (
                running.name.as_str(),
                running.done,
                running.total,
                running.started.elapsed().as_secs(),
            )
        })
    }

    /// Pretend the running copy started `ago`, for tests of the popup.
    #[cfg(test)]
    pub(crate) fn started_ago(&mut self, ago: Duration) {
        if let Some(running) = &mut self.running {
            running.started = Instant::now() - ago;
        }
    }
}

/// Run `job` on a blocking thread, reporting its progress and then its
/// result to the event loop.
pub(crate) fn start(job: CopyJob, tx: tokio::sync::mpsc::Sender<AppEvent>) {
    tokio::spawn(async move {
        let CopyJob {
            relative_path,
            name,
            source,
            destination,
            destination_root,
            entries,
            ..
        } = job;
        let progress_tx = tx.clone();
        let worker_destination = destination.clone();
        let result = tokio::task::spawn_blocking(move || {
            let mut reported = Instant::now();
            let mut on_progress = |done: Copied| {
                if reported.elapsed() >= PROGRESS_INTERVAL {
                    reported = Instant::now();
                    // A full channel only skips this report; a later one follows.
                    let _ = progress_tx.try_send(AppEvent::CopyProgress(done));
                }
            };
            match entries {
                Some(entries) => crate::write::copy_scanned_subtree(
                    &source,
                    &worker_destination,
                    &destination_root,
                    &entries,
                    &mut on_progress,
                ),
                None => crate::write::copy_entry_checked(
                    &source,
                    &worker_destination,
                    &destination_root,
                    &mut on_progress,
                ),
            }
        })
        .await;
        let result = match result {
            Ok(written) => written.map_err(|error| error.to_string()),
            Err(error) => Err(error.to_string()),
        };
        let _ = tx
            .send(AppEvent::CopyFinished {
                relative_path,
                name,
                destination,
                result,
            })
            .await;
    });
}
