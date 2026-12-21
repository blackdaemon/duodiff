//! Writing to either root on disk, safely: every copy stays inside the
//! destination root, a symlink is recreated rather than followed, a directory
//! copy takes exactly the entries the scan listed (Issue #235), a copied file
//! keeps its source's modified time, and a save lands all of its files or
//! none.

/// Copy exactly the entries the scan listed under a directory, relative to it.
///
/// `entries` comes from the scan snapshot, so nothing hidden by an exclusion and
/// nothing created since the scan is copied. Existing destination entries that
/// the scan did not list are left in place — that is what makes it a merge.
///
/// `on_progress` hears what has been copied so far after each chunk of a
/// file and after each entry, so a large copy can show how far it got.
pub(crate) fn copy_scanned_subtree(
    src_root: &std::path::Path,
    dst_root_dir: &std::path::Path,
    dst_root: &std::path::Path,
    entries: &[(std::path::PathBuf, bool)],
    on_progress: &mut dyn FnMut(Copied),
) -> std::io::Result<()> {
    let mut copier = Copier::new(on_progress);
    if !path_is_under(dst_root_dir, dst_root) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "copy destination escapes the target root",
        ));
    }
    remove_destination_symlink(dst_root_dir)?;
    std::fs::create_dir_all(dst_root_dir)?;
    for (relative, is_dir) in entries {
        let src = src_root.join(relative);
        let dst = dst_root_dir.join(relative);
        if !path_is_under(&dst, dst_root) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "copy destination escapes the target root",
            ));
        }
        if *is_dir {
            remove_destination_symlink(&dst)?;
            std::fs::create_dir_all(&dst)?;
            continue;
        }
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let meta = std::fs::symlink_metadata(&src)?;
        if meta.file_type().is_symlink() {
            // Replace only this validated leaf; never follow or delete through it.
            remove_destination_symlink(&dst)?;
            recreate_symlink(&src, &dst)?;
            copier.finished_link(meta.len());
        } else {
            remove_destination_symlink(&dst)?;
            copier.copy_file(&src, &dst)?;
            keep_modified_time(&meta, &dst);
        }
    }
    Ok(())
}

/// How much of a copy is done, or how much there is to do: the files (and
/// symlinks) it writes, and their bytes. Directories are not counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Copied {
    pub files: u64,
    pub bytes: u64,
}

/// Copies files in chunks, adding each chunk to the running total it
/// reports, so a single large file does not look stuck.
struct Copier<'a> {
    done: Copied,
    on_progress: &'a mut dyn FnMut(Copied),
    buffer: Vec<u8>,
}

impl<'a> Copier<'a> {
    const CHUNK: usize = 1 << 20;

    fn new(on_progress: &'a mut dyn FnMut(Copied)) -> Self {
        Self {
            done: Copied::default(),
            on_progress,
            buffer: Vec::new(),
        }
    }

    /// Copy the contents and permissions of `src` over `dst`, as
    /// [`std::fs::copy`] does.
    fn copy_file(&mut self, src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
        use std::io::{Read, Write};
        let mut from = std::fs::File::open(src)?;
        let permissions = from.metadata()?.permissions();
        let mut to = std::fs::File::create(dst)?;
        if self.buffer.is_empty() {
            self.buffer = vec![0; Self::CHUNK];
        }
        loop {
            let read = match from.read(&mut self.buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            to.write_all(&self.buffer[..read])?;
            self.done.bytes += read as u64;
            (self.on_progress)(self.done);
        }
        to.set_permissions(permissions)?;
        self.done.files += 1;
        (self.on_progress)(self.done);
        Ok(())
    }

    /// Count a recreated symlink, whose size the scan listed as its own.
    fn finished_link(&mut self, size: u64) {
        self.done.files += 1;
        self.done.bytes += size;
        (self.on_progress)(self.done);
    }
}

/// Give the file just copied to `dst` the modified time of its source, whose
/// metadata is `source`, as `cp -p` does: the copy holds the same content
/// as the source, and a fast scan, which trusts equal sizes and times, then
/// shows the pair as identical rather than not compared.
///
/// Best effort: a filesystem that refuses the time leaves the copy as it is,
/// which only shows as not compared in fast mode.
pub(crate) fn keep_modified_time(source: &std::fs::Metadata, dst: &std::path::Path) {
    let Ok(modified) = source.modified() else {
        return;
    };
    if let Ok(file) = open_to_set_times(dst) {
        let _ = file.set_modified(modified);
    }
}

/// Open `path` so its times can be set even when the copy made it read-only,
/// as a copy of a read-only source is.
fn open_to_set_times(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
        std::fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .open(path)
    }
    #[cfg(not(windows))]
    {
        // The owner may set a file's times through any descriptor.
        std::fs::File::open(path)
    }
}

/// Absolute, cwd-resolved, lexically normalized form of `path`.
///
/// Deliberately not canonicalized: resolving symlinks would show the user a
/// different identity from the one the copy actually writes (Issue #235).
pub(crate) fn absolute_lexical(path: &std::path::Path) -> std::path::PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("."))
            .join(path)
    };
    normalize_lexically(&joined)
}

pub(crate) fn normalize_lexically(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::{Component, PathBuf};
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => out.push(c.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(s) => out.push(s),
        }
    }
    out
}

pub(crate) fn path_is_under(path: &std::path::Path, root: &std::path::Path) -> bool {
    let path = normalize_lexically(path);
    let root = normalize_lexically(root);
    path.starts_with(&root)
}

/// Write every `(path, new_contents, original_contents)` triple, all-or-nothing.
///
/// Each file is staged into a sibling temporary file first, so nothing visible
/// changes until every write is known to have succeeded. If a replacement fails
/// part-way, the already-replaced files are restored from their originals rather
/// than leaving one side written and the other not (Issue #235).
pub(crate) fn commit_all_or_nothing(
    writes: &[(std::path::PathBuf, String, String)],
) -> std::io::Result<()> {
    use std::path::PathBuf;

    let mut temps: Vec<(PathBuf, PathBuf)> = Vec::new();
    let cleanup = |temps: &[(PathBuf, PathBuf)]| {
        for (temp, _) in temps {
            let _ = std::fs::remove_file(temp);
        }
    };

    for (path, contents, _) in writes {
        let parent = path.parent().unwrap_or_else(|| std::path::Path::new("."));
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "unnamed".to_string());
        let temp = parent.join(format!(".{file_name}.duodiff-tmp"));
        if let Err(e) =
            std::fs::create_dir_all(parent).and_then(|()| std::fs::write(&temp, contents))
        {
            cleanup(&temps);
            let _ = std::fs::remove_file(&temp);
            return Err(e);
        }
        temps.push((temp, path.clone()));
    }

    let mut replaced: Vec<usize> = Vec::new();
    for (i, (temp, path)) in temps.iter().enumerate() {
        if let Err(e) = std::fs::rename(temp, path) {
            // Put back whatever already moved, then drop the remaining temps.
            for &done in &replaced {
                let _ = std::fs::write(&temps[done].1, &writes[done].2);
            }
            cleanup(&temps[i..]);
            return Err(e);
        }
        replaced.push(i);
    }
    Ok(())
}

pub(crate) fn copy_entry_checked(
    src: &std::path::Path,
    dst: &std::path::Path,
    dst_root: &std::path::Path,
    on_progress: &mut dyn FnMut(Copied),
) -> std::io::Result<()> {
    let mut copier = Copier::new(on_progress);
    if !path_is_under(dst, dst_root) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "copy destination escapes the target root",
        ));
    }

    let meta = std::fs::symlink_metadata(src)?;
    let file_type = meta.file_type();
    if file_type.is_symlink() {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        remove_destination_symlink(dst)?;
        recreate_symlink(src, dst)?;
        copier.finished_link(meta.len());
        Ok(())
    } else if file_type.is_dir() {
        // The scan listed this entry as something else, so there is no
        // listing to copy from; walking the directory instead would copy
        // what the scan excludes (Issue #235).
        Err(std::io::Error::other(
            "it changed on disk after the last scan; rescan and copy again",
        ))
    } else if file_type.is_file() {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        remove_destination_symlink(dst)?;
        copier.copy_file(src, dst)?;
        keep_modified_time(&meta, dst);
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Source path not found on disk",
        ))
    }
}

fn recreate_symlink(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    let target = std::fs::read_link(src)?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, dst)
    }
    #[cfg(windows)]
    {
        // Prefer recreating the link; Windows may require elevated privileges.
        let meta = std::fs::symlink_metadata(src)?;
        // `is_dir` on symlink metadata reports the *target* type on Windows.
        if meta.file_type().is_dir() {
            std::os::windows::fs::symlink_dir(target, dst)
        } else {
            std::os::windows::fs::symlink_file(target, dst)
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (src, dst, target);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "symlink copy is not supported on this platform",
        ))
    }
}

/// Replace a destination link itself, never the file or directory it points to.
fn remove_destination_symlink(dst: &std::path::Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(dst) {
        Ok(meta) if meta.file_type().is_symlink() => std::fs::remove_file(dst),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_scanned_directory_copy_skips_entries_absent_from_the_snapshot() {
        use tempfile::tempdir;

        let left = tempdir().unwrap();
        let right = tempdir().unwrap();
        let source = left.path().join("project");
        std::fs::create_dir_all(source.join(".git")).unwrap();
        std::fs::write(source.join("visible.txt"), "copy me").unwrap();
        std::fs::write(source.join(".git/config"), "do not copy").unwrap();

        copy_scanned_subtree(
            &source,
            &right.path().join("project"),
            right.path(),
            &[(PathBuf::from("visible.txt"), false)],
            &mut |_| {},
        )
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(right.path().join("project/visible.txt")).unwrap(),
            "copy me"
        );
        assert!(
            !right.path().join("project/.git").exists(),
            "excluded .git must not be copied merely because it exists on disk"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_copy_replaces_destination_symlink_without_touching_its_target() {
        use std::os::unix::fs::symlink;
        use tempfile::tempdir;

        let source_dir = tempdir().unwrap();
        let destination_dir = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let source = source_dir.path().join("safe.txt");
        let destination = destination_dir.path().join("safe.txt");
        let outside_file = outside.path().join("outside.txt");
        std::fs::write(&source, "replacement").unwrap();
        std::fs::write(&outside_file, "must survive").unwrap();
        symlink(&outside_file, &destination).unwrap();

        copy_entry_checked(&source, &destination, destination_dir.path(), &mut |_| {}).unwrap();

        assert_eq!(
            std::fs::read_to_string(&destination).unwrap(),
            "replacement"
        );
        assert!(destination
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_file());
        assert_eq!(
            std::fs::read_to_string(outside_file).unwrap(),
            "must survive"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_scanned_copy_replaces_destination_root_symlink_without_walking_it() {
        use std::os::unix::fs::symlink;
        use tempfile::tempdir;

        let source_dir = tempdir().unwrap();
        let destination_dir = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let source = source_dir.path().join("project");
        let destination = destination_dir.path().join("project");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("visible.txt"), "safe copy").unwrap();
        symlink(outside.path(), &destination).unwrap();

        copy_scanned_subtree(
            &source,
            &destination,
            destination_dir.path(),
            &[(PathBuf::from("visible.txt"), false)],
            &mut |_| {},
        )
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(destination.join("visible.txt")).unwrap(),
            "safe copy"
        );
        assert!(
            !outside.path().join("visible.txt").exists(),
            "a destination root symlink must be replaced, not followed"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_scanned_copy_replaces_destination_directory_symlink_without_walking_it() {
        use std::os::unix::fs::symlink;
        use tempfile::tempdir;

        let source_dir = tempdir().unwrap();
        let destination_dir = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let source = source_dir.path().join("project");
        let destination = destination_dir.path().join("project");
        std::fs::create_dir_all(source.join("nested")).unwrap();
        std::fs::create_dir(&destination).unwrap();
        std::fs::write(source.join("nested/visible.txt"), "safe copy").unwrap();
        symlink(outside.path(), destination.join("nested")).unwrap();

        copy_scanned_subtree(
            &source,
            &destination,
            destination_dir.path(),
            &[
                (PathBuf::from("nested"), true),
                (PathBuf::from("nested/visible.txt"), false),
            ],
            &mut |_| {},
        )
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(destination.join("nested/visible.txt")).unwrap(),
            "safe copy"
        );
        assert!(
            !outside.path().join("visible.txt").exists(),
            "a destination directory symlink must be replaced, not followed"
        );
    }

    #[test]
    fn test_path_is_under_lexical() {
        let root = std::path::Path::new("/tmp/root");
        assert!(path_is_under(std::path::Path::new("/tmp/root"), root));
        assert!(path_is_under(std::path::Path::new("/tmp/root/a/b"), root));
        assert!(!path_is_under(
            std::path::Path::new("/tmp/root/../escape"),
            root
        ));
        assert!(!path_is_under(std::path::Path::new("/tmp/other"), root));
    }

    #[cfg(unix)]
    #[test]
    fn test_copy_recreates_symlink_not_target_tree() {
        use std::os::unix::fs::symlink;
        use tempfile::tempdir;

        let left = tempdir().unwrap();
        let right = tempdir().unwrap();
        let outside = tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "secret").unwrap();
        // Symlink inside left pointing at outside dir
        symlink(outside.path(), left.path().join("link_out")).unwrap();

        // Copying the symlink should recreate the link, not walk outside.
        copy_entry_checked(
            &left.path().join("link_out"),
            &right.path().join("link_out"),
            right.path(),
            &mut |_| {},
        )
        .unwrap();
        assert!(right
            .path()
            .join("link_out")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink());
        // Destination must not materialize secret.txt as a regular copied tree.
        assert!(
            !right.path().join("link_out").join("secret.txt").is_file()
                || std::fs::symlink_metadata(right.path().join("link_out"))
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(false)
        );
    }

    /// A file with its modified time set an hour back, for a copy to keep.
    fn file_from_an_hour_ago(path: &std::path::Path) -> std::time::SystemTime {
        std::fs::write(path, "content").unwrap();
        let earlier = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(earlier)
            .unwrap();
        std::fs::metadata(path).unwrap().modified().unwrap()
    }

    fn modified(path: &std::path::Path) -> std::time::SystemTime {
        std::fs::metadata(path).unwrap().modified().unwrap()
    }

    /// Tests call `keep_modified_time` after a plain copy: the copy
    /// functions call it the same way, and their signatures differ between
    /// the branches this one merges with.
    fn copy_keeping_time(source: &std::path::Path, copy: &std::path::Path) {
        std::fs::copy(source, copy).unwrap();
        keep_modified_time(&std::fs::symlink_metadata(source).unwrap(), copy);
    }

    #[test]
    fn a_copied_file_keeps_its_modified_time() {
        let left = tempfile::tempdir().unwrap();
        let right = tempfile::tempdir().unwrap();
        let earlier = file_from_an_hour_ago(&left.path().join("a.txt"));

        copy_keeping_time(&left.path().join("a.txt"), &right.path().join("a.txt"));

        assert_eq!(modified(&right.path().join("a.txt")), earlier);
    }

    /// A copy of a read-only file is read-only too, and still gets the time.
    #[test]
    fn a_copied_read_only_file_keeps_its_modified_time() {
        let left = tempfile::tempdir().unwrap();
        let right = tempfile::tempdir().unwrap();
        let source = left.path().join("a.txt");
        let earlier = file_from_an_hour_ago(&source);
        let mut permissions = std::fs::metadata(&source).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&source, permissions).unwrap();

        let copied = right.path().join("a.txt");
        copy_keeping_time(&source, &copied);

        assert!(std::fs::metadata(&copied).unwrap().permissions().readonly());
        assert_eq!(modified(&copied), earlier);
    }

    /// An entry the scan saw as a file but that is now a directory is not
    /// copied: there is no scan listing to copy it from, and walking it would
    /// take what the scan excludes (Issue #235).
    #[test]
    fn a_directory_the_scan_did_not_list_is_not_copied() {
        let left = tempfile::tempdir().unwrap();
        let right = tempfile::tempdir().unwrap();
        let source = left.path().join("was_a_file");
        std::fs::create_dir_all(source.join(".git")).unwrap();
        std::fs::write(source.join(".git/config"), "secret").unwrap();

        let error = copy_entry_checked(
            &source,
            &right.path().join("was_a_file"),
            right.path(),
            &mut |_| {},
        )
        .unwrap_err();

        assert_eq!(
            error.to_string(),
            "it changed on disk after the last scan; rescan and copy again"
        );
        assert!(!right.path().join("was_a_file").exists());
    }

    /// A copy reports its running total as it writes, a large file chunk by
    /// chunk, and ends at what it wrote.
    #[test]
    fn a_copy_reports_its_progress_up_to_the_total() {
        let left = tempfile::tempdir().unwrap();
        let right = tempfile::tempdir().unwrap();
        let source = left.path().join("log");
        std::fs::create_dir_all(source.join("sub")).unwrap();
        let big = vec![7u8; Copier::CHUNK * 2 + 10];
        std::fs::write(source.join("sub/big.log"), &big).unwrap();
        std::fs::write(source.join("small.log"), "abc").unwrap();
        let mut reports = Vec::new();

        copy_scanned_subtree(
            &source,
            &right.path().join("log"),
            right.path(),
            &[
                (PathBuf::from("small.log"), false),
                (PathBuf::from("sub"), true),
                (PathBuf::from("sub/big.log"), false),
            ],
            &mut |done| reports.push(done),
        )
        .unwrap();

        let total = Copied {
            files: 2,
            bytes: big.len() as u64 + 3,
        };
        assert_eq!(reports.last(), Some(&total));
        assert!(
            reports.iter().filter(|done| done.files == 1).count() >= 3,
            "the big file reports each chunk: {reports:?}"
        );
        assert!(reports.windows(2).all(|w| w[0].bytes <= w[1].bytes));
        assert_eq!(
            std::fs::read(right.path().join("log/sub/big.log")).unwrap(),
            big
        );
    }

    /// Like `fs::copy`, a copy keeps the source's permissions.
    #[cfg(unix)]
    #[test]
    fn a_copied_file_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let left = tempfile::tempdir().unwrap();
        let right = tempfile::tempdir().unwrap();
        let source = left.path().join("run.sh");
        std::fs::write(&source, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o751)).unwrap();

        copy_entry_checked(
            &source,
            &right.path().join("run.sh"),
            right.path(),
            &mut |_| {},
        )
        .unwrap();

        let mode = std::fs::metadata(right.path().join("run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o751);
    }

    /// A copy whose destination leaves the target root is refused.
    #[test]
    fn a_copy_outside_the_target_root_is_refused() {
        let left = tempfile::tempdir().unwrap();
        let right = tempfile::tempdir().unwrap();
        let source = left.path().join("a.txt");
        std::fs::write(&source, "a").unwrap();

        let error = copy_entry_checked(
            &source,
            &right.path().join("../a.txt"),
            right.path(),
            &mut |_| {},
        )
        .unwrap_err();

        assert!(error.to_string().contains("escapes"), "{error}");
    }
}
