# Features

What each part of `duodiff` does. Keys are listed in
[SHORTCUTS.md](SHORTCUTS.md); settings in [CONFIGURATION.md](CONFIGURATION.md).

## Directory Tree

Both trees are aligned row by row, so a matched pair, a difference, and a
missing entry all sit on the same line. The narrow column between the panes
marks each pair:

| Mark | Meaning |
| --- | --- |
| `=` | No difference found by the active scan mode. |
| `≈` | Content unverified — the bytes were not compared. |
| `≠` | A difference the scan established. |
| `<` / `>` | Present on the left / right side only. |
| `!` | One side is a file, the other a directory. |
| `Aa` | Case-only path mismatch or collision. |

Directories carry a `▸` / `▾` disclosure marker and a trailing `/`.

Scanning and checksums run on background threads, so the interface stays
responsive on large trees. Each pane's bottom border shows the selected row as
`n/N`; the footer shows a whole-tree inventory of leaf pairs.

## Scan modes

- **Fast** (default) compares size and modification time.
- **Precise** compares a streaming SHA-256 of the contents.

The choice persists. `--scan-mode <fast|precise>` overrides it for one session
without writing the config file.

`≈` is the honest answer when the bytes were not compared: in Fast mode the
sizes match but the timestamps differ; in Precise mode a side could not be read
or hashed. Switching to Precise mode resolves it.

## File Diff

A side-by-side, colour-coded diff of one file pair, with intraline
highlighting, next/previous change jumps, and full-file or collapsed context.
Change blocks can be staged to either side (`[` / `]`), undone, and saved.
Limits: UTF-8 text only, 10 MiB per side.

Two files on the command line open File Diff directly, and `q` / `Esc` then
quits. A file paired with a directory compares against the file of the same
name inside it, as `diff` does. `/dev/null` loads as an empty side and a pipe
such as `<(cmd)` is read once, so `duodiff` also works as
`git difftool --no-prompt -x duodiff`. A side that cannot be written — the null
device, a pipe, or a file you lack permission for — is marked `read-only` and
refuses staging, saving, and copying into it. Two arguments that name the same
directory or file, such as `.` and its full path, are refused.

## Sync

Copy a file or a whole directory between panes with `L` / `R`, or copy one
staged change block from the File Diff view. Every copy asks for confirmation
and re-scans afterwards. A directory copy follows the scan's own entry list, so
excluded paths and files created after the scan stay out of it. A copy onto a
side whose exclusion rules hide it (a `.gitignore` there listing its folder,
say) lands on disk but is not shown on that side, as no scan lists it; the
toast says so.
A copied file keeps its source's modified time, as `cp -p` does, so a fast
scan shows the pair as identical.

A copy runs in the background. One that takes longer than 300 ms shows a
progress popup: a bar filled by bytes, files and bytes copied out of what the
scan listed, and the time it has taken.
The tree stays browsable meanwhile. Another copy, swapping the panes, a rescan,
and saving wait until it finishes, and so does a rescan a Config change asks
for. Quitting stops the copy part way.

## Filter

`/` opens an inline filter bar over the tree, with an optional diffs-only mode.
Filtered rows are shown flat, as `parent › name` breadcrumbs.

## External tools

`D` opens the selected file pair in an external diff tool (`vim`, `nvim`,
`code`, `meld`, `bcomp`, `smerge`, `ksdiff`, `difft`); `E` opens the selected
file in `$VISUAL` or `$EDITOR`. `duodiff` leaves the terminal before spawning
either and restores it on return.

## Exclusions

Each root's nested `.gitignore` and `.duodiffignore` rules are read by default,
after a global exclusion list of common VCS and build artifacts. Both are
editable from the Config screen; `--exclude` adds session-only rules.

## Screens and chrome

- **Open** — started without two paths, `duodiff` asks for them: a Left and
  a Right field, both starting on the current directory (Left on the one path
  given), with `Tab` completion. A pair that cannot be compared — such as the
  same directory in both fields — stays on the screen with the reason.
- **Config** (`C`) — a flat settings screen that detects installed diff tools
  and persists every change immediately.
- **Command Palette** (`;`, `Ctrl+p`, right-click) — one searchable command
  surface for every screen. Commands that cannot run right now stay listed,
  carrying the reason.
- **Help** (`?`) — topic-based, per screen.
- **Theme** (`T`) — dark (default) or light; the choice persists.
- **Directory swap** (`s`) — swap the two roots and re-scan.

## Updates

An optional daily background check reports a newer GitHub release. Standalone
installs can update in place with `duodiff --upgrade`.
