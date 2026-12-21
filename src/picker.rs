//! The Open screen: what a session compares, chosen in the terminal when the
//! command line names fewer than two paths.
//!
//! It runs before the session's [`crate::app::App`] exists, because an `App`
//! is built from both roots. This module holds the screen's state and what
//! each key does to it; `main` runs its loop on the terminal `run_app` takes
//! over afterwards, and `ui::draw_picker` paints it.

use crate::side::{Pair, Side};
use crate::text_input::TextInput;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::{is_separator, Path, PathBuf};

/// What a key on the Open screen led to.
#[derive(Debug, PartialEq, Eq)]
pub enum PickerOutcome<T> {
    /// Stay on the screen.
    Continue,
    /// Both paths were accepted: what the validator made of them.
    Done(T),
    /// Leave duodiff.
    Quit,
}

/// The Open screen's two path fields, which one takes typing, and what the
/// last Tab or compare had to say.
#[derive(Debug)]
pub struct PickerState {
    fields: Pair<TextInput>,
    focus: Side,
    /// The entries the last Tab matched, when it matched more than one.
    candidates: Vec<String>,
    /// Why the last compare could not start, worded as on the terminal.
    error: Option<String>,
    /// Where `~` points, read once.
    home: Option<PathBuf>,
}

impl PickerState {
    /// The screen for a command line that named `left` (or nothing), run
    /// from `cwd`. A field not named starts on `cwd`; typing goes to the
    /// first field still to fill.
    pub fn new(left: Option<&Path>, cwd: &Path) -> Self {
        Self::with_home(left, cwd, crate::settings::AppSettings::home_dir())
    }

    fn with_home(left: Option<&Path>, cwd: &Path, home: Option<PathBuf>) -> Self {
        // A directory ends in a separator, so the first Tab lists what is in it.
        let shown = |path: &Path| {
            let mut text = crate::app::display_path_with_tilde(path, home.as_deref());
            if path.is_dir() && !text.ends_with(is_separator) {
                text.push(separator_for(&text));
            }
            TextInput::from(text)
        };
        Self {
            fields: Pair::new(shown(left.unwrap_or(cwd)), shown(cwd)),
            focus: if left.is_some() {
                Side::Right
            } else {
                Side::Left
            },
            candidates: Vec::new(),
            error: None,
            home,
        }
    }

    /// The text in `side`'s field.
    pub fn field(&self, side: Side) -> &TextInput {
        self.fields.side(side)
    }

    /// The field that takes typing.
    pub fn focus(&self) -> Side {
        self.focus
    }

    /// The entries the last Tab matched in the focused field, when there was
    /// more than one.
    pub fn candidates(&self) -> &[String] {
        &self.candidates
    }

    /// Why the last compare could not start.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Apply one key press. Comparing hands both expanded paths to
    /// `validate`; its error stays on the screen until the next edit.
    pub fn handle_key<T>(
        &mut self,
        key: KeyEvent,
        validate: impl FnOnce(&Path, &Path) -> Result<T, String>,
    ) -> PickerOutcome<T> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => return PickerOutcome::Quit,
            KeyCode::Char('c') if ctrl => return PickerOutcome::Quit,
            // A chord is never text.
            KeyCode::Char(_) if ctrl || alt => {}
            KeyCode::Enter => match self.focus {
                Side::Left => self.focus_on(Side::Right),
                Side::Right => return self.compare(validate),
            },
            KeyCode::Tab => self.complete(),
            KeyCode::Up | KeyCode::Down | KeyCode::BackTab => self.focus_on(self.focus.other()),
            KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Delete => {
                self.fields.side_mut(self.focus).apply_edit(key.code);
                self.candidates.clear();
                self.error = None;
            }
            code => self.fields.side_mut(self.focus).apply_edit(code),
        }
        PickerOutcome::Continue
    }

    fn focus_on(&mut self, side: Side) {
        self.focus = side;
        self.candidates.clear();
    }

    fn compare<T>(
        &mut self,
        validate: impl FnOnce(&Path, &Path) -> Result<T, String>,
    ) -> PickerOutcome<T> {
        self.candidates.clear();
        if let Some(empty) = Side::BOTH
            .into_iter()
            .find(|side| self.fields.side(*side).trim().is_empty())
        {
            self.focus = empty;
            self.error = Some(format!(
                "Error: Cannot compare yet\nCause: the {} field is empty",
                side_label(empty)
            ));
            return PickerOutcome::Continue;
        }
        let paths = Pair::from_fn(|side| self.expand(self.fields.side(side)));
        if let Some(same) = same_path(&paths.left, &paths.right) {
            // Stay on the field Enter was pressed in: one of the two has to change.
            self.error = Some(format!(
                "Error: Cannot compare '{}' with '{}'\nCause: both name the same {same}",
                self.fields.left.trim(),
                self.fields.right.trim()
            ));
            return PickerOutcome::Continue;
        }
        match validate(&paths.left, &paths.right) {
            Ok(target) => PickerOutcome::Done(target),
            Err(error) => {
                // Typing goes where the fix most likely is: a path that is
                // not there.
                if let Some(missing) = Side::BOTH
                    .into_iter()
                    .find(|side| !paths.side(*side).exists())
                {
                    self.focus = missing;
                }
                self.error = Some(error);
                PickerOutcome::Continue
            }
        }
    }

    /// `text` as a path: a leading `~` is the home directory, and a trailing
    /// separator is dropped so a root never carries one.
    fn expand(&self, text: &str) -> PathBuf {
        let path = match (text.strip_prefix('~'), &self.home) {
            (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with(is_separator) => {
                home.join(rest.trim_start_matches(is_separator))
            }
            _ => PathBuf::from(text),
        };
        path.components().collect()
    }

    /// Complete the focused field's last path component from what is on disk:
    /// one match fills it in, several extend it as far as they agree and are
    /// listed. Dotfiles match only a prefix that starts with a dot.
    fn complete(&mut self) {
        let text = self.fields.side(self.focus).to_string();
        let sep = separator_for(&text);
        if text == "~" && self.home.is_some() {
            self.fields.side_mut(self.focus).set(format!("~{sep}"));
            return;
        }
        // Separators are ASCII, so one byte past one is a char boundary.
        let split = text.rfind(is_separator).map_or(0, |at| at + 1);
        let (dir, prefix) = text.split_at(split);
        let listed = if dir.is_empty() {
            PathBuf::from(".")
        } else {
            self.expand(dir)
        };
        let Ok(entries) = std::fs::read_dir(&listed) else {
            self.candidates.clear();
            return;
        };
        let mut matches: Vec<(bool, String)> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let visible = prefix.starts_with('.') || !name.starts_with('.');
                (visible && name.starts_with(prefix)).then(|| (!entry.path().is_dir(), name))
            })
            .collect();
        // Directories first, then files, each by name.
        matches.sort();
        let matches: Vec<String> = matches
            .into_iter()
            .map(|(is_file, name)| {
                if is_file {
                    name
                } else {
                    format!("{name}{sep}")
                }
            })
            .collect();
        let completed = match matches.as_slice() {
            [] => None,
            [only] => Some(only.clone()),
            many => Some(common_prefix(many).to_string()),
        };
        self.candidates = if matches.len() > 1 {
            matches
        } else {
            Vec::new()
        };
        if let Some(completed) = completed {
            let completed = format!("{dir}{completed}");
            if completed != text {
                self.fields.side_mut(self.focus).set(completed);
                self.error = None;
            }
        }
    }
}

/// `Some("directory")` or `Some("file")` when `left` and `right` are one
/// entry on disk, however each is spelled: comparing it with itself shows
/// nothing, so the Open screen does not leave for it.
fn same_path(left: &Path, right: &Path) -> Option<&'static str> {
    let left = std::fs::canonicalize(left).ok()?;
    let right = std::fs::canonicalize(right).ok()?;
    (left == right).then(|| if left.is_dir() { "directory" } else { "file" })
}

/// How the Open screen names a field.
pub fn side_label(side: Side) -> &'static str {
    match side {
        Side::Left => "Left",
        Side::Right => "Right",
    }
}

/// The separator to append in `text`: `/` where it already uses one or
/// starts from `~` (shown as `~/`), else the platform's own.
fn separator_for(text: &str) -> char {
    if text.contains('/') || text.starts_with('~') {
        '/'
    } else {
        std::path::MAIN_SEPARATOR
    }
}

/// The longest start every name shares, cut on a char boundary.
fn common_prefix(names: &[String]) -> &str {
    let Some((first, rest)) = names.split_first() else {
        return "";
    };
    let end = rest.iter().fold(first.len(), |end, name| {
        let shared: usize = first
            .chars()
            .zip(name.chars())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .sum();
        end.min(shared)
    });
    &first[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    type Paths = (PathBuf, PathBuf);

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// Press `code`; a compare accepts any pair and hands it back.
    fn press(state: &mut PickerState, code: KeyCode) -> PickerOutcome<Paths> {
        state.handle_key(key(code), |l, r| Ok((l.to_path_buf(), r.to_path_buf())))
    }

    fn type_text(state: &mut PickerState, text: &str) {
        for c in text.chars() {
            press(state, KeyCode::Char(c));
        }
    }

    fn clear_focused(state: &mut PickerState) {
        while !state.field(state.focus()).is_empty() {
            press(state, KeyCode::Backspace);
        }
    }

    fn picker_in(cwd: &Path) -> PickerState {
        PickerState::with_home(None, cwd, None)
    }

    #[test]
    fn with_no_paths_both_fields_start_on_the_current_directory_and_typing_goes_left() {
        let cwd = tempdir().unwrap();
        let state = picker_in(cwd.path());
        let shown = format!("{}{}", cwd.path().display(), std::path::MAIN_SEPARATOR);
        assert_eq!(state.field(Side::Left), shown.as_str());
        assert_eq!(state.field(Side::Right), shown.as_str());
        assert_eq!(state.focus(), Side::Left);
        assert_eq!(state.error(), None);
    }

    #[test]
    fn a_left_path_fills_the_left_field_and_typing_goes_right() {
        let home = tempdir().unwrap();
        let left = home.path().join("old");
        fs::create_dir(&left).unwrap();
        let state =
            PickerState::with_home(Some(&left), home.path(), Some(home.path().to_path_buf()));
        assert_eq!(state.field(Side::Left), "~/old/");
        assert_eq!(state.field(Side::Right), "~/");
        assert_eq!(state.focus(), Side::Right);
    }

    #[test]
    fn q_is_typed_and_a_chord_is_not() {
        let cwd = tempdir().unwrap();
        let mut state = picker_in(cwd.path());
        clear_focused(&mut state);
        assert_eq!(
            press(&mut state, KeyCode::Char('q')),
            PickerOutcome::Continue
        );
        let alt_x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT);
        let ctrl_q = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL);
        for chord in [alt_x, ctrl_q] {
            let outcome = state.handle_key(chord, |_, _| -> Result<(), String> { unreachable!() });
            assert_eq!(outcome, PickerOutcome::Continue);
        }
        let shift_q = KeyEvent::new(KeyCode::Char('Q'), KeyModifiers::SHIFT);
        state.handle_key(shift_q, |_, _| -> Result<(), String> { unreachable!() });
        assert_eq!(state.field(Side::Left), "qQ");
    }

    #[test]
    fn esc_and_ctrl_c_quit() {
        let cwd = tempdir().unwrap();
        let mut state = picker_in(cwd.path());
        assert_eq!(press(&mut state, KeyCode::Esc), PickerOutcome::Quit);
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        let outcome = state.handle_key(ctrl_c, |_, _| -> Result<(), String> { unreachable!() });
        assert_eq!(outcome, PickerOutcome::Quit);
    }

    #[test]
    fn arrows_switch_fields_and_enter_moves_on_before_it_compares() {
        let cwd = tempdir().unwrap();
        let mut state = picker_in(cwd.path());
        press(&mut state, KeyCode::Down);
        assert_eq!(state.focus(), Side::Right);
        press(&mut state, KeyCode::Up);
        assert_eq!(state.focus(), Side::Left);
        press(&mut state, KeyCode::BackTab);
        assert_eq!(state.focus(), Side::Right);
        press(&mut state, KeyCode::Up);

        assert_eq!(press(&mut state, KeyCode::Enter), PickerOutcome::Continue);
        assert_eq!(state.focus(), Side::Right);
        fs::create_dir(cwd.path().join("other")).unwrap();
        type_text(&mut state, "other");
        assert_eq!(
            press(&mut state, KeyCode::Enter),
            PickerOutcome::Done((cwd.path().to_path_buf(), cwd.path().join("other"))),
            "both fields compare, without their trailing separator"
        );
    }

    /// Enter in the Right field does not leave for one directory or file on
    /// both sides, however each is spelled; Enter in the Left field only
    /// moves on.
    #[test]
    fn the_same_path_on_both_sides_is_refused_on_compare() {
        let cwd = tempdir().unwrap();
        let mut state = picker_in(cwd.path());
        let never = |_: &Path, _: &Path| -> Result<(), String> {
            unreachable!("the same path is never validated")
        };

        assert_eq!(
            state.handle_key(key(KeyCode::Enter), never),
            PickerOutcome::Continue
        );
        assert_eq!(state.error(), None, "Enter in the Left field only moves on");
        assert_eq!(
            state.handle_key(key(KeyCode::Enter), never),
            PickerOutcome::Continue
        );
        let shown = state.field(Side::Left).to_string();
        assert_eq!(
            state.error(),
            Some(
                format!(
                    "Error: Cannot compare '{shown}' with '{shown}'\n\
                     Cause: both name the same directory"
                )
                .as_str()
            )
        );
        assert_eq!(state.focus(), Side::Right, "typing stays where Enter was");

        type_text(&mut state, ".");
        assert_eq!(state.error(), None, "the next edit clears it");
        state.handle_key(key(KeyCode::Enter), never);
        assert!(
            state.error().unwrap().ends_with("the same directory"),
            "a trailing `.` is still the same directory"
        );

        let file = format!("{shown}notes.txt");
        fs::write(cwd.path().join("notes.txt"), "").unwrap();
        for side in Side::BOTH {
            state.focus_on(side);
            clear_focused(&mut state);
            type_text(&mut state, &file);
        }
        state.handle_key(key(KeyCode::Enter), never);
        assert!(state.error().unwrap().ends_with("both name the same file"));
    }

    #[test]
    fn a_refused_pair_stays_on_screen_with_its_error_until_the_next_edit() {
        let cwd = tempdir().unwrap();
        let mut state = picker_in(cwd.path());
        press(&mut state, KeyCode::Down);
        type_text(&mut state, "nope");
        let outcome = state.handle_key(key(KeyCode::Enter), |_, _| -> Result<(), String> {
            Err("Error: Cannot open 'nope'".to_string())
        });
        assert_eq!(outcome, PickerOutcome::Continue);
        assert_eq!(state.error(), Some("Error: Cannot open 'nope'"));
        assert_eq!(state.focus(), Side::Right, "focus goes to the missing path");
        press(&mut state, KeyCode::Left);
        assert!(state.error().is_some(), "moving the cursor keeps it");
        press(&mut state, KeyCode::Backspace);
        assert_eq!(state.error(), None);
    }

    #[test]
    fn an_empty_field_is_named_instead_of_compared() {
        let cwd = tempdir().unwrap();
        let mut state = picker_in(cwd.path());
        clear_focused(&mut state);
        press(&mut state, KeyCode::Down);
        let outcome = state.handle_key(key(KeyCode::Enter), |_, _| -> Result<(), String> {
            unreachable!()
        });
        assert_eq!(outcome, PickerOutcome::Continue);
        assert_eq!(state.focus(), Side::Left);
        assert!(state.error().unwrap().contains("the Left field is empty"));
    }

    #[test]
    fn tab_completes_one_match_and_lists_several() {
        let cwd = tempdir().unwrap();
        let root = cwd.path();
        fs::create_dir_all(root.join("project-alpha/src")).unwrap();
        fs::create_dir(root.join("project-beta")).unwrap();
        fs::write(root.join("project-notes.txt"), "").unwrap();
        fs::write(root.join(".projectrc"), "").unwrap();
        let mut state = picker_in(root);
        let base = state.field(Side::Left).to_string();
        let sep = separator_for(&base);

        type_text(&mut state, "pro");
        press(&mut state, KeyCode::Tab);
        assert_eq!(
            state.field(Side::Left).to_string(),
            format!("{base}project-")
        );
        assert_eq!(
            state.candidates(),
            [
                format!("project-alpha{sep}"),
                format!("project-beta{sep}"),
                "project-notes.txt".to_string()
            ],
            "directories first, each with a separator; no dotfile"
        );

        type_text(&mut state, "a");
        assert!(state.candidates().is_empty(), "typing clears the list");
        press(&mut state, KeyCode::Tab);
        assert_eq!(
            state.field(Side::Left).to_string(),
            format!("{base}project-alpha{sep}")
        );
        press(&mut state, KeyCode::Tab);
        assert_eq!(
            state.field(Side::Left).to_string(),
            format!("{base}project-alpha{sep}src{sep}")
        );

        clear_focused(&mut state);
        type_text(&mut state, &format!("{base}.p"));
        press(&mut state, KeyCode::Tab);
        assert_eq!(
            state.field(Side::Left).to_string(),
            format!("{base}.projectrc"),
            "a dot prefix finds dotfiles"
        );
    }

    #[test]
    fn tab_completes_under_the_home_directory() {
        let home = tempdir().unwrap();
        fs::create_dir(home.path().join("work")).unwrap();
        let mut state =
            PickerState::with_home(None, Path::new("/"), Some(home.path().to_path_buf()));
        clear_focused(&mut state);
        type_text(&mut state, "~");
        press(&mut state, KeyCode::Tab);
        assert_eq!(state.field(Side::Left), "~/");
        type_text(&mut state, "w");
        press(&mut state, KeyCode::Tab);
        assert_eq!(state.field(Side::Left), "~/work/");

        press(&mut state, KeyCode::Down);
        clear_focused(&mut state);
        type_text(&mut state, "~");
        assert_eq!(
            press(&mut state, KeyCode::Enter),
            PickerOutcome::Done((home.path().join("work"), home.path().to_path_buf()))
        );
    }

    #[test]
    fn the_common_prefix_stops_where_names_part_and_on_a_char_boundary() {
        let names = ["café-1".to_string(), "café-2".to_string()];
        assert_eq!(common_prefix(&names), "café-");
        let names = ["éa".to_string(), "èb".to_string()];
        assert_eq!(common_prefix(&names), "");
    }
}
