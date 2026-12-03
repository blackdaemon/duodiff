//! The inline File Diff panel's own state: its enabled toggle, the row it
//! shows, and the background-open error it tracks against a row.
//!
//! Owned by `App`; production code reaches it only through the `App` methods
//! that wrap these (`App::sync_inline_file_diff` and friends).

use super::FlatRow;

/// What the inline File Diff panel shows for the selected Directory Tree row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InlineFileDiffState<'a> {
    /// No panel: disabled, or a different screen.
    Hidden,
    /// The panel stays up, with nothing to diff: the selected row is a
    /// directory, or nothing is selected. Kept on screen so moving through
    /// the tree does not make the panel flicker in and out.
    NoFile,
    Loading,
    /// The selected file could not be opened in the built-in diff.
    Unsupported(&'a str),
    /// The shared `FileDiffSession` is open on the selected row.
    Ready,
}

#[derive(Default)]
pub(crate) struct InlineFileDiffPanel {
    /// Whether the panel feature is enabled. Starts disabled; toggled
    /// through the `ToggleInlinePanel` Command (`i` by default). Enabling it
    /// does not by itself paint the panel — that still follows the selected
    /// row and the terminal's size.
    enabled: bool,
    /// The row as listed when the panel last asked the session to read it.
    /// A scan that lists the same file with other sizes or times no longer
    /// matches it, which is how the panel knows to read the file again. Kept
    /// apart from the session's opened row, which may follow the tree on its
    /// own.
    shown: Option<FlatRow>,
    /// A background read that failed, held against the row as it was listed
    /// then: `FileDiffSession` forgets the row once an open fails (ADR-0007),
    /// and the panel must not retry it every frame. A rescan that lists the
    /// row differently lets it be tried again.
    error: Option<(FlatRow, String)>,
}

impl InlineFileDiffPanel {
    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Flip the panel on or off, and report the new state. Hiding it forgets
    /// what it showed.
    pub(crate) fn toggle_enabled(&mut self) -> bool {
        self.enabled = !self.enabled;
        if !self.enabled {
            self.shown = None;
            self.error = None;
        }
        self.enabled
    }

    /// The row the panel last asked the session to read, as listed then.
    pub(crate) fn shown(&self) -> Option<&FlatRow> {
        self.shown.as_ref()
    }

    pub(crate) fn set_shown(&mut self, row: Option<FlatRow>) {
        self.shown = row;
    }

    /// The error held against `row`, if it is listed as it was when the
    /// read failed.
    pub(crate) fn error_for(&self, row: &FlatRow) -> Option<&str> {
        self.error
            .as_ref()
            .and_then(|(failed, message)| (failed == row).then_some(message.as_str()))
    }

    pub(crate) fn set_error(&mut self, row: FlatRow, message: String) {
        self.error = Some((row, message));
    }
}
