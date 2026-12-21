//! The Open screen's painting: the Left and Right path fields with the
//! focused one's Tab matches, the last compare's error, and its keys, with
//! geometry from `layout` and content from the borrowed `PickerView`
//! (ADR-0001). It runs before a session exists, so it has no Config or Help
//! links.

use super::*;

/// Paint the Open screen: a top bar naming it, the Left and Right path
/// fields with the focused one's Tab matches, the last compare's error, and a
/// footer of its keys. It has no Config or Help links: neither screen exists
/// before a session does.
pub fn draw_picker(f: &mut Frame, view: &crate::view::PickerView<'_>) {
    const LABEL_WIDTH: usize = 7;
    let theme = view.theme;
    f.render_widget(Block::default().style(theme.base_style()), f.area());
    let layout = crate::layout::open_layout(f.area());

    f.render_widget(
        Paragraph::new(Span::styled(
            " duodiff - Open ",
            Style::default().fg(theme.emphasis).bold(),
        )),
        layout.top_bar,
    );

    let block = Block::default()
        .title(" Choose what to compare ")
        .borders(Borders::ALL)
        .padding(Padding::symmetric(1, 1));
    let inner = block.inner(layout.body);
    f.render_widget(block, layout.body);

    let text_width = (inner.width as usize).saturating_sub(LABEL_WIDTH);
    let mut lines = Vec::new();
    for side in Side::BOTH {
        let focused = side == view.focus;
        let label_style = if focused {
            Style::default().fg(theme.accent).bold()
        } else {
            Style::default().fg(theme.muted)
        };
        let label = format!("{:<LABEL_WIDTH$}", crate::picker::side_label(side));
        let mut spans = vec![Span::styled(label, label_style)];
        let input = *view.fields.side(side);
        if focused {
            spans.extend(text_input_spans(
                &input_window(input, text_width),
                Style::default().fg(theme.accent),
            ));
        } else {
            spans.push(Span::raw(path_tail(input, text_width)));
        }
        lines.push(Line::from(spans));
        if focused && !view.candidates.is_empty() {
            lines.push(Line::from(vec![
                Span::raw(" ".repeat(LABEL_WIDTH)),
                Span::styled(
                    candidates_line(view.candidates, text_width),
                    Style::default().fg(theme.dim),
                ),
            ]));
        }
    }
    let fields_height = u16::try_from(lines.len()).unwrap_or(u16::MAX);
    f.render_widget(Paragraph::new(lines), inner);

    if let Some(error) = view.error {
        let below = inner.height.saturating_sub(fields_height + 1);
        let area = Rect {
            y: inner.y + fields_height + 1,
            height: below,
            ..inner
        };
        f.render_widget(
            Paragraph::new(error)
                .style(Style::default().fg(theme.error))
                .wrap(Wrap { trim: false }),
            area,
        );
    }

    let enter = match view.focus {
        Side::Left => "next",
        Side::Right => "compare",
    };
    let hints = [
        ("Tab", "complete"),
        ("↑↓", "field"),
        ("Enter", enter),
        ("Esc", "quit"),
    ];
    let mut spans = Vec::new();
    for (i, (key, label)) in hints.iter().enumerate() {
        spans.push(Span::styled(
            format!(" {key} "),
            Style::default().fg(theme.accent).bold(),
        ));
        let sep = if i + 1 < hints.len() { "  ·  " } else { "" };
        spans.push(Span::raw(format!("{label}{sep}")));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), layout.footer);
}

/// The part of `input` a field `width` columns wide shows: scrolled so the
/// cursor, and the cell it sits on, stay in view.
fn input_window(
    input: &crate::text_input::TextInput,
    width: usize,
) -> crate::text_input::TextInput {
    use unicode_width::UnicodeWidthChar;
    let chars: Vec<char> = input.chars().collect();
    let cursor = input.cursor().min(chars.len());
    let mut start = 0;
    let mut before: usize = chars[..cursor].iter().filter_map(|c| c.width()).sum();
    while start < cursor && before + 1 > width {
        before -= chars[start].width().unwrap_or(0);
        start += 1;
    }
    let mut window = crate::text_input::TextInput::from(chars[start..].iter().collect::<String>());
    window.home();
    for _ in start..cursor {
        window.right();
    }
    window
}

/// `path` cut from the left to `width` columns, so its last components show.
fn path_tail(path: &str, width: usize) -> String {
    if path.width() <= width {
        return path.to_string();
    }
    let tail = crate::fit::take_suffix_by_width(path, width.saturating_sub(1));
    format!("…{tail}")
}

/// Tab's matches on one line of `width` columns, with how many did not fit.
fn candidates_line(candidates: &[String], width: usize) -> String {
    let mut line = String::new();
    for (i, name) in candidates.iter().enumerate() {
        let gap = if line.is_empty() { "" } else { "  " };
        let left_over = candidates.len() - i - 1;
        let more = if left_over == 0 {
            String::new()
        } else {
            format!("  +{left_over} more")
        };
        if line.width() + gap.width() + name.width() + more.width() > width {
            let more = format!("{gap}+{} more", candidates.len() - i);
            return crate::fit::truncate_to_width(&format!("{line}{more}"), width);
        }
        line.push_str(gap);
        line.push_str(name);
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    #[test]
    fn the_open_screen_shows_both_fields_tab_matches_the_error_and_its_keys() {
        use crate::side::Pair;
        use crate::text_input::TextInput;
        let left = TextInput::from("~/projects/site-v");
        let right = TextInput::from("~/projects/");
        let candidates: Vec<String> = (1..=30).map(|n| format!("site-v{n}/")).collect();
        let view = crate::view::PickerView {
            fields: Pair::new(&left, &right),
            focus: Side::Left,
            candidates: &candidates,
            error: Some("Error: Cannot open 'x'\nCause: the path does not exist"),
            theme: Theme::DARK,
        };
        let mut terminal = Terminal::new(TestBackend::new(60, 14)).unwrap();
        terminal.draw(|f| draw_picker(f, &view)).unwrap();
        let rows: Vec<String> = (0..14)
            .map(|y| {
                (0..60)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                    .collect()
            })
            .collect();
        let frame = rows.join("\n");
        assert!(rows[0].starts_with(" duodiff - Open"));
        assert!(frame.contains("Left   ~/projects/site-v"));
        assert!(frame.contains("Right  ~/projects/"));
        let matches = rows.iter().find(|row| row.contains("site-v1/")).unwrap();
        assert!(
            matches.contains("more"),
            "matches that do not fit are counted"
        );
        assert!(frame.contains("Error: Cannot open 'x'"));
        assert!(frame.contains("Cause: the path does not exist"));
        assert!(rows[13].contains("Tab complete"));
        assert!(rows[13].contains("Enter next"), "Enter on Left moves on");
        assert!(rows[13].contains("Esc quit"));
    }

    #[test]
    fn a_long_path_scrolls_to_keep_the_cursor_in_its_field() {
        let input = crate::text_input::TextInput::from("/a/very/long/path/to/somewhere");
        let window = input_window(&input, 10);
        assert_eq!(&*window, "somewhere");
        assert_eq!(window.cursor(), 9, "the cursor stays on the end");
        let mut input = input;
        input.home();
        let window = input_window(&input, 10);
        assert_eq!(&*window, "/a/very/long/path/to/somewhere");
        assert_eq!(window.cursor(), 0);
        assert_eq!(path_tail("/a/very/long", 8), "…ry/long");
    }
}
