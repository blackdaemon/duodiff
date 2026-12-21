//! The background scan that produces the Directory Tree: its lifecycle —
//! which scan runs next, in flight, progress, generation, spinner — and the
//! task that walks both roots. A scan's events carry its generation, and
//! [`ScanState`] drops any from a superseded scan. The tree itself belongs to
//! the Directory Tree (ADR-0005).

use crate::app::App;
use crate::event::AppEvent;
use std::path::PathBuf;

/// A scan for the event loop to start: the whole tree, or one directory in
/// it, grafted into the tree when it finishes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ScanJob {
    Full,
    /// A directory's path relative to both roots; never the root itself.
    Directory(PathBuf),
}

/// The background scan: which one the event loop starts next, whether one
/// is in flight, its progress and generation, and the spinner that shows it.
/// Owned by [`crate::app::App::scan`] / [`crate::app::App::scan_mut`]. The tree a scan produces belongs to
/// [`crate::app::DirectoryTreeState`] (ADR-0005).
#[derive(Clone, Debug, Default)]
pub struct ScanState {
    in_progress: bool,
    started: Option<std::time::Instant>,
    progress_count: usize,
    spinner_frame: usize,
    /// Monotonic counter bumped for every scan start. Stale `ScanFinished` /
    /// scan `Error` events with an older generation are ignored.
    generation: u64,
    /// The scan asked for since the event loop last looked. One is enough:
    /// a later request either repeats it or covers it.
    queued: Option<ScanJob>,
    /// A session on a file pair has no directories to scan (ADR-0004).
    never: bool,
    /// The directory covering every change seen on disk while a scan was in
    /// flight. That scan may have read past them already, so they are
    /// scanned once it finishes rather than superseding it.
    changed_meanwhile: Option<PathBuf>,
    /// Whether the queued scan, the one being started, and the one in flight
    /// were asked for only by changes on disk, which the user did not ask
    /// for and is told about when they change the tree.
    queued_for_change: bool,
    starting_for_change: bool,
    running_for_change: bool,
    /// Whether the scan that finished last was one asked for by changes on
    /// disk.
    finished_for_change: bool,
}

impl ScanState {
    /// True while a background scan is still running.
    pub(crate) fn in_progress(&self) -> bool {
        self.in_progress
    }

    pub(crate) fn elapsed_seconds(&self) -> u64 {
        self.started.map_or(0, |start| start.elapsed().as_secs())
    }

    /// Items scanned so far in the active scan.
    pub(crate) fn progress_count(&self) -> usize {
        self.progress_count
    }

    /// Current spinner animation frame index.
    pub(crate) fn spinner_frame(&self) -> usize {
        self.spinner_frame
    }

    /// Current background scan generation.
    #[cfg(test)]
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Advance the TUI animation frame.
    pub(crate) fn tick(&mut self) {
        self.spinner_frame = self.spinner_frame.wrapping_add(1);
    }

    /// Take a progress report from scan `generation`; one from a superseded
    /// scan changes nothing.
    pub(crate) fn progress(&mut self, generation: u64, count: usize) {
        if generation == self.generation {
            self.progress_count = count;
        }
    }

    /// Ask for a scan of both roots. It replaces a queued scan of one
    /// directory, which it covers.
    pub(crate) fn request_full(&mut self) {
        if !self.never {
            self.queued = Some(ScanJob::Full);
            self.queued_for_change = false;
        }
    }

    /// Ask for a scan of the directory at `path` alone, after the tree
    /// changed there. Any other scan in flight or asked for would supersede
    /// that one, losing either it or the change, so then — and for the root
    /// itself — both roots are scanned instead.
    pub(crate) fn request_directory(&mut self, path: PathBuf) {
        if path.as_os_str().is_empty() || self.in_progress || self.queued.is_some() {
            self.request_full();
        } else if !self.never {
            self.queued = Some(ScanJob::Directory(path));
            self.queued_for_change = false;
        }
    }

    /// Ask for a scan of the directory at `path` after something changed in
    /// it on disk; the root itself is an empty path. A scan in flight may
    /// have read past the change, so the change waits for it to finish
    /// instead of superseding it; a queued scan widens to cover both.
    pub(crate) fn request_after_change(&mut self, path: PathBuf) {
        if self.never {
            return;
        }
        if self.in_progress {
            self.changed_meanwhile = Some(match self.changed_meanwhile.take() {
                Some(earlier) => common_ancestor(&earlier, &path),
                None => path,
            });
            return;
        }
        self.queued_for_change = self.queued.is_none() || self.queued_for_change;
        self.queued = Some(match self.queued.take() {
            None => ScanJob::covering(path),
            Some(ScanJob::Full) => ScanJob::Full,
            Some(ScanJob::Directory(queued)) => ScanJob::covering(common_ancestor(&queued, &path)),
        });
    }

    /// Whether the scan that finished last was asked for only by changes on
    /// disk.
    pub(crate) fn finished_for_change(&self) -> bool {
        self.finished_for_change
    }

    /// Whether the scan [`ScanState::take_next`] handed out last was asked
    /// for only by changes on disk.
    pub(crate) fn taken_for_change(&self) -> bool {
        self.starting_for_change
    }

    /// This session compares two files: drop any scan asked for, and every
    /// one asked for from now on (Issue #327, ADR-0004).
    pub(crate) fn never_scan(&mut self) {
        self.never = true;
        self.queued = None;
        self.changed_meanwhile = None;
    }

    /// The scan asked for since the last call, for the event loop to start.
    pub(crate) fn take_next(&mut self) -> Option<ScanJob> {
        self.starting_for_change = std::mem::take(&mut self.queued_for_change);
        self.queued.take()
    }

    /// Mark a new background scan as in-flight and return its generation id.
    pub(crate) fn begin(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.in_progress = true;
        self.started = Some(std::time::Instant::now());
        self.progress_count = 0;
        self.running_for_change = std::mem::take(&mut self.starting_for_change);
        self.generation
    }

    /// Mark the scan `generation` as finished, whether it produced a tree or
    /// failed. Returns `false`, changing nothing, for a superseded generation,
    /// so the caller can drop its result or its error toast too.
    pub(crate) fn finish(&mut self, generation: u64) -> bool {
        if generation != self.generation {
            return false;
        }
        self.in_progress = false;
        self.started = None;
        self.progress_count = 0;
        self.finished_for_change = std::mem::take(&mut self.running_for_change);
        if let Some(path) = self.changed_meanwhile.take() {
            self.request_after_change(path);
        }
        true
    }
}

impl ScanJob {
    /// The scan of the directory at `path`, or of both roots for the root.
    fn covering(path: PathBuf) -> Self {
        if path.as_os_str().is_empty() {
            Self::Full
        } else {
            Self::Directory(path)
        }
    }

    /// This scan, or the scan of the directory above the first directory on
    /// the way down that either side's exclusion rules hide. A scan of a
    /// directory applies the rules to what is in it, but takes the directory
    /// itself as listed; one that a side hides, as a copy onto that side can
    /// create, would show there although a scan of both roots does not list
    /// it.
    fn past_hidden_directories(
        self,
        left_ignore: &mut crate::ignore::IgnoreMatcher,
        right_ignore: &mut crate::ignore::IgnoreMatcher,
    ) -> Self {
        let Self::Directory(path) = &self else {
            return self;
        };
        let hidden = [left_ignore, right_ignore]
            .into_iter()
            .filter_map(|rules| rules.first_hidden(path, true))
            .min_by_key(|hidden| hidden.components().count());
        match hidden.as_deref().and_then(std::path::Path::parent) {
            None => self,
            Some(above) if above.as_os_str().is_empty() => Self::Full,
            Some(above) => Self::Directory(above.to_path_buf()),
        }
    }
}

/// The deepest directory both relative paths are in; empty for the root.
pub(crate) fn common_ancestor(a: &std::path::Path, b: &std::path::Path) -> PathBuf {
    a.components()
        .zip(b.components())
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| x)
        .collect()
}

/// Start `job` as scan `generation`, superseding any in flight: walk `left`
/// and `right` on a blocking thread, reporting progress and then the aligned
/// tree, tagged with `generation`. The walk waits for `watch_ready`, so a
/// change made while it reads is watched for. Only the event loop
/// starts a scan, for what [`ScanState::take_next`] hands it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn start(
    job: ScanJob,
    left: PathBuf,
    right: PathBuf,
    precise: bool,
    mut left_ignore: crate::ignore::IgnoreMatcher,
    mut right_ignore: crate::ignore::IgnoreMatcher,
    generation: u64,
    watch_ready: Option<crate::watch::WatchReady>,
    tx: tokio::sync::mpsc::Sender<AppEvent>,
) {
    let (prog_tx, mut prog_rx) = tokio::sync::mpsc::channel::<usize>(100);
    let app_tx = tx.clone();
    tokio::spawn(async move {
        while let Some(count) = prog_rx.recv().await {
            if app_tx
                .send(AppEvent::ScanProgress { generation, count })
                .await
                .is_err()
            {
                break;
            }
        }
    });

    tokio::spawn(async move {
        if let Some(ready) = &watch_ready {
            ready.wait().await;
        }
        let root = tokio::task::spawn_blocking(move || {
            // Reads rule files, so off the event loop.
            let job = job.past_hidden_directories(&mut left_ignore, &mut right_ignore);
            let path = match &job {
                ScanJob::Full => PathBuf::new(),
                ScanJob::Directory(path) => path.clone(),
            };
            let mut on_progress = |count: usize| {
                let _ = prog_tx.try_send(count);
            };
            let scanned = crate::diff::align_directories(
                &left,
                &right,
                &path,
                precise,
                &mut left_ignore,
                &mut right_ignore,
                &mut on_progress,
            );
            (job, scanned)
        })
        .await;

        match root {
            Ok((job, Ok(node))) => {
                let node = Box::new(node);
                let event = match job {
                    ScanJob::Full => AppEvent::ScanFinished { generation, node },
                    ScanJob::Directory(path) => AppEvent::SubtreeScanFinished {
                        generation,
                        path,
                        node,
                    },
                };
                let _ = tx.send(event).await;
            }
            Ok((_, Err(err))) => {
                let _ = tx
                    .send(AppEvent::Error {
                        generation,
                        message: err.to_string(),
                    })
                    .await;
            }
            Err(err) => {
                let _ = tx
                    .send(AppEvent::Error {
                        generation,
                        message: err.to_string(),
                    })
                    .await;
            }
        }
    });
}

/// Carry out what changes left for the event loop: switch the terminal's
/// mouse capture, and start the next scan, which waits for `watch_ready`.
pub(crate) fn run_requests<G: crate::terminal::TerminalGuard>(
    app: &mut App,
    tx: &tokio::sync::mpsc::Sender<AppEvent>,
    watch_ready: Option<crate::watch::WatchReady>,
) {
    if let Some(on) = app.take_mouse_capture() {
        if let Err(error) = G::set_mouse_capture(on) {
            app.mouse_capture_failed(on, error);
        }
    }
    if let Some(job) = app.take_next_scan() {
        if app.changes_settled_before_scan() {
            return;
        }
        let generation = app.scan_mut().begin();
        let (left_ignore, right_ignore) = app.ignore_matchers();
        start(
            job,
            app.left_path().to_path_buf(),
            app.right_path().to_path_buf(),
            app.settings().scan_mode().is_precise(),
            left_ignore.clone(),
            right_ignore.clone(),
            generation,
            watch_ready,
            tx.clone(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app;
    use crate::terminal::TerminalGuard;
    use std::path::Path;

    /// Progress from a superseded scan must not overwrite the count of the
    /// one in flight.
    #[test]
    fn progress_from_a_superseded_scan_is_dropped() {
        let mut scan = ScanState::default();
        let stale = scan.begin();
        let current = scan.begin();

        scan.progress(current, 10);
        scan.progress(stale, 99);

        assert_eq!(scan.progress_count(), 10);
        assert!(!scan.finish(stale));
        assert!(scan.in_progress());
    }

    /// Asking again for a scan already asked for starts it once.
    #[test]
    fn a_scan_asked_for_twice_runs_once() {
        let mut scan = ScanState::default();
        scan.request_full();
        scan.request_full();

        assert_eq!(scan.take_next(), Some(ScanJob::Full));
        assert_eq!(scan.take_next(), None);
    }

    /// A scan of both roots covers a directory's, so it takes its place.
    #[test]
    fn a_full_scan_replaces_a_queued_directory_scan() {
        let mut scan = ScanState::default();
        scan.request_directory(PathBuf::from("dir"));
        scan.request_full();

        assert_eq!(scan.take_next(), Some(ScanJob::Full));
        assert_eq!(scan.take_next(), None);
    }

    /// Issue #362: a change scans its directory in the background, unless
    /// that scan would supersede another — then, as for a change at the
    /// root, the whole tree is scanned instead.
    #[test]
    fn a_directory_scan_widens_unless_it_runs_alone() {
        let mut scan = ScanState::default();
        scan.request_directory(PathBuf::from("dir"));
        assert_eq!(
            scan.take_next(),
            Some(ScanJob::Directory(PathBuf::from("dir")))
        );

        scan.request_directory(PathBuf::new());
        assert_eq!(scan.take_next(), Some(ScanJob::Full), "the root itself");

        scan.request_directory(PathBuf::from("dir"));
        scan.request_directory(PathBuf::from("other"));
        assert_eq!(
            scan.take_next(),
            Some(ScanJob::Full),
            "a second change would lose the first one's scan"
        );

        scan.begin();
        scan.request_directory(PathBuf::from("dir"));
        assert_eq!(
            scan.take_next(),
            Some(ScanJob::Full),
            "a scan in flight would be lost"
        );
    }

    /// Changes on disk scan the deepest directory holding them all, and the
    /// root when that is where they meet.
    #[test]
    fn changes_on_disk_scan_the_directory_covering_them() {
        let mut scan = ScanState::default();
        scan.request_after_change(PathBuf::from("a/b"));
        scan.request_after_change(PathBuf::from("a/c/d"));
        assert_eq!(
            scan.take_next(),
            Some(ScanJob::Directory(PathBuf::from("a")))
        );

        scan.request_after_change(PathBuf::from("a"));
        scan.request_after_change(PathBuf::from("b"));
        assert_eq!(scan.take_next(), Some(ScanJob::Full));

        scan.request_full();
        scan.request_after_change(PathBuf::from("a"));
        assert_eq!(scan.take_next(), Some(ScanJob::Full), "covered already");
    }

    /// A scan in flight may have read past a change, so the change is
    /// scanned once it finishes, rather than superseding it.
    #[test]
    fn a_change_during_a_scan_waits_for_it_to_finish() {
        let mut scan = ScanState::default();
        scan.request_directory(PathBuf::from("copied"));
        scan.take_next();
        let generation = scan.begin();

        scan.request_after_change(PathBuf::from("x/y"));
        scan.request_after_change(PathBuf::from("x/z"));
        assert_eq!(scan.take_next(), None, "the scan in flight goes on");

        assert!(scan.finish(generation));
        assert!(!scan.finished_for_change(), "the user asked for that one");
        assert_eq!(
            scan.take_next(),
            Some(ScanJob::Directory(PathBuf::from("x")))
        );
        let generation = scan.begin();
        assert!(scan.finish(generation));
        assert!(scan.finished_for_change());
    }

    /// A scan the user asked for is theirs even when a change on disk asked
    /// for it too, so it is not reported as one that followed the disk.
    #[test]
    fn a_scan_the_user_asked_for_is_not_one_for_a_change() {
        let mut scan = ScanState::default();
        scan.request_after_change(PathBuf::from("a"));
        scan.request_full();
        scan.take_next();
        let generation = scan.begin();
        assert!(scan.finish(generation));
        assert!(!scan.finished_for_change());

        scan.request_full();
        scan.request_after_change(PathBuf::from("a"));
        scan.take_next();
        let generation = scan.begin();
        assert!(scan.finish(generation));
        assert!(!scan.finished_for_change());
    }

    #[test]
    fn common_ancestor_meets_where_the_paths_part() {
        assert_eq!(
            common_ancestor(Path::new("a/b/c"), Path::new("a/b/d")),
            PathBuf::from("a/b")
        );
        assert_eq!(
            common_ancestor(Path::new("a"), Path::new("b")),
            PathBuf::new()
        );
        assert_eq!(
            common_ancestor(Path::new(""), Path::new("a")),
            PathBuf::new()
        );
    }

    /// A session on a file pair has no directories: whatever was asked for
    /// before it knew, and whatever is asked for after, never starts.
    #[test]
    fn a_file_pair_session_never_scans() {
        let mut scan = ScanState::default();
        scan.request_directory(PathBuf::from("dir"));
        scan.never_scan();
        assert_eq!(scan.take_next(), None);

        scan.request_full();
        scan.request_directory(PathBuf::from("dir"));
        scan.request_directory(PathBuf::new());
        scan.request_after_change(PathBuf::from("dir"));
        assert_eq!(scan.take_next(), None);
    }

    /// Start a full scan of two empty folders that waits for watches on the
    /// left one, being set up, for at most `budget`.
    fn start_waiting_scan(
        budget: std::time::Duration,
    ) -> (
        tokio::sync::mpsc::Receiver<AppEvent>,
        crate::watch::PendingSetup,
        [tempfile::TempDir; 2],
    ) {
        let (left, right) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (tx, rx) = tokio::sync::mpsc::channel(10);
        let (ready, setup) = crate::watch::pending_setup(left.path(), budget, tx.clone());
        start(
            ScanJob::Full,
            left.path().to_path_buf(),
            right.path().to_path_buf(),
            false,
            crate::ignore::IgnoreMatcher::default(),
            crate::ignore::IgnoreMatcher::default(),
            1,
            Some(ready),
            tx,
        );
        (rx, setup, [left, right])
    }

    /// The scan reads only once the watches are in place, so it misses no
    /// change, and the watches are kept.
    #[tokio::test]
    async fn a_scan_walks_only_once_the_watches_are_in_place() {
        let (mut rx, setup, _dirs) = start_waiting_scan(std::time::Duration::from_secs(30));

        let early = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await;
        assert!(early.is_err(), "the scan waits for the watches: {early:?}");

        assert!(setup.finish(), "watches set up in time are kept");
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("the scan runs once the watches are ready");
        assert!(
            matches!(event, Some(AppEvent::ScanFinished { generation: 1, .. })),
            "{event:?}"
        );
    }

    /// Watches that take longer than the budget do not hold the scan back:
    /// the user is told the folder is not watched, and they are dropped when
    /// they are done, since the scan did not wait.
    #[tokio::test]
    async fn a_scan_goes_ahead_without_watches_that_take_too_long() {
        let (mut rx, setup, dirs) = start_waiting_scan(std::time::Duration::from_millis(100));

        let event = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("the budget is spent");
        assert!(
            matches!(&event, Some(AppEvent::WatchTooSlow(dir)) if dir == dirs[0].path()),
            "{event:?}"
        );
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("the scan runs without the watches");
        assert!(
            matches!(event, Some(AppEvent::ScanFinished { .. })),
            "{event:?}"
        );
        assert!(!setup.finish(), "watches set up too late are dropped");
        assert!(rx.try_recv().is_err(), "nothing more is reported");
    }

    /// A scan of one directory hands back that directory, for the tree to
    /// graft, rather than a whole tree.
    #[tokio::test]
    async fn a_directory_scan_finishes_as_that_directory() {
        let (left, right) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::create_dir(left.path().join("dir")).unwrap();
        std::fs::create_dir(right.path().join("dir")).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(10);

        start(
            ScanJob::Directory(PathBuf::from("dir")),
            left.path().to_path_buf(),
            right.path().to_path_buf(),
            false,
            crate::ignore::IgnoreMatcher::default(),
            crate::ignore::IgnoreMatcher::default(),
            3,
            None,
            tx,
        );

        let event = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                match rx.recv().await.expect("the scan reports") {
                    AppEvent::ScanProgress { .. } => continue,
                    other => break other,
                }
            }
        })
        .await
        .expect("the scan finishes");
        match event {
            AppEvent::SubtreeScanFinished {
                generation, path, ..
            } => {
                assert_eq!(generation, 3);
                assert_eq!(path, PathBuf::from("dir"));
            }
            other => panic!("expected the directory's result, got {other:?}"),
        }
    }

    /// A scan of a directory one side's rules hide (a copy onto that side
    /// created it), or of one inside it, scans the directory above the
    /// hidden one instead, which leaves it out on that side as a scan of
    /// both roots does; at the top level, that is both roots. (`start` runs
    /// it; the tests leave `start` alone, as other branches change its
    /// arguments.)
    #[test]
    fn a_scan_of_a_hidden_directory_scans_the_one_above() {
        let (left, right) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(left.path().join(".gitignore"), "dist\n").unwrap();
        for root in [left.path(), right.path()] {
            std::fs::create_dir_all(root.join("bin/dist/sub")).unwrap();
            std::fs::write(root.join("bin/dist/sub/app.js"), "app").unwrap();
            std::fs::create_dir_all(root.join("dist")).unwrap();
        }
        let rules = |root: &Path| {
            crate::ignore::IgnoreMatcher::for_root(root.to_path_buf(), &[], true, &[]).unwrap()
        };
        let (mut left_rules, mut right_rules) = (rules(left.path()), rules(right.path()));
        let mut widened = |path: &str| {
            ScanJob::Directory(path.into())
                .past_hidden_directories(&mut left_rules, &mut right_rules)
        };

        assert_eq!(widened("bin/dist/sub"), ScanJob::Directory("bin".into()));
        assert_eq!(widened("dist"), ScanJob::Full);
        assert_eq!(widened("bin"), ScanJob::Directory("bin".into()));

        let node = crate::diff::align_directories(
            left.path(),
            right.path(),
            Path::new("bin"),
            false,
            &mut rules(left.path()),
            &mut rules(right.path()),
            &mut |_| {},
        )
        .unwrap();
        let dist = node
            .children
            .iter()
            .find(|child| child.name == "dist")
            .unwrap();
        assert!(dist.left.is_none() && dist.right.is_some(), "{dist:?}");
    }

    /// Issue #238: the Palette runs the same flow as the `c` key — persist,
    /// adopt, and leave exactly one background rescan for the event loop.
    #[test]
    fn test_palette_toggle_scan_persists_and_starts_exactly_one_rescan() {
        use crate::settings::ScanMode;
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::seeded(PathBuf::from("left"), PathBuf::from("right"));
        // The seeded config persists Precise, so the toggle lands on Fast.
        assert_eq!(app.settings().scan_mode(), ScanMode::Precise);
        let before = app.scan().generation();
        let (tx, _rx) = tokio::sync::mpsc::channel(8);

        let action = crate::commands::CommandEntry {
            key: "c".to_string(),
            label: "Toggle Scan Mode".to_string(),
            command: crate::commands::Command::ToggleScan,
            disabled_reason: None,
        };
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                crate::commands::Commands::new(tx)
                    .execute(
                        &mut app,
                        crate::commands::Invocation::Command(action.command),
                        &mut terminal,
                    )
                    .unwrap();
            });

        assert_eq!(app.settings().scan_mode(), ScanMode::Fast);
        assert_eq!(
            app.saved_settings().scan_mode,
            ScanMode::Fast,
            "the palette persists the new mode"
        );
        assert_eq!(
            app.take_pending(),
            (Some(crate::scan::ScanJob::Full), None),
            "exactly one background rescan"
        );
        assert_eq!(app.scan().generation(), before, "the event loop starts it");
    }

    /// The event loop starts the rescan a change asked for, once, and the
    /// request is gone afterwards.
    #[tokio::test]
    async fn a_requested_rescan_starts_one_scan() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::new(dir.path().join("left"), dir.path().join("right"));
        app.switch_scan_mode(crate::settings::ScanMode::Precise);
        app.switch_scan_mode(crate::settings::ScanMode::Fast);
        let before = app.scan().generation();
        let (tx, _rx) = tokio::sync::mpsc::channel(8);

        run_requests::<crate::test_support::RecordingTerminalGuard>(&mut app, &tx, None);

        assert_eq!(app.scan().generation(), before + 1);
        assert_eq!(app.take_pending(), (None, None));
    }

    fn select_config_row(app: &mut App, row: app::ConfigRowKind) {
        let idx = app.config_rows().iter().position(|r| *r == row).unwrap();
        app.config_mut().set_selected_idx(idx);
    }

    /// Turning mouse support off in Config releases the terminal's mouse
    /// capture right away, not at the next editor handoff.
    #[tokio::test]
    async fn the_mouse_row_switches_the_terminal_capture() {
        use crate::test_support::RecordingTerminalGuard;
        let mut app = App::new(PathBuf::from("left"), PathBuf::from("right"));
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        RecordingTerminalGuard::reset_log();

        select_config_row(&mut app, app::ConfigRowKind::Mouse);
        app.config_gesture(crate::app::ConfigGesture::Activate);
        run_requests::<RecordingTerminalGuard>(&mut app, &tx, None);

        assert_eq!(RecordingTerminalGuard::log(), ["mouse_capture(false)"]);
        assert!(!app.settings().mouse());
    }

    /// A terminal that cannot switch capture keeps what it does in effect,
    /// so mouse events are handled exactly when they arrive.
    #[tokio::test]
    async fn a_refused_mouse_switch_keeps_the_capture_in_effect() {
        struct Refusing;
        impl TerminalGuard for Refusing {
            fn acquire(_: bool) -> std::io::Result<Self> {
                Ok(Self)
            }
            fn set_mouse_capture(_: bool) -> std::io::Result<()> {
                Err(std::io::Error::other("no terminal"))
            }
        }
        let mut app = App::new(PathBuf::from("left"), PathBuf::from("right"));
        let (tx, _rx) = tokio::sync::mpsc::channel(8);

        select_config_row(&mut app, app::ConfigRowKind::Mouse);
        app.config_gesture(crate::app::ConfigGesture::Activate);
        run_requests::<Refusing>(&mut app, &tx, None);

        assert!(app.settings().mouse(), "capture is still on");
        assert!(!app.saved_settings().mouse, "the choice is still saved");
        let (toast, is_error) = app.status_toast().unwrap();
        assert!(is_error);
        assert_eq!(toast, "Cannot switch mouse support: no terminal");
    }
}
