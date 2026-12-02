//! Watching what the session compares for changes made outside duodiff: both
//! roots and everything under them, or the folder of each file in a session
//! started on two files.
//!
//! The operating system's notifications (inotify, FSEvents,
//! ReadDirectoryChangesW) arrive in bursts — one save is several events, a
//! checkout thousands — so they are gathered until the disk has been quiet
//! for a moment and handed to the event loop as one
//! [`AppEvent::DiskChanged`]. What a change means for the Directory Tree and
//! File Diff is [`crate::app::App::apply_disk_changes`]'s to decide; this
//! module only reports which paths changed.

use crate::app::App;
use crate::event::AppEvent;
use notify::Watcher as _;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long the disk must stay quiet before a burst of changes is reported.
const QUIET: Duration = Duration::from_millis(200);
/// The longest a burst is held back while the disk keeps changing, so a long
/// copy into a root still updates the tree as it goes.
const MAX_HOLD: Duration = Duration::from_secs(1);

/// One directory to watch, as the session names it, and whether everything
/// below it is watched too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WatchTarget {
    pub(crate) dir: PathBuf,
    pub(crate) recursive: bool,
}

/// The watcher the event loop keeps running for what the session compares.
#[derive(Default)]
pub(crate) struct Watching {
    /// What the watcher was started for, or what failed to start; it is not
    /// started again until the session wants something else watched.
    targets: Vec<WatchTarget>,
    /// Dropping it stops the notifications and ends the task that gathers
    /// them.
    watcher: Option<notify::RecommendedWatcher>,
}

/// Watch what the session wants watched now, starting, replacing, or
/// stopping the watcher when that changed. Run it before starting a scan, so
/// a change made while the scan reads is never missed.
pub(crate) fn run_requests(
    app: &mut App,
    watching: &mut Watching,
    tx: &tokio::sync::mpsc::Sender<AppEvent>,
) {
    // Tests drive the event loop on real folders and assert on what it does;
    // notifications arriving on their own would race those assertions.
    // `start` is exercised on its own below.
    if cfg!(test) {
        return;
    }
    let wanted = app.watch_targets();
    if wanted == watching.targets {
        return;
    }
    watching.watcher = None;
    watching.targets = wanted;
    if watching.targets.is_empty() {
        return;
    }
    let (watcher, error) = start(&watching.targets, tx.clone());
    watching.watcher = watcher;
    if let Some(error) = error {
        app.set_status(format!("Cannot watch for changes: {error}"), true);
    }
}

/// Start watching `targets`, reporting their changes to `tx`. A target that
/// does not exist is skipped: the scan reports a missing root. The watcher
/// comes back even when some target could not be watched, with the first
/// error, because watching the rest is still worth it.
pub(crate) fn start(
    targets: &[WatchTarget],
    tx: tokio::sync::mpsc::Sender<AppEvent>,
) -> (Option<notify::RecommendedWatcher>, Option<String>) {
    let (raw_tx, raw_rx) = tokio::sync::mpsc::unbounded_channel();
    // Access events would report the scan's own reads. A scan never follows
    // a symlink, so neither does watching: a link out of a root must not
    // watch whatever it points to.
    let config = notify::Config::default()
        .with_event_kinds(notify::EventKindMask::CORE)
        .with_follow_symlinks(false);
    let mut watcher = match notify::RecommendedWatcher::new(
        move |event: notify::Result<notify::Event>| {
            let _ = raw_tx.send(event);
        },
        config,
    ) {
        Ok(watcher) => watcher,
        Err(error) => return (None, Some(error.to_string())),
    };
    let mut error = None;
    let mut roots = Vec::new();
    for target in targets {
        // The backend reports the paths it resolved — FSEvents names
        // `/private/var` for `/var` — so watch the resolved path and map
        // what it reports back onto the path the session uses.
        let Ok(resolved) = std::fs::canonicalize(&target.dir) else {
            continue;
        };
        let mode = if target.recursive {
            notify::RecursiveMode::Recursive
        } else {
            notify::RecursiveMode::NonRecursive
        };
        match watcher.watch(&resolved, mode) {
            Ok(()) => roots.push((resolved, target.dir.clone())),
            Err(e) => {
                error.get_or_insert_with(|| e.to_string());
            }
        }
    }
    tokio::spawn(gather(raw_rx, roots, tx));
    (Some(watcher), error)
}

/// Gather the watcher's events into bursts and send each as one
/// [`AppEvent::DiskChanged`], until the watcher is dropped. Its first error
/// is reported once, as [`AppEvent::WatchFailed`].
async fn gather(
    mut raw: tokio::sync::mpsc::UnboundedReceiver<notify::Result<notify::Event>>,
    roots: Vec<(PathBuf, PathBuf)>,
    tx: tokio::sync::mpsc::Sender<AppEvent>,
) {
    let mut failed = false;
    while let Some(first) = raw.recv().await {
        let mut changed = BTreeSet::new();
        let mut error = None;
        let mut take = |event: notify::Result<notify::Event>| match event {
            Ok(event) if !event.kind.is_access() => {
                changed.extend(event.paths.iter().filter_map(|p| as_named(p, &roots)));
            }
            Ok(_) => {}
            Err(e) => {
                error.get_or_insert_with(|| e.to_string());
            }
        };
        take(first);
        let held = tokio::time::Instant::now();
        let mut closed = false;
        loop {
            let left = MAX_HOLD.saturating_sub(held.elapsed());
            if left.is_zero() {
                break;
            }
            match tokio::time::timeout(QUIET.min(left), raw.recv()).await {
                Ok(Some(event)) => take(event),
                Ok(None) => {
                    closed = true;
                    break;
                }
                Err(_) => break,
            }
        }
        if !changed.is_empty()
            && tx
                .send(AppEvent::DiskChanged(changed.into_iter().collect()))
                .await
                .is_err()
        {
            return;
        }
        if let Some(message) = error.filter(|_| !failed) {
            failed = true;
            let _ = tx.send(AppEvent::WatchFailed(message)).await;
        }
        if closed {
            return;
        }
    }
}

/// `path` as the session names it: under the root the watcher reported it
/// from, re-rooted at the path the session watches it by.
fn as_named(path: &Path, roots: &[(PathBuf, PathBuf)]) -> Option<PathBuf> {
    roots.iter().find_map(|(resolved, named)| {
        path.strip_prefix(resolved)
            .ok()
            .map(|rest| named.join(rest))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The paths reported for the next burst of changes, skipping any burst
    /// that predates `wanted`.
    async fn changes_until(
        rx: &mut tokio::sync::mpsc::Receiver<AppEvent>,
        wanted: &Path,
    ) -> Vec<PathBuf> {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match rx.recv().await.expect("the watcher reports") {
                    AppEvent::DiskChanged(paths) if paths.iter().any(|p| p == wanted) => {
                        break paths
                    }
                    _ => continue,
                }
            }
        })
        .await
        .expect("the change is reported")
    }

    /// A file written below a watched root is reported under the path the
    /// session named the root by, even when the system reports it resolved.
    #[tokio::test]
    async fn a_change_below_a_root_is_reported_under_the_session_path() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let target = WatchTarget {
            dir: dir.path().to_path_buf(),
            recursive: true,
        };
        let (watcher, error) = start(&[target], tx);
        assert!(watcher.is_some());
        assert_eq!(error, None);
        // Let the backend settle; FSEvents can report events from just
        // before the stream started.
        tokio::time::sleep(Duration::from_millis(100)).await;

        let written = dir.path().join("sub").join("new.txt");
        std::fs::write(&written, "hello").unwrap();

        let paths = changes_until(&mut rx, &written).await;
        assert!(paths.iter().all(|p| p.starts_with(dir.path())), "{paths:?}");
    }

    /// Dropping the watcher stops the reports.
    #[tokio::test]
    async fn a_dropped_watcher_reports_nothing_more() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let target = WatchTarget {
            dir: dir.path().to_path_buf(),
            recursive: true,
        };
        let (watcher, _) = start(&[target], tx);
        drop(watcher);

        std::fs::write(dir.path().join("late.txt"), "x").unwrap();

        let next = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await;
        assert!(
            matches!(next, Ok(None)),
            "the gathering task ends once the watcher is gone: {next:?}"
        );
    }

    /// A target that does not exist is left to the scan to report.
    #[tokio::test]
    async fn a_missing_target_is_skipped_quietly() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let target = WatchTarget {
            dir: dir.path().join("gone"),
            recursive: true,
        };
        let (watcher, error) = start(&[target], tx);
        assert!(watcher.is_some());
        assert_eq!(error, None);
    }

    #[test]
    fn a_path_outside_every_root_is_dropped() {
        let roots = vec![(PathBuf::from("/resolved/a"), PathBuf::from("a"))];
        assert_eq!(
            as_named(Path::new("/resolved/a/x/y"), &roots),
            Some(PathBuf::from("a/x/y"))
        );
        assert_eq!(as_named(Path::new("/elsewhere/x"), &roots), None);
    }
}
