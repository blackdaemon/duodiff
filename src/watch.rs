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
//!
//! Setting the watches up reads every directory below a root, which on a
//! network filesystem takes as long as a scan, so it runs off the event loop,
//! each root on its own watcher so a slow one holds no other back. A scan
//! waits for the watches, so a change made while it reads is never missed,
//! but only for [`SETUP_BUDGET`]: a root whose watches take longer is not
//! watched ([`WatchReady::wait`]). A root on a network filesystem is not
//! watched at all: its notifications only report changes made through this
//! machine's mount, never those made on the server or by another client.

use crate::app::App;
use crate::event::AppEvent;
use notify::Watcher as _;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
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

/// How long a scan waits for the watches before it starts without them. A
/// local tree is watched well within it; a root that takes longer is on a
/// filesystem too slow to set up watches on before every scan, typically a
/// network one this module does not recognise, and is left unwatched.
const SETUP_BUDGET: Duration = Duration::from_millis(1500);

/// The watchers the event loop keeps running for what the session compares.
#[derive(Default)]
pub(crate) struct Watching {
    /// What the watchers were started for, or what failed to start; they
    /// are not started again until the session wants something else
    /// watched.
    targets: Vec<WatchTarget>,
    /// One per target, in the same order.
    setups: Vec<Arc<Setup>>,
    /// When the scans stop waiting for `setups`.
    deadline: Option<tokio::time::Instant>,
    tx: Option<tokio::sync::mpsc::Sender<AppEvent>>,
}

/// The watcher for one target, set up on a blocking thread, and whether a
/// scan waited for it.
struct Setup {
    /// The target's directory, as the session names it.
    dir: PathBuf,
    state: Mutex<SetupState>,
    /// Turns true once the watcher is set up, abandoned, or stopped.
    done: tokio::sync::watch::Sender<bool>,
}

struct SetupState {
    phase: Phase,
    /// Dropping it stops the notifications and ends the task that gathers
    /// them.
    watcher: Option<notify::RecommendedWatcher>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Being set up, and scans wait for it.
    Pending,
    /// Set up in time: kept.
    Ready,
    /// A scan stopped waiting for it, so it could miss a change that scan
    /// made no note of: dropped when it is done.
    Abandoned,
    /// The session moved on to other targets: dropped.
    Stopped,
}

/// What became of a watcher whose setup finished.
#[derive(Debug, PartialEq, Eq)]
enum Finished {
    Kept,
    /// Finished after a scan stopped waiting, or the session moved on.
    Dropped,
}

impl Setup {
    fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            state: Mutex::new(SetupState {
                phase: Phase::Pending,
                watcher: None,
            }),
            done: tokio::sync::watch::Sender::new(false),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SetupState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Hand over the watcher, if one could be made: it is kept unless a scan
    /// stopped waiting for it or the session moved on.
    fn finish(&self, watcher: Option<notify::RecommendedWatcher>) -> Finished {
        let mut state = self.lock();
        let finished = match state.phase {
            Phase::Pending => {
                state.phase = Phase::Ready;
                state.watcher = watcher;
                Finished::Kept
            }
            Phase::Abandoned | Phase::Ready | Phase::Stopped => Finished::Dropped,
        };
        drop(state);
        self.done.send_replace(true);
        finished
    }

    /// A scan is starting without this watcher; whether that abandoned it,
    /// rather than finding it set up or stopped meanwhile.
    fn abandon(&self) -> bool {
        let mut state = self.lock();
        let pending = state.phase == Phase::Pending;
        if pending {
            state.phase = Phase::Abandoned;
        }
        pending
    }

    fn stop(&self) {
        let mut state = self.lock();
        state.phase = Phase::Stopped;
        state.watcher = None;
        drop(state);
        self.done.send_replace(true);
    }
}

/// What a scan waits for before it reads: the watchers being set up.
#[derive(Clone)]
pub(crate) struct WatchReady {
    setups: Vec<Arc<Setup>>,
    deadline: tokio::time::Instant,
    /// Where to say a directory is left unwatched.
    tx: tokio::sync::mpsc::Sender<AppEvent>,
}

impl WatchReady {
    /// Wait until every watcher is set up, so a change made while the scan
    /// reads is never missed, or until [`SETUP_BUDGET`] after they were
    /// started: a watcher not set up by then is abandoned, the user is told
    /// its directory is not watched, and the scan goes ahead without it.
    pub(crate) async fn wait(&self) {
        for setup in &self.setups {
            let mut done = setup.done.subscribe();
            let waited = tokio::time::timeout_at(self.deadline, done.wait_for(|done| *done));
            if waited.await.is_err() && setup.abandon() {
                let _ = self
                    .tx
                    .send(AppEvent::WatchTooSlow(setup.dir.clone()))
                    .await;
            }
        }
    }
}

impl Watching {
    /// What a scan starting now waits for; `None` when nothing is watched.
    pub(crate) fn ready(&self) -> Option<WatchReady> {
        Some(WatchReady {
            setups: self.setups.clone(),
            deadline: self.deadline?,
            tx: self.tx.clone()?,
        })
    }

    /// Stop watching, including watchers still being set up.
    fn stop(&mut self) {
        self.tx = None;
        for setup in self.setups.drain(..) {
            setup.stop();
        }
        self.deadline = None;
    }
}

/// Watch what the session wants watched now, starting, replacing, or
/// stopping the watchers when that changed. They are set up on blocking
/// threads; run it before starting a scan, and have the scan wait for
/// [`Watching::ready`].
pub(crate) fn run_requests(
    app: &mut App,
    watching: &mut Watching,
    tx: &tokio::sync::mpsc::Sender<AppEvent>,
) {
    // Tests drive the event loop on real folders and assert on what it does;
    // notifications arriving on their own would race those assertions.
    // `start` and `Setup` are exercised on their own below.
    if cfg!(test) {
        return;
    }
    let wanted = app.watch_targets();
    if wanted == watching.targets {
        return;
    }
    watching.stop();
    watching.targets = wanted;
    if watching.targets.is_empty() {
        return;
    }
    watching.setups = watching
        .targets
        .iter()
        .map(|target| Arc::new(Setup::new(target.dir.clone())))
        .collect();
    watching.deadline = Some(tokio::time::Instant::now() + SETUP_BUDGET);
    watching.tx = Some(tx.clone());
    let targets = watching.targets.clone();
    let setups = watching.setups.clone();
    let tx = tx.clone();
    tokio::task::spawn_blocking(move || set_up(targets, setups, tx));
}

/// Set up a watcher for each of `targets` on a thread of its own, except
/// those on a network filesystem, which the event loop is told about. A
/// target that does not exist is skipped: the scan reports a missing root.
fn set_up(
    targets: Vec<WatchTarget>,
    setups: Vec<Arc<Setup>>,
    tx: tokio::sync::mpsc::Sender<AppEvent>,
) {
    let mountinfo = if cfg!(target_os = "linux") {
        std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default()
    } else {
        String::new()
    };
    let mut remote = Vec::new();
    for (target, setup) in targets.into_iter().zip(setups) {
        let Ok(resolved) = std::fs::canonicalize(&target.dir) else {
            setup.finish(None);
            continue;
        };
        if let Some(fs_type) = mount_type(&mountinfo, &resolved).filter(|t| is_remote(t)) {
            remote.push((target.dir, fs_type));
            setup.finish(None);
            continue;
        }
        let tx = tx.clone();
        tokio::task::spawn_blocking(move || {
            let (watcher, error) = start(std::slice::from_ref(&target), tx.clone());
            if let (Finished::Kept, Some(error)) = (setup.finish(watcher), error) {
                let _ = tx.blocking_send(AppEvent::WatchFailed(error));
            }
        });
    }
    if !remote.is_empty() {
        let _ = tx.blocking_send(AppEvent::NotWatched(remote));
    }
}

/// The filesystem type of the mount `path` is on, from the contents of
/// `/proc/self/mountinfo`, which lists mounts in the order they were made:
/// of the mounts on or above `path`, the last one, which hides whatever was
/// mounted at or below its mount point before it.
fn mount_type(mountinfo: &str, path: &Path) -> Option<String> {
    let mut found = None;
    for line in mountinfo.lines() {
        let Some((mount, fs)) = line.split_once(" - ") else {
            continue;
        };
        let (Some(point), Some(fs_type)) = (mount.split(' ').nth(4), fs.split(' ').next()) else {
            continue;
        };
        if path.starts_with(unescape_mount_field(point)) {
            found = Some(fs_type);
        }
    }
    found.map(str::to_string)
}

/// A mountinfo field with its octal escapes (`\040` for a space) undone.
fn unescape_mount_field(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let octal = bytes
            .get(i + 1..i + 4)
            .filter(|digits| bytes[i] == b'\\' && digits.iter().all(|d| (b'0'..=b'7').contains(d)));
        match octal {
            Some(digits) => {
                out.push(
                    digits
                        .iter()
                        .fold(0u8, |n, d| n.wrapping_mul(8) + (d - b'0')),
                );
                i += 4;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether a filesystem of this type is served from another machine or from
/// a virtual machine's host, so its notifications miss every change not made
/// through this machine's mount.
fn is_remote(fs_type: &str) -> bool {
    matches!(
        fs_type,
        "nfs"
            | "nfs4"
            | "cifs"
            | "smb3"
            | "smbfs"
            | "ncpfs"
            | "9p"
            | "afs"
            | "ceph"
            | "glusterfs"
            | "lustre"
            | "gpfs"
            | "davfs"
            | "fuse.sshfs"
            | "fuse.rclone"
            | "fuse.s3fs"
            | "fuse.gcsfuse"
            | "fuse.glusterfs"
            | "fuse.davfs2"
            | "fuse.smbnetfs"
            | "fuse.curlftpfs"
            // Shares from a virtual machine's host, which changes made on the
            // host never reach.
            | "vboxsf"
            | "vmhgfs"
            | "fuse.vmhgfs-fuse"
            | "virtiofs"
            | "drvfs"
            | "prl_fs"
    )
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
            // A directory the user cannot read is skipped by the scan
            // without a word, so watching skips it the same way.
            Err(e) if is_unreadable(&e) => {}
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

/// Whether a watch failed only because a directory cannot be read.
fn is_unreadable(error: &notify::Error) -> bool {
    matches!(&error.kind, notify::ErrorKind::Io(io) if io.kind() == std::io::ErrorKind::PermissionDenied)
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

/// One watcher for `dir` still being set up, which a scan waits for until
/// `budget` from now, telling `tx` if it gives up; and the means to finish
/// setting it up.
#[cfg(test)]
pub(crate) fn pending_setup(
    dir: &Path,
    budget: Duration,
    tx: tokio::sync::mpsc::Sender<AppEvent>,
) -> (WatchReady, PendingSetup) {
    let setup = Arc::new(Setup::new(dir.to_path_buf()));
    let ready = WatchReady {
        setups: vec![Arc::clone(&setup)],
        deadline: tokio::time::Instant::now() + budget,
        tx,
    };
    (ready, PendingSetup(setup))
}

#[cfg(test)]
pub(crate) struct PendingSetup(Arc<Setup>);

#[cfg(test)]
impl PendingSetup {
    /// Finish setting the watcher up; whether it is kept.
    pub(crate) fn finish(&self) -> bool {
        self.0.finish(None) == Finished::Kept
    }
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

    const MOUNTINFO: &str = "\
22 1 0:21 / / rw,relatime shared:1 - btrfs /dev/nvme0n1p3 rw
40 22 0:35 / /home rw,relatime shared:2 - btrfs /dev/nvme0n1p3 rw
91 40 0:60 / /home/me/remote rw,nosuid shared:50 - fuse.sshfs me@host:/srv rw
92 40 0:61 / /home/me/my\\040share rw shared:51 - cifs //nas/share rw
93 22 0:62 / /mnt/data rw shared:52 - ext4 /dev/sdb1 rw
94 22 0:63 / /mnt/data rw shared:53 - nfs4 nas:/data rw
";

    /// The last mount on or above a path names its filesystem: the deepest
    /// one as mounts are usually made, or one mounted later over it.
    #[test]
    fn the_mount_holding_a_path_names_its_filesystem() {
        let at = |path: &str| mount_type(MOUNTINFO, Path::new(path));
        assert_eq!(at("/home/me/remote/src").as_deref(), Some("fuse.sshfs"));
        assert_eq!(at("/home/me/remotely").as_deref(), Some("btrfs"));
        assert_eq!(at("/home/me/my share/x").as_deref(), Some("cifs"));
        assert_eq!(at("/mnt/data/x").as_deref(), Some("nfs4"));
        assert_eq!(at("/etc").as_deref(), Some("btrfs"));
        assert_eq!(mount_type("", Path::new("/etc")), None);

        let hidden = "\
22 1 0:21 / / rw - btrfs /dev/nvme0n1p3 rw
93 22 0:62 / /mnt/data/sub rw - ext4 /dev/sdb1 rw
94 22 0:63 / /mnt/data rw - nfs4 nas:/data rw
";
        assert_eq!(
            mount_type(hidden, Path::new("/mnt/data/sub/x")).as_deref(),
            Some("nfs4"),
            "a mount over an ancestor hides the earlier one"
        );
    }

    #[test]
    fn network_filesystems_are_remote_and_local_ones_are_not() {
        for remote in ["nfs4", "cifs", "fuse.sshfs", "9p", "vboxsf", "virtiofs"] {
            assert!(is_remote(remote), "{remote}");
        }
        for local in ["ext4", "btrfs", "tmpfs", "fuse.gocryptfs", "fuseblk"] {
            assert!(!is_remote(local), "{local}");
        }
    }

    #[test]
    fn mountinfo_escapes_are_undone() {
        assert_eq!(unescape_mount_field("a\\040b\\011c\\134d"), "a b\tc\\d");
        assert_eq!(unescape_mount_field("plain\\x"), "plain\\x");
    }

    #[test]
    fn only_an_unreadable_directory_is_a_quiet_failure() {
        let denied = notify::Error::io(std::io::ErrorKind::PermissionDenied.into());
        assert!(is_unreadable(&denied));
        assert!(!is_unreadable(&notify::Error::new(
            notify::ErrorKind::MaxFilesWatch
        )));
        assert!(!is_unreadable(&notify::Error::generic("boom")));
    }

    /// Each setup is decided once: kept if it finishes before a scan stops
    /// waiting, dropped if after or if the session moved on.
    #[test]
    fn a_setup_is_kept_only_if_it_finishes_before_a_scan_gives_up() {
        let in_time = Setup::new(PathBuf::from("a"));
        assert_eq!(in_time.finish(None), Finished::Kept);
        assert!(!in_time.abandon(), "too late to abandon");
        assert_eq!(in_time.lock().phase, Phase::Ready);

        let late = Setup::new(PathBuf::from("a"));
        assert!(late.abandon());
        assert_eq!(late.finish(None), Finished::Dropped);

        let stopped = Setup::new(PathBuf::from("a"));
        stopped.stop();
        assert!(
            !stopped.abandon(),
            "a stopped setup is not reported as slow"
        );
        assert_eq!(stopped.finish(None), Finished::Dropped);
        assert!(
            *stopped.done.subscribe().borrow(),
            "a stopped setup holds no scan back"
        );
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
