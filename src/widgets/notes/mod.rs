// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 ntrospect0
// Copyright (C) 2026 nicococo

//! Notes widget — a vim-flavoured notepad with multi-note
//! navigation. Notes live as one `.md` file per note under
//! `<root>/<instance>/`, where `root` defaults to `~/.docket/notes` and
//! is overridable in `notes.toml` via `notes_dir = "..."`. The
//! filesystem is the source of truth, and the widget reloads from disk
//! on startup. If the configured directory can't be created the widget
//! falls back to `~/.docket/notes`, and as a final fallback
//! `~/.config/docket/notes` — surfacing a title-bar toast either way.
//!
//! ## Modes
//!
//! - **Normal** (default): hjkl/arrow cursor motion, `i` enters insert,
//!   `dd` deletes the current line, `gg`/`G` jump to top/bottom, `y`
//!   yanks the active note to the clipboard, `+`/`-` create/delete a
//!   note (delete prompts a modal confirm), `h`/`l` at the left/right
//!   boundary toggles focus between the list column and the content pane.
//! - **Insert**: typing inserts at the cursor, Backspace deletes the
//!   char before the cursor, Enter splits the line, arrows move the
//!   cursor, ESC returns to normal.
//!
//! ## Layout
//!
//! Wide panes (≥ 60 cols) render a left list column plus right content
//! pane. Narrow panes render content only; the list is reachable via
//! the auto-resize once the pane grows.
//!
//! ## Persistence
//!
//! Saves are debounced via "save on every change" plus an explicit
//! save when leaving insert mode. The atomic-write helper in `store`
//! keeps partial writes from corrupting a note.
//!
//! ## Board mode
//!
//! Any note can be rendered as a kanban-style board instead of flat
//! text — `t` toggles it. The note stays a plain `.md` file; board is
//! purely a way of viewing and navigating the same body (see
//! `board.rs`):
//!
//! - A `<!-- board -->` marker right after the title (line 1) flags
//!   the note as a board.
//! - Every `## Heading` line becomes a column, in the order it
//!   appears.
//! - `- [ ] ...` / `- [x] ...` lines under a heading become that
//!   column's cards.
//!
//! In Normal mode, `h`/`j`/`k`/`l` select a card/column, `space`/`x`
//! toggles a card's checkbox, `H`/`L` move the selected card to the
//! adjacent column, and `o` appends a new card and drops into Insert
//! mode. Insert mode always uses the flat editor — adding headings or
//! editing card text still happens as plain text editing, the same as
//! any other note.
//!
//! A card's text can reference another note with an Obsidian-style
//! `[[Note Name]]` wikilink — `e`/`Enter` opens a scrollable overlay
//! showing every linked note's full body (resolved by exact title
//! match against loaded notes; unresolved links show "not found").
//! Any key other than `j`/`k` closes it.
//!
//! Columns are rendered as bordered, colour-coded boxes (cycling a
//! fixed accent palette) with a blank gap between them so adjacent
//! columns read as distinct cards rather than a fused block.

pub mod board;
pub(crate) mod dispatch;
pub mod store;
pub mod tree;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use async_trait::async_trait;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap},
    Frame,
};
use serde::Deserialize;

use crate::theme::Theme;
use crate::ui::{apply_title_row, MetadataEmphasis};

use self::store::Note;
use self::tree::TreeRow;

use super::{AppContext, EventResult, Widget, WidgetCtx};

pub const KIND: &str = "notes";

/// User-facing config under `~/.config/docket/notes.toml` (or
/// `notes@<instance>.toml`). All fields optional; the widget is
/// usable with an empty file.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct NotesConfig {
    /// On-disk root for note files (the `<instance>/` subdir lives
    /// inside this). Leading `~/` is expanded against `$HOME`. Empty
    /// or absent → the built-in default `~/.docket/notes`. Unwritable
    /// values fall back through the chain documented on
    /// [`store::resolve_root`].
    #[serde(default)]
    pub notes_dir: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    /// Per-widget `Shift+<letter>` shortcut preferences. Empty falls
    /// through to a built-in default list.
    #[serde(default)]
    pub shortcuts: Vec<char>,
}

/// Below this total pane width (in cells) the list column hides and
/// only the content pane is rendered. Above it the list takes up to
/// `LIST_COL_TARGET` cells (capped at `LIST_COL_PCT_OF_PANE` percent
/// of the pane). Picked so a 60-col pane still leaves a usable
/// content area and very wide panes don't waste real estate on the
/// list column.
const LIST_HIDE_BELOW: u16 = 60;
const LIST_COL_TARGET: u16 = 28;
const LIST_COL_PCT_OF_PANE: u16 = 35;

/// Max wrapped rows for a single list entry's title. Hanging indent
/// aligns continuations under the title's first character.
const LIST_WRAP_MAX_LINES: usize = 3;

/// Selection caret for the active list entry when the list has
/// sub-focus. Matches the stocks widget's `▸ ` marker for consistency.
/// All other first-line states use `LIST_PLAIN_PREFIX` so titles
/// across entries vertically align at column 2. Continuation rows
/// (for entries whose title wraps to multiple visual rows) use
/// `LIST_CONT_INDENT` which is one cell wider — that extra cell
/// visually separates a wrapped continuation from the next entry's
/// first line.
const LIST_CARET: &str = "▸ ";
const LIST_PLAIN_PREFIX: &str = "  ";
const LIST_CONT_INDENT: &str = "   ";
const LIST_PREFIX_W: usize = 2;
const LIST_CONT_W: usize = 3;

const TREE_EXPANDED: &str = "▾ ";
const TREE_COLLAPSED: &str = "▸ ";
const TREE_LEAF: &str = "· ";

/// Cycled per-column accent color in board rendering — same "light,
/// distinct hues" formula as the calendar widget's per-calendar
/// palette (`widgets::calendar::colors::DEFAULT_PALETTE`), reused
/// here for visual consistency across the app rather than inventing
/// a second color scheme.
const BOARD_COLUMN_PALETTE: [Color; 6] = [
    Color::LightCyan,
    Color::LightGreen,
    Color::LightYellow,
    Color::LightMagenta,
    Color::LightBlue,
    Color::LightRed,
];

/// Hanging-indent width used when the content pane auto-wraps a long
/// source line onto multiple visual rows. Continuation rows get this
/// many spaces of left padding so wrapped text aligns under the
/// source line's first character.
const CONTENT_HANGING_INDENT: usize = 2;

/// One blank row at the top of each sub-pane gives the content + list
/// some breathing room below the title border.
const PANE_TOP_PAD: u16 = 1;

/// Matching blank row at the bottom for visual balance with the top pad.
const PANE_BOTTOM_PAD: u16 = 0;

/// One-cell pad on each side of the vertical separator between list
/// and content so neither pane's text crowds the divider.
const SEP_SIDE_PAD: u16 = 1;

/// One-cell pad on the right edge of the content pane so the rightmost
/// character (or the cursor) doesn't sit flush against the border.
const CONTENT_RIGHT_PAD: u16 = 1;

/// Rows reserved at the bottom of the list pane for the
/// `+ new · - delete` footer hint (1 blank spacer row + 1 label row).
const LIST_FOOTER_ROWS: u16 = 2;

/// Rows reserved at the bottom of the content pane for the mode/help
/// hint (1 blank spacer row + 1 label row). Same shape as the list
/// footer so both panes have matching bottoms.
const CONTENT_FOOTER_ROWS: u16 = 2;

/// Cell width of the right-edge scroll indicator. Always reserved so
/// text width stays stable as the note grows past the viewport — the
/// alternative ("only reserve when scrollable") would visibly reflow
/// the body the first time a note crosses the threshold. Track + thumb
/// occupy this single column; click anywhere on it to jump scroll.
const CONTENT_SCROLLBAR_WIDTH: u16 = 1;

/// Blank cell between body text and the scrollbar. Reads as visual
/// breathing room so glyphs don't crowd the bar. Applies to both the
/// content pane and the list pane.
const SCROLLBAR_GUTTER: u16 = 1;

/// How long a transient title-bar status line ("Copied to clipboard",
/// "Save failed: …", "Nothing to undo") stays visible before reverting
/// to the normal `<name> · MODE · ⧉` metadata. Render checks the
/// timestamp every frame, so the message disappears on the first
/// render after the TTL elapses — user reads it, then it clears.
const STATUS_TTL: Duration = Duration::from_secs(3);

/// Per-note undo cap. Above this we drop the oldest entry to keep
/// memory bounded — 100 undos cover essentially any in-session edit
/// trail without growing without bound on a long-running widget.
const UNDO_CAP: usize = 100;

/// Cursor blink half-period. Render polls `Instant::now()` so blink
/// runs without a tokio timer.
const CURSOR_BLINK_HALF_PERIOD_MS: u128 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    Insert,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubFocus {
    List,
    Content,
}

/// Pending two-key chord in normal mode. Currently only `gg` (jump to
/// top) needs the chord state; cleared on any non-matching key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingChord {
    None,
    G,
}

/// One undo / redo snapshot. Captures the editable state of a note —
/// body + cursor position — at a moment in time. Bodies are cloned
/// (notes are typically small enough that this is cheaper than a CoW
/// tree and far simpler).
#[derive(Debug, Clone)]
struct HistoryEntry {
    body: String,
    cursor_row: usize,
    cursor_col: usize,
}

/// Per-note undo / redo state held in `NotesState` keyed by note id.
/// Preserved across note switches so undoing a typo in note A still
/// works after you've navigated to note B and back. Dropped when a
/// note is deleted.
#[derive(Debug, Default)]
struct NoteHistory {
    undo: Vec<HistoryEntry>,
    redo: Vec<HistoryEntry>,
}

struct NotesState {
    notes: Vec<Note>,
    /// Index into `notes` of the currently-selected note. `None` when
    /// the store is empty.
    active: Option<usize>,
    /// Cursor position inside the active note's body. `row` is a line
    /// index (0-based); `col` is a character index inside that line.
    cursor_row: usize,
    cursor_col: usize,
    /// Scroll offset of the content viewport, in rows.
    content_scroll: u16,
    /// Scroll offset of the list viewport, in visible tree rows.
    list_scroll: u16,
    /// Tree group paths (see `tree.rs`) currently expanded in the list.
    expanded: HashSet<String>,
    /// `Some(path)` while the list cursor sits on a group row that has
    /// no note of its own; `None` means the cursor is on `active`.
    list_group_sel: Option<String>,
    /// Set by keyboard list navigation so the next `render_list`
    /// scrolls the cursor into view. One-shot, so wheel scrolling
    /// isn't snapped back to the cursor every frame.
    list_follow: bool,
    /// Selected column/card when the active note is a board (see
    /// `board.rs`). Only meaningful in `Mode::Normal` with
    /// `SubFocus::Content`; clamped against the freshly-parsed
    /// `BoardModel` on every use rather than kept valid proactively,
    /// since editing the note (adding/removing cards) can shrink
    /// either dimension out from under a stale selection.
    board_col: usize,
    board_row: usize,
    mode: Mode,
    focus: SubFocus,
    pending: PendingChord,
    /// `Some` when a delete is awaiting y/N confirmation.
    confirm_delete: Option<String>,
    confirm_dispatch: Option<dispatch::Dispatch>,
    dispatching: bool,
    /// `Some` while the `[[wikilink]]` preview modal for the selected
    /// board card is open (see `open_board_link_preview`). Gates key
    /// dispatch the same way `confirm_delete` does.
    board_link_preview: Option<LinkPreview>,
    /// One-shot signal for `take_open_email_request`: `Some((account,
    /// message_ref))` when the user pressed `e`/Enter on a board card
    /// whose preceding `<!-- docket:email-ref:... -->` line names a
    /// source email — see `open_board_link_preview`.
    open_email_request: Option<(String, String)>,
    /// Transient status line in the title bar — used for feedback like
    /// "Copied to clipboard" or "Save failed: …". Carries its own
    /// timestamp so the render path can expire it after `STATUS_TTL`
    /// and revert to the normal metadata without the user needing
    /// to take any action.
    status: Option<TransientStatus>,
    /// Per-note undo / redo stacks. Keyed by note id so switching
    /// notes preserves each note's history.
    history: HashMap<String, NoteHistory>,
    /// Display-state dirty bit drained by `take_dirty`. Notes is
    /// almost entirely user-driven so most mutations don't need to
    /// flip this — non-tick events always redraw. It only matters
    /// for tick-time housekeeping: clearing the status line when
    /// `STATUS_TTL` elapses.
    dirty: bool,
}

#[derive(Debug, Clone)]
struct TransientStatus {
    text: String,
    set_at: Instant,
}

impl TransientStatus {
    fn is_expired(&self) -> bool {
        self.set_at.elapsed() >= STATUS_TTL
    }
}

/// Resolved `[[wikilink]]` targets for the board card the preview
/// modal was opened on.
struct LinkPreview {
    entries: Vec<(String, LinkTarget)>,
    scroll: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LinkTarget {
    Note(String),
    /// A tree group with no note of its own — see [`group_sections`].
    Group(Vec<GroupSection>),
    /// Rendered as "not found" rather than silently dropped.
    Missing,
}

/// One note inside a combined group view: its full tree path and its
/// body without the title line.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GroupSection {
    path: String,
    body: String,
}

/// Every note below the group at `path`, in tree order (collapsed
/// branches included).
fn group_sections(notes: &[Note], path: &str) -> Vec<GroupSection> {
    tree::descendant_notes(notes, path)
        .into_iter()
        .map(|i| {
            let note = &notes[i];
            let body = note.body.split_once('\n').map_or("", |(_, rest)| rest);
            GroupSection {
                path: tree::normalize(note.display_name()),
                body: body.trim_end().to_string(),
            }
        })
        .collect()
}

/// Exact title match first, then a group with that path.
fn resolve_link(notes: &[Note], name: &str) -> LinkTarget {
    if let Some(note) = notes.iter().find(|n| n.display_name() == name) {
        return LinkTarget::Note(note.body.clone());
    }
    let sections = group_sections(notes, name);
    if sections.is_empty() {
        LinkTarget::Missing
    } else {
        LinkTarget::Group(sections)
    }
}

const GROUP_DIVIDER: char = '\u{2500}';

/// Plain-text form of a combined group view, for the clipboard.
fn group_sections_text(sections: &[GroupSection]) -> String {
    let divider: String = std::iter::repeat_n(GROUP_DIVIDER, 40).collect();
    sections
        .iter()
        .map(|s| format!("# {}\n\n{}", s.path, s.body))
        .collect::<Vec<_>>()
        .join(&format!("\n\n{divider}\n\n"))
}

/// Word-wrapped lines for a combined group view: each note's path as
/// a heading, a full-width divider between notes.
fn group_section_lines(
    sections: &[GroupSection],
    width: usize,
    heading: Style,
    body: Style,
    divider: Style,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (i, section) in sections.iter().enumerate() {
        if i > 0 {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                std::iter::repeat_n(GROUP_DIVIDER, width.max(1)).collect::<String>(),
                divider,
            )));
            lines.push(Line::from(""));
        }
        for wrap in word_wrap(&section.path, width, width) {
            lines.push(Line::from(Span::styled(wrap.text, heading)));
        }
        if !section.body.trim().is_empty() {
            lines.push(Line::from(""));
        }
        for raw_line in section.body.trim_start_matches('\n').split('\n') {
            for wrap in word_wrap(raw_line, width, width) {
                lines.push(Line::from(Span::styled(wrap.text, body)));
            }
        }
    }
    lines
}

impl NotesState {
    fn load_dispatch_result(
        &mut self,
        notes_dir: &std::path::Path,
        path: &std::path::Path,
        source_note_id: Option<&str>,
    ) {
        let active_id = self
            .active
            .and_then(|i| self.notes.get(i))
            .map(|note| note.id.clone());
        let open_result = self.mode == Mode::Normal && active_id.as_deref() == source_note_id;
        self.notes = store::load_all(notes_dir, "main");
        let result_id = path.file_stem().and_then(|id| id.to_str());
        let target = if open_result {
            result_id
        } else {
            active_id.as_deref()
        };
        self.active = target
            .and_then(|id| self.notes.iter().position(|note| note.id == id))
            .or(if self.notes.is_empty() { None } else { Some(0) });
        if open_result {
            self.cursor_row = 0;
            self.cursor_col = 0;
            self.content_scroll = 0;
            self.list_group_sel = None;
            self.pending = PendingChord::None;
            self.board_link_preview = None;
            self.reveal_active();
            self.list_follow = true;
            self.focus = SubFocus::Content;
        }
        self.set_status("Agent finished; result saved in Notes");
    }

    /// Set a transient status line. Stamped with `Instant::now()` so
    /// render can expire it after [`STATUS_TTL`]. Always prefer this
    /// over assigning to `self.status` directly — the timestamp is
    /// what makes auto-revert work.
    fn set_status(&mut self, text: impl Into<String>) {
        self.status = Some(TransientStatus {
            text: text.into(),
            set_at: Instant::now(),
        });
    }
}

impl Default for NotesState {
    fn default() -> Self {
        Self {
            notes: Vec::new(),
            active: None,
            cursor_row: 0,
            cursor_col: 0,
            content_scroll: 0,
            list_scroll: 0,
            expanded: HashSet::new(),
            list_group_sel: None,
            list_follow: false,
            board_col: 0,
            board_row: 0,
            mode: Mode::Normal,
            focus: SubFocus::Content,
            pending: PendingChord::None,
            confirm_delete: None,
            confirm_dispatch: None,
            dispatching: false,
            board_link_preview: None,
            open_email_request: None,
            status: None,
            history: HashMap::new(),
            dirty: true,
        }
    }
}

impl NotesState {
    fn visible_rows(&self) -> Vec<TreeRow> {
        tree::visible_rows(&self.notes, &self.expanded)
    }

    /// The combined, read-only content shown while the list cursor
    /// sits on a group row without a note of its own.
    fn group_view(&self) -> Option<Vec<GroupSection>> {
        let path = self.list_group_sel.as_ref()?;
        Some(group_sections(&self.notes, path))
    }

    /// Visible row index the list cursor is on, if that row is visible.
    fn selected_row(&self, rows: &[TreeRow]) -> Option<usize> {
        match &self.list_group_sel {
            Some(path) => rows
                .iter()
                .position(|r| r.note.is_none() && &r.path == path),
            None => self
                .active
                .and_then(|a| rows.iter().position(|r| r.note == Some(a))),
        }
    }

    /// Expand every group enclosing the active note and park the list
    /// cursor on it. Returns whether the expanded set grew, so callers
    /// know to persist it.
    fn reveal_active(&mut self) -> bool {
        self.list_group_sel = None;
        self.list_follow = true;
        let Some(title) = self
            .active
            .and_then(|i| self.notes.get(i))
            .map(|n| n.display_name().to_string())
        else {
            return false;
        };
        let mut grew = false;
        for path in tree::ancestor_paths(&title) {
            grew |= self.expanded.insert(path);
        }
        grew
    }

    /// Expanded paths that still name a group, sorted for a stable
    /// on-disk diff. Drops paths left behind by renamed or deleted
    /// notes (and by half-typed titles) so the persisted set stays
    /// bounded by the notes that exist.
    fn live_expanded(&self) -> Vec<String> {
        let groups: HashSet<String> = self
            .notes
            .iter()
            .flat_map(|n| tree::ancestor_paths(n.display_name()))
            .collect();
        let mut out: Vec<String> = self
            .expanded
            .iter()
            .filter(|p| groups.contains(*p))
            .cloned()
            .collect();
        out.sort();
        out
    }

    /// Snapshot the active note's editable state into its undo stack
    /// and clear its redo stack. Called *before* every body-changing
    /// edit (insert, backspace, delete-line) so undo restores the
    /// pre-edit state. No-op when there's no active note.
    fn push_undo_snapshot(&mut self) {
        let Some(active) = self.active else { return };
        let Some(note) = self.notes.get(active) else {
            return;
        };
        let entry = HistoryEntry {
            body: note.body.clone(),
            cursor_row: self.cursor_row,
            cursor_col: self.cursor_col,
        };
        let h = self.history.entry(note.id.clone()).or_default();
        h.undo.push(entry);
        if h.undo.len() > UNDO_CAP {
            h.undo.remove(0);
        }
        h.redo.clear();
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct SessionState {
    cursor_row: usize,
    cursor_col: usize,
    content_scroll: u16,
    list_scroll: u16,
    board_col: usize,
    board_row: usize,
    content_focused: bool,
    inserting: bool,
}

pub struct NotesWidget {
    id: String,
    instance: String,
    display_name_cache: String,
    config: NotesConfig,
    state: Arc<Mutex<NotesState>>,
    app_theme: Arc<Theme>,
    theme: Theme,
    shortcut: Option<char>,
    shortcut_prefs: Vec<char>,
    /// Resolved on-disk root for this widget's notes — set once at
    /// mount via [`store::resolve_root`] and threaded through every
    /// load/save/delete call. Survives the lifetime of the widget; the
    /// user changing `notes_dir` in `notes.toml` is picked up on the
    /// next launch, not live.
    root: std::path::PathBuf,
    /// Cached most-recent content rect so the mouse handler can route
    /// scroll/click events without re-deriving the layout. Updated on
    /// every render.
    last_content_rect: Arc<Mutex<Rect>>,
    last_list_rect: Arc<Mutex<Rect>>,
    /// Per-rendered-entry hit rectangle as `(real_entry_index,
    /// top_y_absolute, row_count)`. Populated by `render_list` because
    /// entries are variable-height (1-3 rows depending on how the
    /// title wraps), so a click handler that just divides by a fixed
    /// row-per-entry constant lands on the wrong note. Cleared at the
    /// top of every render so stale entries don't leak across layout
    /// changes.
    last_list_entry_rows: Arc<Mutex<Vec<(usize, u16, u16)>>>,
    /// Highest valid `content_scroll` for the current note + pane width,
    /// updated by `render_content` after it knows the wrapped row count.
    /// The key handler reads this when bumping j/k so we never scroll
    /// past the last visual row.
    last_max_content_scroll: Arc<Mutex<u16>>,
    /// Highest valid scroll offset for the open link-preview modal
    /// (see `LinkPreview`), updated by `render_link_preview_modal`.
    last_link_preview_max_scroll: Arc<Mutex<u16>>,
    /// Highest valid `list_scroll` (in entry-index units) given the
    /// currently visible entry count. Updated by `render_list`; read
    /// by the list scrollbar's click handler so clicking the bar
    /// jumps to a clamped scroll position rather than blowing past
    /// the last entry.
    last_max_list_scroll: Arc<Mutex<u16>>,
    /// Outer widget rect (includes borders). Captured at render time
    /// so the mouse handler can hit-test the title row — the
    /// title-bar `⧉` icon doubles as a click-to-copy affordance and
    /// needs to know where the title row sits in screen coords.
    last_outer_area: Arc<Mutex<Rect>>,
}

impl NotesWidget {
    pub fn with_config(instance: String, config: NotesConfig, app_theme: Arc<Theme>) -> Self {
        let id = if instance == "main" {
            "notes".to_string()
        } else {
            format!("notes@{instance}")
        };
        let display_name_cache = if instance == "main" {
            "Notes".to_string()
        } else {
            format!("Notes ({instance})")
        };
        let theme = (*app_theme).clone();
        let shortcut_prefs = if config.shortcuts.is_empty() {
            vec!['n', 'o', 't', 'e', 's']
        } else {
            config.shortcuts.clone()
        };
        let mut state = NotesState::default();
        let (root, fallback_msg) =
            resolve_root_or_emergency(config.notes_dir.as_deref(), &instance);
        if let Some(msg) = fallback_msg {
            state.set_status(msg);
        }
        state.notes = store::load_all(&root, &instance);
        // Restore the previously-active note from the runtime-state
        // file if we still have a note with the same id. Falls back
        // to the most-recently-edited note (index 0) when the
        // persisted id no longer exists — either deleted via `dd`
        // or vanished from the on-disk store between sessions.
        let persisted = crate::runtime_state::load()
            .notes
            .get(&id)
            .cloned()
            .unwrap_or_default();
        let persisted_id = persisted.active_note_id;
        state.expanded = persisted.expanded_groups.into_iter().collect();
        state.active = if state.notes.is_empty() {
            None
        } else {
            persisted_id
                .as_deref()
                .and_then(|pid| state.notes.iter().position(|n| n.id == pid))
                .or(Some(0))
        };
        state.reveal_active();
        Self {
            id,
            instance,
            display_name_cache,
            config,
            state: Arc::new(Mutex::new(state)),
            app_theme,
            theme,
            shortcut: None,
            shortcut_prefs,
            root,
            last_content_rect: Arc::new(Mutex::new(Rect::default())),
            last_list_rect: Arc::new(Mutex::new(Rect::default())),
            last_list_entry_rows: Arc::new(Mutex::new(Vec::new())),
            last_max_content_scroll: Arc::new(Mutex::new(0)),
            last_link_preview_max_scroll: Arc::new(Mutex::new(0)),
            last_max_list_scroll: Arc::new(Mutex::new(0)),
            last_outer_area: Arc::new(Mutex::new(Rect::default())),
        }
    }

    fn create_note(&self) {
        {
            let mut st = self.state.lock().expect("notes state poisoned");
            let mut note = Note {
                id: store::new_id(),
                body: String::new(),
                modified: std::time::SystemTime::now(),
            };
            if let Err(err) = store::save(&self.root, &self.instance, &mut note) {
                tracing::warn!(error = %err, "notes: save new note failed");
                st.set_status(format!("Save failed: {err}"));
                return;
            }
            // Insert at the front (most-recently-edited).
            st.notes.insert(0, note);
            st.active = Some(0);
            st.cursor_row = 0;
            st.cursor_col = 0;
            st.content_scroll = 0;
            st.board_col = 0;
            st.board_row = 0;
            st.mode = Mode::Insert;
            st.focus = SubFocus::Content;
            st.status = None;
            st.reveal_active();
        }
        self.persist_runtime_state();
    }

    fn delete_active(&self) {
        {
            let mut st = self.state.lock().expect("notes state poisoned");
            let Some(active) = st.active else { return };
            let Some(note) = st.notes.get(active) else {
                return;
            };
            let id = note.id.clone();
            if let Err(err) = store::delete(&self.root, &self.instance, &id) {
                tracing::warn!(error = %err, "notes: delete failed");
                st.set_status(format!("Delete failed: {err}"));
                return;
            }
            st.notes.remove(active);
            st.history.remove(&id);
            st.active = if st.notes.is_empty() {
                None
            } else {
                Some(active.min(st.notes.len() - 1))
            };
            st.cursor_row = 0;
            st.cursor_col = 0;
            st.content_scroll = 0;
            st.board_col = 0;
            st.board_row = 0;
            st.pending = PendingChord::None;
            st.confirm_delete = None;
            st.status = None;
            st.reveal_active();
        }
        self.persist_runtime_state();
    }

    /// Persist the active note's body to disk. Bumps mtime and re-sorts
    /// the list so the just-edited note bubbles to the top.
    fn save_active(&self) {
        let mut st = self.state.lock().expect("notes state poisoned");
        let Some(active) = st.active else { return };
        let Some(note) = st.notes.get_mut(active) else {
            return;
        };
        let old_id = note.id.clone();
        if let Err(err) = store::save(&self.root, &self.instance, note) {
            tracing::warn!(error = %err, "notes: save failed");
            st.set_status(format!("Save failed: {err}"));
            return;
        }
        // A title edit renames the on-disk file, which changes `id`
        // (it doubles as the filename stem) — follow that rename so
        // undo/redo history keyed by the old id isn't orphaned.
        let new_id = st.notes[active].id.clone();
        if new_id != old_id {
            if let Some(h) = st.history.remove(&old_id) {
                st.history.insert(new_id, h);
            }
        }
        // Re-sort by mtime desc; restore active to follow the note.
        let active_id = st.notes[active].id.clone();
        st.notes.sort_by(|a, b| b.modified.cmp(&a.modified));
        st.active = st.notes.iter().position(|n| n.id == active_id);
        // Typing a `Group>…` title moves the note into a group — open
        // it so the note being edited doesn't vanish from the list.
        let grew = st.reveal_active();
        drop(st);
        if grew {
            self.persist_runtime_state();
        }
    }

    fn yank_active(&self) {
        let mut st = self.state.lock().expect("notes state poisoned");
        let text = if let Some(sections) = st.group_view() {
            group_sections_text(&sections)
        } else {
            let Some(note) = st.active.and_then(|i| st.notes.get(i)) else {
                return;
            };
            note.body.clone()
        };
        match crate::clipboard::copy(&text) {
            Ok(()) => st.set_status("Copied to clipboard"),
            Err(err) => st.set_status(format!("Copy failed: {err}")),
        }
    }

    fn move_cursor_h(&self, st: &mut NotesState, delta: i32) -> bool {
        // Returns `true` if the cursor moved within the line; `false`
        // if it hit the boundary (callers can interpret false as a
        // focus-toggle trigger when desired).
        if delta == 0 {
            return true;
        }
        let line_len = active_line_len(st);
        let new_col = st.cursor_col as i32 + delta;
        if new_col < 0 {
            return false;
        }
        let clamped = (new_col as usize).min(line_len);
        let moved = clamped != st.cursor_col;
        st.cursor_col = clamped;
        // Right boundary: only treat as "stuck" when we tried to go past
        // the end and the line is not at full width.
        if !moved && delta > 0 {
            return false;
        }
        moved || delta < 0
    }

    fn move_cursor_v(&self, st: &mut NotesState, delta: i32) {
        let total_rows = active_line_count(st);
        if total_rows == 0 {
            st.cursor_row = 0;
            st.cursor_col = 0;
            return;
        }
        let new_row = (st.cursor_row as i32 + delta).clamp(0, total_rows as i32 - 1);
        st.cursor_row = new_row as usize;
        let line_len = active_line_len(st);
        if st.cursor_col > line_len {
            st.cursor_col = line_len;
        }
    }

    fn insert_char(&self, c: char) {
        let mut st = self.state.lock().expect("notes state poisoned");
        let Some(active) = st.active else { return };
        st.push_undo_snapshot();
        let cursor_row = st.cursor_row;
        let cursor_col = st.cursor_col;
        if let Some(note) = st.notes.get_mut(active) {
            let line_start = line_start_byte(&note.body, cursor_row);
            let byte_offset = char_offset_to_byte(&note.body[line_start..], cursor_col);
            note.body.insert(line_start + byte_offset, c);
            if c == '\n' {
                st.cursor_row += 1;
                st.cursor_col = 0;
            } else {
                st.cursor_col += 1;
            }
        }
        drop(st);
        self.save_active();
    }

    /// Insert an entire bracketed-paste payload at the cursor with a single
    /// undo snapshot and a single save. Walking per-char through
    /// [`insert_char`] would push thousands of undo entries and trigger
    /// thousands of disk writes for a multi-paragraph paste. Normalizes
    /// `\r\n` and lone `\r` to `\n` (clipboard line endings vary by OS)
    /// and drops other ASCII control chars so a pasted form feed or bell
    /// doesn't end up in the note body.
    fn paste_text(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        let mut normalized = String::with_capacity(text.len());
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\r' => {
                    normalized.push('\n');
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                }
                '\n' | '\t' => normalized.push(c),
                c if (c as u32) < 0x20 || c == '\u{7F}' => {}
                c => normalized.push(c),
            }
        }
        if normalized.is_empty() {
            return;
        }

        let mut st = self.state.lock().expect("notes state poisoned");
        let Some(active) = st.active else { return };
        st.push_undo_snapshot();
        let cursor_row = st.cursor_row;
        let cursor_col = st.cursor_col;
        if let Some(note) = st.notes.get_mut(active) {
            let line_start = line_start_byte(&note.body, cursor_row);
            let byte_offset = char_offset_to_byte(&note.body[line_start..], cursor_col);
            let insert_at = line_start + byte_offset;
            note.body.insert_str(insert_at, &normalized);

            let added_newlines = normalized.bytes().filter(|&b| b == b'\n').count();
            if added_newlines == 0 {
                st.cursor_col += normalized.chars().count();
            } else {
                st.cursor_row += added_newlines;
                let last_line = normalized
                    .rsplit_once('\n')
                    .map(|(_, last)| last)
                    .unwrap_or("");
                st.cursor_col = last_line.chars().count();
            }
        }
        drop(st);
        self.save_active();
    }

    fn backspace(&self) {
        let mut st = self.state.lock().expect("notes state poisoned");
        let Some(active) = st.active else { return };
        if st.cursor_col == 0 && st.cursor_row == 0 {
            return;
        }
        st.push_undo_snapshot();
        let cursor_row = st.cursor_row;
        let cursor_col = st.cursor_col;
        if let Some(note) = st.notes.get_mut(active) {
            if cursor_col == 0 {
                // Join with previous line.
                let prev_row = cursor_row - 1;
                let prev_len = line_char_len(&note.body, prev_row);
                let line_start = line_start_byte(&note.body, cursor_row);
                // The byte just before line_start is the '\n'; remove it.
                note.body.remove(line_start - 1);
                st.cursor_row = prev_row;
                st.cursor_col = prev_len;
            } else {
                let line_start = line_start_byte(&note.body, cursor_row);
                let line_text = &note.body[line_start..line_end_byte(&note.body, cursor_row)];
                let target_char = cursor_col - 1;
                let byte_offset = char_offset_to_byte(line_text, target_char);
                let absolute = line_start + byte_offset;
                // Remove the char at absolute byte offset.
                let next_char_byte = absolute
                    + note.body[absolute..]
                        .chars()
                        .next()
                        .map(|c| c.len_utf8())
                        .unwrap_or(1);
                note.body.replace_range(absolute..next_char_byte, "");
                st.cursor_col -= 1;
            }
        }
        drop(st);
        self.save_active();
    }

    /// Toggle the active note's board marker on/off (see `board.rs`).
    /// Resets the board selection since the note's column layout may
    /// have just appeared or disappeared entirely.
    fn toggle_board_marker(&self) {
        let mut st = self.state.lock().expect("notes state poisoned");
        let Some(active) = st.active else { return };
        if st.notes.get(active).is_none() {
            return;
        }
        st.push_undo_snapshot();
        {
            let Some(note) = st.notes.get_mut(active) else {
                return;
            };
            board::toggle_marker(&mut note.body);
        }
        st.board_col = 0;
        st.board_row = 0;
        drop(st);
        self.save_active();
    }

    /// Toggle the checkbox of the currently-selected board card.
    /// No-op if the active note isn't a board or the selection points
    /// at nothing (e.g. an empty column).
    fn toggle_board_checkbox(&self) {
        let mut st = self.state.lock().expect("notes state poisoned");
        let Some(active) = st.active else { return };
        let Some(note) = st.notes.get(active) else {
            return;
        };
        let model = board::parse(&note.body);
        let Some(line) = model
            .columns
            .get(st.board_col)
            .and_then(|c| c.cards.get(st.board_row))
            .map(|c| c.line)
        else {
            return;
        };
        st.push_undo_snapshot();
        let Some(note) = st.notes.get_mut(active) else {
            return;
        };
        board::toggle_checkbox(&mut note.body, line);
        drop(st);
        self.save_active();
    }

    /// Move the board selection to the next card within the current
    /// column, if there is one. Content-focused board `j`/`Down`.
    fn move_board_selection_down(&self) {
        let mut st = self.state.lock().expect("notes state poisoned");
        let Some(active) = st.active else { return };
        let Some(note) = st.notes.get(active) else {
            return;
        };
        let model = board::parse(&note.body);
        let Some(col) = model.columns.get(st.board_col) else {
            return;
        };
        if col.cards.is_empty() {
            return;
        }
        st.board_row = (st.board_row + 1).min(col.cards.len() - 1);
    }

    /// Move the board selection to the adjacent column (`dir` is `1`
    /// or `-1`), clamping the row to that column's card count. No-op
    /// at the first/last column — callers handle the left-boundary
    /// "switch to list focus" behavior separately.
    fn move_board_column(&self, dir: i32) {
        let mut st = self.state.lock().expect("notes state poisoned");
        let Some(active) = st.active else { return };
        let Some(note) = st.notes.get(active) else {
            return;
        };
        let model = board::parse(&note.body);
        if model.columns.is_empty() {
            return;
        }
        let target = st.board_col as i32 + dir;
        if target < 0 || target as usize >= model.columns.len() {
            return;
        }
        let target = target as usize;
        st.board_col = target;
        st.board_row = model.columns[target]
            .cards
            .len()
            .saturating_sub(1)
            .min(st.board_row);
    }

    /// Move the selected card into the adjacent column (`dir` is `1`
    /// or `-1`), selecting it in its new column. No-op (undo history
    /// untouched) if there's no card selected or no column in that
    /// direction.
    fn move_board_card(&self, dir: i32) {
        let mut st = self.state.lock().expect("notes state poisoned");
        let Some(active) = st.active else { return };
        let Some(note) = st.notes.get(active) else {
            return;
        };
        let model = board::parse(&note.body);
        let col = st.board_col;
        let row = st.board_row;
        if model
            .columns
            .get(col)
            .and_then(|c| c.cards.get(row))
            .is_none()
        {
            return;
        }
        let target = col as i32 + dir;
        if target < 0 || target as usize >= model.columns.len() {
            return;
        }

        st.push_undo_snapshot();
        let new_col = {
            let Some(note) = st.notes.get_mut(active) else {
                return;
            };
            board::move_card(&mut note.body, &model, col, row, dir)
        };
        if let Some(new_col) = new_col {
            let new_model = board::parse(&st.notes[active].body);
            st.board_col = new_col;
            st.board_row = new_model.columns[new_col].cards.len().saturating_sub(1);
        }
        drop(st);
        self.save_active();
    }

    /// Append a new empty card (`- [ ] `) to the selected column and
    /// drop into EDIT mode with the cursor at its end. No-op if the
    /// active note isn't a board or has no columns yet (add a `##
    /// Heading` first via EDIT mode).
    fn append_board_card(&self) {
        let mut st = self.state.lock().expect("notes state poisoned");
        let Some(active) = st.active else { return };
        let Some(note) = st.notes.get(active) else {
            return;
        };
        let model = board::parse(&note.body);
        if model.columns.is_empty() {
            return;
        }
        let col = st.board_col.min(model.columns.len() - 1);
        let total_lines = active_line_count_for(&note.body);
        let Some(insert_at) = board::column_insert_line(&model, col, total_lines) else {
            return;
        };

        st.push_undo_snapshot();
        const NEW_CARD: &str = "- [ ] ";
        {
            let Some(note) = st.notes.get_mut(active) else {
                return;
            };
            let mut lines: Vec<String> = if note.body.is_empty() {
                vec![String::new()]
            } else {
                note.body.split('\n').map(|s| s.to_string()).collect()
            };
            let insert_at = insert_at.min(lines.len());
            lines.insert(insert_at, NEW_CARD.to_string());
            note.body = lines.join("\n");
        }
        st.cursor_row = insert_at;
        st.cursor_col = NEW_CARD.chars().count();
        st.board_col = col;
        let new_model = board::parse(&st.notes[active].body);
        st.board_row = new_model.columns[col].cards.len().saturating_sub(1);
        st.mode = Mode::Insert;
        st.focus = SubFocus::Content;
        drop(st);
        self.save_active();
    }

    /// Delete the line the cursor is on (Ctrl-U in insert mode).
    /// Captures an undo snapshot before mutating.
    fn delete_current_line(&self) {
        let mut st = self.state.lock().expect("notes state poisoned");
        let Some(active) = st.active else { return };
        st.push_undo_snapshot();
        let cursor_row = st.cursor_row;
        if let Some(note) = st.notes.get_mut(active) {
            let start = line_start_byte(&note.body, cursor_row);
            let end = line_end_byte(&note.body, cursor_row);
            // Include the trailing '\n' (if any) so deleting line N
            // doesn't leave a blank line behind.
            let drop_end = if end < note.body.len() { end + 1 } else { end };
            // If this was the last line and there's a preceding '\n',
            // also drop that so the body doesn't end on a dangling newline.
            let drop_start = if drop_end == note.body.len() && start > 0 {
                start - 1
            } else {
                start
            };
            note.body.replace_range(drop_start..drop_end, "");
            let total = active_line_count_for(&note.body);
            if total == 0 {
                st.cursor_row = 0;
            } else if st.cursor_row >= total {
                st.cursor_row = total - 1;
            }
            st.cursor_col = 0;
        }
        drop(st);
        self.save_active();
    }

    fn undo(&self) {
        let mut st = self.state.lock().expect("notes state poisoned");
        let Some(active) = st.active else { return };
        let note_id = match st.notes.get(active) {
            Some(n) => n.id.clone(),
            None => return,
        };
        // Snapshot the *current* state into redo, then restore the
        // top undo entry.
        let current = HistoryEntry {
            body: st.notes[active].body.clone(),
            cursor_row: st.cursor_row,
            cursor_col: st.cursor_col,
        };
        let entry = {
            let h = st.history.entry(note_id.clone()).or_default();
            let popped = h.undo.pop();
            if popped.is_some() {
                h.redo.push(current);
            }
            popped
        };
        match entry {
            Some(e) => {
                st.notes[active].body = e.body;
                st.cursor_row = e.cursor_row;
                st.cursor_col = e.cursor_col;
                drop(st);
                self.save_active();
            }
            None => {
                st.set_status("Nothing to undo");
            }
        }
    }

    fn redo(&self) {
        let mut st = self.state.lock().expect("notes state poisoned");
        let Some(active) = st.active else { return };
        let note_id = match st.notes.get(active) {
            Some(n) => n.id.clone(),
            None => return,
        };
        let current = HistoryEntry {
            body: st.notes[active].body.clone(),
            cursor_row: st.cursor_row,
            cursor_col: st.cursor_col,
        };
        let entry = {
            let h = st.history.entry(note_id.clone()).or_default();
            let popped = h.redo.pop();
            if popped.is_some() {
                h.undo.push(current);
            }
            popped
        };
        match entry {
            Some(e) => {
                st.notes[active].body = e.body;
                st.cursor_row = e.cursor_row;
                st.cursor_col = e.cursor_col;
                drop(st);
                self.save_active();
            }
            None => {
                st.set_status("Nothing to redo");
            }
        }
    }

    fn select_note(&self, idx: usize) {
        let changed = {
            let mut st = self.state.lock().expect("notes state poisoned");
            if idx >= st.notes.len() {
                return;
            }
            let prev = st.active;
            st.active = Some(idx);
            st.cursor_row = 0;
            st.cursor_col = 0;
            st.content_scroll = 0;
            st.board_col = 0;
            st.board_row = 0;
            st.pending = PendingChord::None;
            let grew = st.reveal_active();
            prev != Some(idx) || grew
        };
        if changed {
            self.persist_runtime_state();
        }
    }

    /// Put the list cursor on `row`: a note row opens that note, a
    /// pure group row only parks the cursor there.
    fn select_row(&self, row: &TreeRow) {
        match row.note {
            Some(idx) => self.select_note(idx),
            None => {
                let mut st = self.state.lock().expect("notes state poisoned");
                if st.list_group_sel.as_deref() != Some(row.path.as_str()) {
                    st.content_scroll = 0;
                }
                st.list_group_sel = Some(row.path.clone());
                st.list_follow = true;
                st.mode = Mode::Normal;
                st.pending = PendingChord::None;
            }
        }
    }

    /// `j`/`k` in the list: step through visible tree rows, wrapping.
    fn move_list_cursor(&self, delta: i32) {
        let row = {
            let st = self.state.lock().expect("notes state poisoned");
            let rows = st.visible_rows();
            if rows.is_empty() {
                return;
            }
            let n = rows.len() as i32;
            let cur = st
                .selected_row(&rows)
                .map_or(if delta > 0 { -1 } else { 0 }, |i| i as i32);
            rows[(cur + delta).rem_euclid(n) as usize].clone()
        };
        self.select_row(&row);
    }

    fn set_expanded(&self, path: &str, expanded: bool) {
        {
            let mut st = self.state.lock().expect("notes state poisoned");
            if expanded {
                st.expanded.insert(path.to_string());
            } else {
                st.expanded.remove(path);
            }
            st.list_follow = true;
        }
        self.persist_runtime_state();
    }

    /// The tree row under the list cursor plus its visible neighbours.
    fn cursor_row(&self) -> Option<(Vec<TreeRow>, usize)> {
        let st = self.state.lock().expect("notes state poisoned");
        let rows = st.visible_rows();
        let i = st.selected_row(&rows)?;
        Some((rows, i))
    }

    /// `l`/→ in the list: expand a collapsed group, step into an
    /// expanded one, or hand focus to the content pane on a leaf.
    fn list_right(&self) {
        let Some((rows, i)) = self.cursor_row() else {
            self.state.lock().expect("notes state poisoned").focus = SubFocus::Content;
            return;
        };
        let row = &rows[i];
        if row.has_children && !row.expanded {
            self.set_expanded(&row.path, true);
        } else if row.has_children {
            self.select_row(&rows[i + 1]);
        } else {
            self.state.lock().expect("notes state poisoned").focus = SubFocus::Content;
        }
    }

    /// `h`/← in the list: collapse an expanded group, otherwise jump
    /// to the enclosing group's row.
    fn list_left(&self) {
        let Some((rows, i)) = self.cursor_row() else {
            return;
        };
        let row = &rows[i];
        if row.expanded {
            self.set_expanded(&row.path, false);
        } else if let Some(p) = tree::parent_row(&rows, i) {
            self.select_row(&rows[p]);
        }
    }

    fn list_toggle(&self) {
        if let Some((rows, i)) = self.cursor_row() {
            let row = &rows[i];
            if row.has_children {
                self.set_expanded(&row.path, !row.expanded);
            }
        }
    }

    /// Enter in the list: toggle a pure group, open a note in the
    /// content pane.
    fn list_enter(&self) {
        match self.cursor_row() {
            Some((rows, i)) if rows[i].note.is_none() => {
                self.set_expanded(&rows[i].path, !rows[i].expanded);
            }
            _ => self.state.lock().expect("notes state poisoned").focus = SubFocus::Content,
        }
    }

    /// Mouse click on visible row `i`: select it, and toggle it too
    /// when it's a pure group (there's no note to open).
    fn click_row(&self, i: usize) {
        let row = {
            let st = self.state.lock().expect("notes state poisoned");
            st.visible_rows().get(i).cloned()
        };
        let Some(row) = row else { return };
        self.select_row(&row);
        if row.note.is_none() {
            self.set_expanded(&row.path, !row.expanded);
        }
    }

    /// Snapshot which note the user has open into the runtime-state
    /// file so a relaunch lands the same one. Called from
    /// `select_note`, `create_note`, `delete_active`, and whenever a
    /// tree group opens or closes.
    /// Best-effort: failures log and the dashboard keeps running.
    fn persist_runtime_state(&self) {
        let (active_note_id, expanded_groups) = {
            let st = self.state.lock().expect("notes state poisoned");
            let id = st
                .active
                .and_then(|i| st.notes.get(i).map(|n| n.id.clone()));
            (id, st.live_expanded())
        };
        let mut payload = crate::runtime_state::load();
        let entry = payload.notes.entry(self.id.clone()).or_default();
        entry.active_note_id = active_note_id;
        entry.expanded_groups = expanded_groups;
        if let Err(err) = crate::runtime_state::save(&payload) {
            tracing::warn!(error = %err, "failed to persist notes runtime state");
        }
    }
}

fn active_line_count(st: &NotesState) -> usize {
    let Some(active) = st.active else { return 0 };
    let Some(note) = st.notes.get(active) else {
        return 0;
    };
    active_line_count_for(&note.body)
}

fn active_line_count_for(body: &str) -> usize {
    if body.is_empty() {
        return 1; // empty notes render as one blank line
    }
    let mut n = body.lines().count();
    if body.ends_with('\n') {
        n += 1;
    }
    n.max(1)
}

fn active_line_len(st: &NotesState) -> usize {
    let Some(active) = st.active else { return 0 };
    let Some(note) = st.notes.get(active) else {
        return 0;
    };
    line_char_len(&note.body, st.cursor_row)
}

fn line_char_len(body: &str, row: usize) -> usize {
    body.lines()
        .nth(row)
        .map(|l| l.chars().count())
        .unwrap_or(0)
}

/// Byte offset where `row` begins in `body`. `row` may equal the line
/// count (one-past-end) — returns `body.len()` in that case.
fn line_start_byte(body: &str, row: usize) -> usize {
    if row == 0 {
        return 0;
    }
    let mut seen_newlines = 0;
    for (i, b) in body.bytes().enumerate() {
        if b == b'\n' {
            seen_newlines += 1;
            if seen_newlines == row {
                return i + 1;
            }
        }
    }
    body.len()
}

/// Byte offset where `row`'s content ends (exclusive of the trailing
/// newline, if any). Returns `body.len()` if `row` is past the end.
fn line_end_byte(body: &str, row: usize) -> usize {
    let start = line_start_byte(body, row);
    body[start..]
        .find('\n')
        .map(|off| start + off)
        .unwrap_or(body.len())
}

/// Translate a character-count offset to a byte offset within a substring.
fn char_offset_to_byte(s: &str, char_offset: usize) -> usize {
    s.char_indices()
        .nth(char_offset)
        .map(|(i, _)| i)
        .unwrap_or(s.len())
}

#[async_trait]
impl Widget for NotesWidget {
    fn session_state(&self) -> serde_json::Value {
        let st = self.state.lock().expect("notes state poisoned");
        serde_json::to_value(SessionState {
            cursor_row: st.cursor_row,
            cursor_col: st.cursor_col,
            content_scroll: st.content_scroll,
            list_scroll: st.list_scroll,
            board_col: st.board_col,
            board_row: st.board_row,
            content_focused: st.focus == SubFocus::Content,
            inserting: st.mode == Mode::Insert,
        })
        .expect("session state is serializable")
    }

    fn restore_session(&mut self, value: serde_json::Value) {
        let Ok(saved) = serde_json::from_value::<SessionState>(value) else {
            return;
        };
        let mut st = self.state.lock().expect("notes state poisoned");
        st.cursor_row = saved.cursor_row;
        st.cursor_col = saved.cursor_col;
        st.content_scroll = saved.content_scroll;
        st.list_scroll = saved.list_scroll;
        st.board_col = saved.board_col;
        st.board_row = saved.board_row;
        st.focus = if saved.content_focused {
            SubFocus::Content
        } else {
            SubFocus::List
        };
        st.mode = if saved.inserting && st.active.is_some() {
            Mode::Insert
        } else {
            Mode::Normal
        };
        let line_count = st
            .active
            .and_then(|i| st.notes.get(i))
            .map(|note| note.body.split('\n').count())
            .unwrap_or(1);
        st.cursor_row = st.cursor_row.min(line_count.saturating_sub(1));
        st.cursor_col = st.cursor_col.min(active_line_len(&st));
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.display_name_cache
    }

    fn kind(&self) -> &str {
        KIND
    }

    fn instance(&self) -> &str {
        &self.instance
    }

    async fn update(&mut self, _ctx: &AppContext) -> Result<()> {
        // Tick-time housekeeping: drop the title-row status line when
        // its TTL has elapsed, and surface the change via the dirty
        // bit so the gated draw path actually repaints.
        let mut st = self.state.lock().expect("notes state poisoned");
        if st.status.as_ref().is_some_and(|s| s.is_expired()) {
            st.status = None;
            st.dirty = true;
        }
        // Insert-mode cursor blinks at 500ms half-period; the render
        // path reads wall-clock time, so we need to redraw on each
        // tick to actually flip the cursor on/off. Normal mode hides
        // the cursor entirely — no redraw needed for it.
        if st.mode == Mode::Insert {
            st.dirty = true;
        }
        Ok(())
    }

    fn take_dirty(&mut self) -> bool {
        let mut st = self.state.lock().expect("notes state poisoned");
        std::mem::replace(&mut st.dirty, false)
    }

    /// Re-scan `self.root` and pick up whatever changed on disk —
    /// currently only reachable via Email's extract-to-notes action,
    /// which writes through `store::save` directly rather than this
    /// widget's own editing path (see `Widget::take_notes_refresh_request`).
    /// Safe to just take the fresh disk copy wholesale: every editing
    /// path in this widget (`insert_char`, `create_note`, board edits,
    /// …) calls `save_active`/`store::save` synchronously on every
    /// mutation, so there is never an "unsaved in-memory draft" for a
    /// reload to clobber — disk is authoritative at every point between
    /// key events. `active` is re-resolved by note id rather than
    /// index, since `load_all`'s newest-first sort can reorder the list.
    fn reload_external_changes(&mut self) {
        let fresh = store::load_all(&self.root, &self.instance);
        let mut st = self.state.lock().expect("notes state poisoned");
        let active_id = st
            .active
            .and_then(|i| st.notes.get(i))
            .map(|n| n.id.clone());
        st.notes = fresh;
        st.active = active_id
            .and_then(|id| st.notes.iter().position(|n| n.id == id))
            .or(if st.notes.is_empty() { None } else { Some(0) });
        st.dirty = true;
    }

    fn take_open_email_request(&mut self) -> Option<(String, String)> {
        self.state
            .lock()
            .expect("notes state poisoned")
            .open_email_request
            .take()
    }

    fn render(&self, frame: &mut Frame, area: Rect, focused: bool) {
        *self.last_outer_area.lock().unwrap() = area;
        let st = self.state.lock().expect("notes state poisoned");
        if let Some(bg) = self.theme.notes_background {
            frame.render_widget(Block::default().style(Style::default().bg(bg)), area);
        }
        let title_metadata = self.derive_title_metadata(&st);
        let block = apply_title_row(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(self.theme.border_style(focused)),
            focused,
            &self.display_name_cache,
            title_metadata.as_deref(),
            MetadataEmphasis::Default,
            self.shortcut,
            &self.theme,
            area.width,
        );
        let inner = block.inner(area);
        frame.render_widget(block, area);
        drop(st);

        if inner.width == 0 || inner.height == 0 {
            return;
        }

        let show_list = area.width >= LIST_HIDE_BELOW;
        let (list_rect, content_rect) = if show_list {
            // Layout: [list | sep_pad | sep | sep_pad | content]
            // The two SEP_SIDE_PAD columns give visual breathing room
            // around the `│` divider painted by `render_list`.
            let list_w = list_col_width(area.width);
            let split = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Length(list_w),
                    Constraint::Length(SEP_SIDE_PAD),
                    Constraint::Min(20),
                ])
                .split(inner);
            (Some(split[0]), split[2])
        } else {
            (None, inner)
        };

        // Visual breathing: 1 row top + 1 row bottom on both sub-panes;
        // 1 col right pad on content (list's right edge is already
        // separated by the SEP_SIDE_PAD column).
        let list_rect_padded = list_rect.map(|r| pad_rect(r, PANE_TOP_PAD, PANE_BOTTOM_PAD, 0));
        let content_rect_padded = pad_rect(
            content_rect,
            PANE_TOP_PAD,
            PANE_BOTTOM_PAD,
            CONTENT_RIGHT_PAD,
        );

        *self.last_content_rect.lock().unwrap() = content_rect_padded;
        *self.last_list_rect.lock().unwrap() = list_rect_padded.unwrap_or(Rect::default());

        if let Some(rect) = list_rect_padded {
            self.render_list(frame, rect, focused);
        }
        self.render_content(frame, content_rect_padded, focused);

        // Modals last so they sit above both panes. At most one is
        // ever open at a time (both gate key dispatch exclusively in
        // `handle_key`), but check both defensively rather than
        // assuming that invariant holds.
        let st = self.state.lock().expect("notes state poisoned");
        let confirm_name = st.confirm_delete.clone();
        let link_preview_open = st.board_link_preview.is_some();
        let dispatch = st.confirm_dispatch.clone();
        drop(st);
        if let Some(name) = confirm_name {
            self.render_confirm_modal(frame, inner, &name);
        } else if let Some(dispatch) = dispatch {
            let title = format!(" Dispatch {} in Herdr? ", dispatch.agent);
            crate::ui::modal::render(
                frame,
                inner,
                &self.theme,
                crate::ui::modal::ConfirmModal {
                    title: &title,
                    target: &truncate_for_meta(&dispatch.task, 46),
                    hint: Some("  [y] dispatch task + linked notes · any other key cancels"),
                    max_width: 64,
                },
            );
        } else if link_preview_open {
            self.render_link_preview_modal(frame, inner);
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> EventResult {
        // Normal mode + the confirm modal accept only unmodified / Shift
        // keystrokes. Insert mode also handles Ctrl-A / Ctrl-E for
        // line-start / line-end jumps, so we don't pre-filter modifiers
        // here — the per-mode handler decides.
        {
            let st = self.state.lock().expect("notes state poisoned");
            if st.confirm_dispatch.is_some() {
                drop(st);
                return self.handle_dispatch_key(key);
            }
            if st.confirm_delete.is_some() {
                drop(st);
                return self.handle_confirm_key(key);
            }
            if st.board_link_preview.is_some() {
                drop(st);
                return self.handle_link_preview_key(key);
            }
        }
        let mode = self.state.lock().expect("notes state poisoned").mode;
        match mode {
            Mode::Normal => {
                if key.modifiers != KeyModifiers::NONE && key.modifiers != KeyModifiers::SHIFT {
                    return EventResult::Ignored;
                }
                self.handle_normal_key(key)
            }
            Mode::Insert => self.handle_insert_key(key),
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent, _area: Rect) -> EventResult {
        if self
            .state
            .lock()
            .expect("notes state poisoned")
            .confirm_dispatch
            .is_some()
        {
            return EventResult::Handled;
        }
        let mode = self.state.lock().expect("notes state poisoned").mode;
        let content_rect = *self.last_content_rect.lock().unwrap();
        let list_rect = *self.last_list_rect.lock().unwrap();
        let outer = *self.last_outer_area.lock().unwrap();
        let in_content = point_in(content_rect, mouse.column, mouse.row);
        let in_list = list_rect.width > 0 && point_in(list_rect, mouse.column, mouse.row);
        // Title bar `⧉` icon — clickable to yank the active note in
        // both VIEW and EDIT modes. The icon's exact column depends
        // on framework metadata truncation we don't see; widen the
        // hit area to the un-truncated metadata span so the user
        // doesn't have to pixel-hunt the glyph. Only fires on a
        // primary-button down with an active note loaded.
        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
            && outer.width > 0
            && mouse.row == outer.y
        {
            let st = self.state.lock().expect("notes state poisoned");
            let has_active = st.active.is_some() || st.list_group_sel.is_some();
            let meta = self.derive_title_metadata(&st);
            drop(st);
            if has_active {
                if let Some(meta) = meta {
                    // build_metadata_line adds 1 cell of padding on
                    // each side; right-aligned metadata sits flush
                    // against the right corner. Match those bounds
                    // here so any click on the metadata cluster
                    // (name · mode · ⧉) lands.
                    let pad: u16 = 2;
                    let meta_cells = meta.chars().count() as u16 + pad;
                    let right_edge = outer.x + outer.width.saturating_sub(1);
                    let meta_left = right_edge.saturating_sub(meta_cells);
                    if mouse.column >= meta_left && mouse.column < right_edge {
                        self.yank_active();
                        return EventResult::Handled;
                    }
                }
            }
        }
        match mouse.kind {
            MouseEventKind::ScrollUp if matches!(mode, Mode::Normal) => {
                let mut st = self.state.lock().expect("notes state poisoned");
                if in_list {
                    st.list_scroll = st.list_scroll.saturating_sub(1);
                    return EventResult::Handled;
                } else if in_content {
                    st.content_scroll = st.content_scroll.saturating_sub(1);
                    return EventResult::Handled;
                }
                EventResult::Ignored
            }
            MouseEventKind::ScrollDown if matches!(mode, Mode::Normal) => {
                let mut st = self.state.lock().expect("notes state poisoned");
                if in_list {
                    let max = *self.last_max_list_scroll.lock().unwrap();
                    st.list_scroll = st.list_scroll.saturating_add(1).min(max);
                    return EventResult::Handled;
                } else if in_content {
                    let max = *self.last_max_content_scroll.lock().unwrap();
                    st.content_scroll = st.content_scroll.saturating_add(1).min(max);
                    return EventResult::Handled;
                }
                EventResult::Ignored
            }
            MouseEventKind::Down(_) if in_list => {
                // Scrollbar column intercept — only present when
                // there's something to scroll. Lives in the column
                // one cell left of the rightmost (the rightmost is
                // the divider). Clicks land here → proportional jump;
                // when no scrollbar is showing (or click was on the
                // divider itself), fall through to entry-select.
                let max_scroll = *self.last_max_list_scroll.lock().unwrap() as usize;
                let has_scrollbar = max_scroll > 0;
                let footer_rows = LIST_FOOTER_ROWS.min(list_rect.height);
                let entries_bottom = list_rect.y + list_rect.height.saturating_sub(footer_rows);
                let scrollbar_x = list_rect.x + list_rect.width.saturating_sub(2);
                let on_scrollbar = has_scrollbar
                    && mouse.column == scrollbar_x
                    && mouse.row >= list_rect.y
                    && mouse.row < entries_bottom;
                if on_scrollbar {
                    let body_h = entries_bottom.saturating_sub(list_rect.y) as usize;
                    let click_row = (mouse.row - list_rect.y) as usize;
                    if body_h > 1 {
                        let target = (click_row * max_scroll) / (body_h - 1);
                        let mut st = self.state.lock().expect("notes state poisoned");
                        st.list_scroll = target.min(max_scroll) as u16;
                        st.focus = SubFocus::List;
                    }
                    return EventResult::Handled;
                }
                // Entries are variable-height (1-3 rows depending on
                // how the title wraps), so we walk the per-entry rect
                // cache `render_list` published this frame instead of
                // dividing the click row by a fixed entries-per-row
                // constant. Click outside any entry (e.g. into the
                // bottom whitespace of a short list) is a no-op aside
                // from claiming focus.
                let entry_rows = self.last_list_entry_rows.lock().unwrap().clone();
                let hit = entry_rows
                    .iter()
                    .find(|(_, top, h)| mouse.row >= *top && mouse.row < top.saturating_add(*h));
                if let Some(&(row_idx, _, _)) = hit {
                    self.click_row(row_idx);
                }
                let mut st = self.state.lock().expect("notes state poisoned");
                st.focus = SubFocus::List;
                EventResult::Handled
            }
            MouseEventKind::Down(_) if in_content => {
                let mut st = self.state.lock().expect("notes state poisoned");
                st.focus = SubFocus::Content;
                // Scrollbar column intercept — clicking the right-edge
                // bar jumps scroll proportionally to the click row.
                // Body rows only; clicks on the footer rows fall
                // through to the cursor-positioning path.
                let scrollbar_x =
                    content_rect.x + content_rect.width.saturating_sub(CONTENT_SCROLLBAR_WIDTH);
                let footer_rows = CONTENT_FOOTER_ROWS.min(content_rect.height);
                let body_bottom = content_rect.y + content_rect.height.saturating_sub(footer_rows);
                let on_scrollbar = CONTENT_SCROLLBAR_WIDTH > 0
                    && mouse.column == scrollbar_x
                    && mouse.row >= content_rect.y
                    && mouse.row < body_bottom;
                if on_scrollbar {
                    let body_h = body_bottom.saturating_sub(content_rect.y) as usize;
                    let click_row = (mouse.row - content_rect.y) as usize;
                    let max_scroll = *self.last_max_content_scroll.lock().unwrap() as usize;
                    if max_scroll > 0 && body_h > 1 {
                        let target = (click_row * max_scroll) / (body_h - 1);
                        st.content_scroll = target.min(max_scroll) as u16;
                    }
                    return EventResult::Handled;
                }
                // In insert mode, clicking inside the content pane
                // jumps the cursor to the clicked position. In normal
                // mode the cursor is hidden, so we only do the focus
                // shift and skip the position math. Width subtracts
                // the scrollbar column so click-to-cursor mapping
                // matches the same wrap math render uses.
                if st.mode == Mode::Insert {
                    let local_y = mouse.row.saturating_sub(content_rect.y);
                    let local_x = mouse.column.saturating_sub(content_rect.x);
                    let pane_w = content_rect
                        .width
                        .saturating_sub(CONTENT_SCROLLBAR_WIDTH)
                        .saturating_sub(SCROLLBAR_GUTTER) as usize;
                    if let Some((row, col)) =
                        cursor_position_for_click(&st, local_y, local_x, pane_w)
                    {
                        st.cursor_row = row;
                        st.cursor_col = col;
                    }
                }
                EventResult::Handled
            }
            _ => EventResult::Ignored,
        }
    }

    fn handle_paste(&mut self, text: &str) -> EventResult {
        // Paste only edits the note body — in normal mode it's a no-op so
        // pasted characters can't trigger normal-mode commands (`+`, `-`,
        // `y`, etc.) as a stream of keystrokes would.
        let mode = self.state.lock().expect("notes state poisoned").mode;
        if mode != Mode::Insert {
            return EventResult::Ignored;
        }
        self.paste_text(text);
        EventResult::Handled
    }

    fn handle_command(&mut self, _cmd: &str, _args: &[&str]) -> Result<bool> {
        Ok(false)
    }

    fn config(&self) -> serde_json::Value {
        serde_json::json!({
            "shortcuts": self.config.shortcuts,
            "agent": self.config.agent,
        })
    }

    fn apply_config(&mut self, config: serde_json::Value) -> Result<()> {
        let new_cfg: NotesConfig = serde_json::from_value(config)?;
        self.theme = (*self.app_theme).clone();
        self.shortcut_prefs = if new_cfg.shortcuts.is_empty() {
            vec!['s', 'n', 't', 'i', 'o']
        } else {
            new_cfg.shortcuts.clone()
        };
        self.config = new_cfg;
        Ok(())
    }

    fn set_theme(&mut self, theme: Arc<Theme>) {
        self.app_theme = theme.clone();
        self.theme = (*theme).clone();
    }

    fn keybindings(&self) -> Vec<(&'static str, &'static str)> {
        vec![
            ("n / +", "new note"),
            ("d / -", "delete note (confirm)"),
            ("i", "switch to EDIT mode"),
            ("ESC", "exit EDIT → VIEW"),
            ("h / l", "focus list / focus content (VIEW mode)"),
            (
                "j / k",
                "scroll content (or move through the note tree in list focus)",
            ),
            (
                "h / l / Enter (list)",
                "collapse / expand a `Group>Note` group",
            ),
            ("Space (list)", "toggle selected subtree"),
            (
                "e (list)",
                "focus content; on a group, read its combined notes",
            ),
            ("gg / G", "scroll to top / bottom"),
            ("y", "yank entire note to clipboard"),
            ("Ctrl-A / Ctrl-E", "line start / end (EDIT mode)"),
            ("Ctrl-U", "delete current line (EDIT mode)"),
            ("Ctrl-V", "paste from system clipboard (EDIT mode)"),
            ("Ctrl-Z / Ctrl-Shift-Z", "undo / redo (EDIT mode)"),
            ("mouse click", "position cursor (EDIT mode)"),
            ("mouse wheel", "scroll list or content (VIEW mode)"),
            ("scrollbar click", "jump scroll position"),
            ("t", "toggle board rendering for the active note"),
            (
                "a (board)",
                "dispatch selected task and linked notes in Herdr",
            ),
            ("h / j / k / l (board)", "select card / column (VIEW mode)"),
            ("space / x (board)", "toggle card checkbox"),
            ("H / L (board)", "move card to prev / next column"),
            ("o (board)", "add a new card, switch to EDIT mode"),
            (
                "e / Enter (board)",
                "open source email (extracted cards) or preview [[linked]] notes",
            ),
        ]
    }

    fn shortcut_preferences(&self) -> &[char] {
        &self.shortcut_prefs
    }

    fn set_shortcut(&mut self, shortcut: Option<char>) {
        self.shortcut = shortcut;
    }

    fn is_capturing_text(&self) -> bool {
        self.state.lock().expect("notes state poisoned").mode == Mode::Insert
    }
}

impl NotesWidget {
    fn derive_title_metadata(&self, st: &NotesState) -> Option<String> {
        if let Some(status) = &st.status {
            // Honor the TTL: expired statuses fall through to the
            // normal metadata. We don't bother clearing `st.status`
            // here — `&NotesState` is read-only and a stale entry
            // just sits unreferenced until the next mutation. Render
            // is called frequently enough that the user sees the
            // revert on the first frame after expiry.
            if !status.is_expired() {
                return Some(status.text.clone());
            }
        }
        if let Some(path) = &st.list_group_sel {
            let count = tree::descendant_notes(&st.notes, path).len();
            let noun = if count == 1 { "note" } else { "notes" };
            return Some(format!(
                "{} · {count} {noun} · READ-ONLY · ⧉ y",
                truncate_for_meta(path, 28)
            ));
        }
        let active_label = match st.active.and_then(|i| st.notes.get(i)) {
            Some(n) => {
                let truncated = truncate_for_meta(n.display_name(), 28);
                // In EDIT mode every keystroke is text input, so the
                // `y` shortcut hint after `⧉` is misleading — `y`
                // there would just type a letter into the note. Drop
                // the letter; the `⧉` glyph alone signals "copy"
                // and is wired up as a click target by `handle_mouse`
                // so the action stays reachable.
                let (mode_tag, copy_hint) = match st.mode {
                    Mode::Normal => ("VIEW", "⧉ y"),
                    Mode::Insert => ("EDIT", "⧉"),
                };
                format!("{truncated} · {mode_tag} · {copy_hint}")
            }
            None => format!("no notes · + to create · {} total", st.notes.len()),
        };
        Some(active_label)
    }

    fn render_list(&self, frame: &mut Frame, area: Rect, widget_focused: bool) {
        let mut st = self.state.lock().expect("notes state poisoned");
        let list_focused = widget_focused && st.focus == SubFocus::List;
        let content_focused = widget_focused && st.focus == SubFocus::Content;

        // Separator picks up the widget's state in three tiers so it
        // reinforces the focus signal the entry styling already gives:
        //   - widget unfocused: dim (it's just chrome)
        //   - widget focused, normal mode: focused-border colour
        //   - insert mode: text_brilliant — matches the body text
        //     tier so the whole widget visibly "lights up" while typing.
        let sep_style = if !widget_focused {
            self.theme.border_unfocused.add_modifier(Modifier::DIM)
        } else if st.mode == Mode::Insert {
            self.theme.text_brilliant
        } else {
            self.theme.border_focused
        };

        // The list's right edge always shows a 1-col `│` divider; the
        // scrollbar lives in the column just to its left, with a
        // 1-col gutter between body text and the bar. Show the
        // scrollbar only when the entries actually overflow — when
        // everything fits, give those two columns back to the body
        // text. The "does it fit?" probe wraps every entry's title
        // at the narrowest layout (with scrollbar reserved); if the
        // total still fits, the wider layout will too.
        let footer_rows = LIST_FOOTER_ROWS.min(area.height);
        let entries_height = area.height.saturating_sub(footer_rows);
        let divider_w: u16 = 1;
        let rows = st.visible_rows();
        let selected = st.selected_row(&rows);
        let wrap_rows = |inner: usize| -> Vec<Vec<String>> {
            rows.iter()
                .map(|r| {
                    let lead = tree_row_lead_w(r);
                    wrap_title_lines(
                        &tree_row_text(r),
                        inner.saturating_sub(LIST_PREFIX_W + lead).max(1),
                        inner.saturating_sub(LIST_CONT_W + lead).max(1),
                        LIST_WRAP_MAX_LINES,
                    )
                })
                .collect()
        };
        let needs_scrollbar = {
            let narrow_reserve: u16 = divider_w + SCROLLBAR_GUTTER + CONTENT_SCROLLBAR_WIDTH;
            let narrow_inner = area.width.saturating_sub(narrow_reserve).max(1) as usize;
            let total: usize = wrap_rows(narrow_inner).iter().map(Vec::len).sum();
            total > entries_height as usize
        };
        let reserved_w: u16 = if needs_scrollbar {
            divider_w + SCROLLBAR_GUTTER + CONTENT_SCROLLBAR_WIDTH
        } else {
            divider_w
        };
        let inner_w = area.width.saturating_sub(reserved_w).max(1) as usize;
        let wrapped_rows = wrap_rows(inner_w);

        let mut scroll = (st.list_scroll as usize).min(rows.len().saturating_sub(1));
        if std::mem::take(&mut st.list_follow) {
            if let Some(sel) = selected {
                if sel < scroll {
                    scroll = sel;
                }
                let height =
                    |from: usize| -> usize { wrapped_rows[from..=sel].iter().map(Vec::len).sum() };
                while scroll < sel && height(scroll) > entries_height as usize {
                    scroll += 1;
                }
            }
        }
        st.list_scroll = scroll as u16;

        // Pack rows top-down by their wrapped row count (1..=3) until
        // we run out of vertical space. Don't render a partial row —
        // either the whole row fits or we stop. `entries_rendered`
        // feeds the scrollbar math below; `entry_rows` publishes each
        // row's `(row_idx, top_y, row_count)` so the click handler can
        // hit-test variable-height rows without re-running the wrap.
        let mut lines: Vec<Line<'static>> = Vec::with_capacity(entries_height as usize);
        let mut y_used: u16 = 0;
        let mut entries_rendered: usize = 0;
        let mut entry_rows: Vec<(usize, u16, u16)> = Vec::new();
        for (ri, (row, wrapped)) in rows.iter().zip(&wrapped_rows).enumerate().skip(scroll) {
            if y_used + wrapped.len() as u16 > entries_height {
                break;
            }
            let (caret, caret_style, title_style) = self.list_entry_styles(
                list_focused,
                content_focused,
                widget_focused,
                selected == Some(ri),
            );
            let indent = "  ".repeat(row.depth);
            let marker = match (row.has_children, row.expanded) {
                (false, _) => TREE_LEAF,
                (true, true) => TREE_EXPANDED,
                (true, false) => TREE_COLLAPSED,
            };
            for (li, piece) in wrapped.iter().enumerate() {
                let lead = if li == 0 {
                    format!("{caret}{indent}{marker}")
                } else {
                    format!(
                        "{LIST_CONT_INDENT}{indent}{}",
                        " ".repeat(marker.chars().count())
                    )
                };
                lines.push(Line::from(vec![
                    Span::styled(lead, caret_style),
                    Span::styled(piece.clone(), title_style),
                ]));
            }
            entry_rows.push((ri, area.y + y_used, wrapped.len() as u16));
            y_used += wrapped.len() as u16;
            entries_rendered += 1;
        }
        *self.last_list_entry_rows.lock().unwrap() = entry_rows;

        if lines.is_empty() {
            // The footer already shows `+ new note · - delete`, so
            // only the "(no notes)" placeholder belongs up top.
            lines.push(Line::from(Span::styled(
                "  (no notes)",
                self.theme.text_dim,
            )));
        }

        // Render text in the left columns. Entries get the top portion
        // of the area; the footer hint sits in the reserved bottom
        // rows. Both rects span `inner_w` so they never overlap the
        // divider/scrollbar/gutter on the right.
        let text_rect = Rect {
            x: area.x,
            y: area.y,
            width: inner_w as u16,
            height: entries_height,
        };
        let footer_rect = Rect {
            x: area.x,
            y: area.y + entries_height,
            width: inner_w as u16,
            height: footer_rows,
        };
        let divider_rect = Rect {
            x: area.x + area.width.saturating_sub(1),
            y: area.y,
            width: 1,
            height: area.height,
        };
        let para = Paragraph::new(lines).wrap(Wrap { trim: false });
        frame.render_widget(para, text_rect);
        if footer_rows > 0 {
            // Footer label sits on the last reserved row; the row
            // above it stays blank for visual breathing.
            let mut footer_lines: Vec<Line<'static>> = Vec::with_capacity(footer_rows as usize);
            for _ in 0..footer_rows.saturating_sub(1) {
                footer_lines.push(Line::from(""));
            }
            let footer = if st.list_group_sel.is_some() {
                "  e read group  ·  n new"
            } else {
                "  n new note  ·  d delete"
            };
            footer_lines.push(Line::from(Span::styled(footer, self.theme.text_dim)));
            frame.render_widget(Paragraph::new(footer_lines), footer_rect);
        }
        // Divider column — always rendered. Pure visual separator
        // between list and content panes; sep_style picks up the
        // widget's focus/insert-mode tier so the whole widget
        // visibly lights up while typing.
        let divider_lines: Vec<Line<'_>> = (0..area.height)
            .map(|_| Line::from(Span::styled("│".to_string(), sep_style)))
            .collect();
        frame.render_widget(Paragraph::new(divider_lines), divider_rect);

        // Scrollbar — rendered only when content overflows. Sits in
        // the column immediately left of the divider, gutter-spaced
        // from the body text. Same track `│` / thumb `█` convention
        // as the content pane; thumb brightens when the list sub-
        // pane has focus.
        let total_entries = rows.len();
        let max_list_scroll = total_entries.saturating_sub(entries_rendered);
        if needs_scrollbar && entries_height > 0 {
            *self.last_max_list_scroll.lock().unwrap() = max_list_scroll as u16;
            let viewport_rows = entries_height as usize;
            let thumb_rows = if total_entries > 0 {
                ((viewport_rows * entries_rendered) / total_entries).max(1)
            } else {
                viewport_rows
            };
            let track_span_rows = viewport_rows.saturating_sub(thumb_rows);
            let thumb_top_rows = if max_list_scroll > 0 {
                (track_span_rows * (st.list_scroll as usize)) / max_list_scroll
            } else {
                0
            };
            let thumb_style = if list_focused {
                self.theme.text_plain
            } else {
                self.theme.text_dim
            };
            let track_style = self.theme.text_dim;
            let mut bar_lines: Vec<Line<'_>> = Vec::with_capacity(viewport_rows);
            for i in 0..viewport_rows {
                let in_thumb = i >= thumb_top_rows && i < thumb_top_rows + thumb_rows;
                let (glyph, style) = if in_thumb {
                    ("█", thumb_style)
                } else {
                    ("│", track_style)
                };
                bar_lines.push(Line::from(Span::styled(glyph.to_string(), style)));
            }
            let scrollbar_rect = Rect {
                x: area.x
                    + area
                        .width
                        .saturating_sub(divider_w + CONTENT_SCROLLBAR_WIDTH),
                y: area.y,
                width: CONTENT_SCROLLBAR_WIDTH,
                height: entries_height,
            };
            frame.render_widget(Paragraph::new(bar_lines), scrollbar_rect);
        } else {
            // No scrollbar this frame — keep last_max_list_scroll
            // accurate so the wheel-scroll handler doesn't think
            // there's anywhere to scroll.
            *self.last_max_list_scroll.lock().unwrap() = max_list_scroll as u16;
        }
    }

    /// Encode the focus/active matrix as `(caret, caret_style,
    /// title_style)` so `render_list` stays linear.
    fn list_entry_styles(
        &self,
        list_focused: bool,
        content_focused: bool,
        widget_focused: bool,
        is_active: bool,
    ) -> (&'static str, Style, Style) {
        if list_focused && is_active {
            (
                LIST_CARET,
                self.theme.text_focused,
                self.theme.text_focused.add_modifier(Modifier::BOLD),
            )
        } else if list_focused {
            (
                LIST_PLAIN_PREFIX,
                self.theme.text_plain,
                self.theme.text_plain,
            )
        } else if (content_focused || !widget_focused) && is_active {
            (
                LIST_PLAIN_PREFIX,
                self.theme.text_selected,
                self.theme.text_selected,
            )
        } else {
            (LIST_PLAIN_PREFIX, self.theme.text_dim, self.theme.text_dim)
        }
    }

    /// Board rendering: columns laid out side by side, one per `##
    /// Heading`, cards as checkbox lines. Only called from
    /// `render_content` in Normal mode for a board note — Insert mode
    /// always uses the flat editor below so editing a board note's
    /// raw text (adding headings, typing card text) works exactly
    /// like any other note.
    fn render_board(
        &self,
        frame: &mut Frame,
        area: Rect,
        model: &board::BoardModel,
        board_col: usize,
        board_row: usize,
        content_focused: bool,
    ) {
        if model.columns.is_empty() {
            let dim = self.theme.text_dim;
            let hint = vec![
                Line::from(""),
                Line::from(Span::styled("  Board note, no columns yet.", dim)),
                Line::from(Span::styled(
                    "  Press i and add \"## Column Name\" headings to get started.",
                    dim,
                )),
            ];
            frame.render_widget(Paragraph::new(hint).wrap(Wrap { trim: false }), area);
            return;
        }

        let footer_rows = CONTENT_FOOTER_ROWS.min(area.height);
        let body_height = area.height.saturating_sub(footer_rows);
        let cols_area = Rect {
            height: body_height,
            ..area
        };

        // One Fill(1) slot per column, with a 1-cell blank gap between
        // adjacent columns (not after the last) so each column's own
        // border reads as a distinct card rather than fusing into one
        // solid block — the "vertical divider" is the gap plus the
        // two colored borders either side of it.
        let mut constraints: Vec<Constraint> = Vec::with_capacity(model.columns.len() * 2 - 1);
        for i in 0..model.columns.len() {
            if i > 0 {
                constraints.push(Constraint::Length(1));
            }
            constraints.push(Constraint::Fill(1));
        }
        let split = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(constraints)
            .split(cols_area);
        let col_rects: Vec<Rect> = split.iter().step_by(2).copied().collect();

        for (ci, col) in model.columns.iter().enumerate() {
            let rect = col_rects[ci];
            if rect.width == 0 || rect.height == 0 {
                continue;
            }
            let is_selected_col = content_focused && ci == board_col;
            let accent = BOARD_COLUMN_PALETTE[ci % BOARD_COLUMN_PALETTE.len()];
            let (border_style, header_style) = if content_focused {
                let mut border = Style::default().fg(accent);
                if is_selected_col {
                    border = border.add_modifier(Modifier::BOLD);
                }
                (
                    border,
                    Style::default().fg(accent).add_modifier(Modifier::BOLD),
                )
            } else {
                (self.theme.text_dim, self.theme.text_dim)
            };
            let block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(border_style)
                .title(Span::styled(
                    format!(" {} ({}) ", col.title, col.cards.len()),
                    header_style,
                ));
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            if inner.width == 0 || inner.height == 0 {
                continue;
            }

            let mut lines: Vec<Line<'static>> = Vec::with_capacity(inner.height as usize + 1);
            if col.cards.is_empty() {
                lines.push(Line::from(Span::styled("  (empty)", self.theme.text_dim)));
            }

            let inner_w = inner.width as usize;
            let text_w = inner_w.saturating_sub(LIST_PREFIX_W).max(1);
            let cont_w = inner_w.saturating_sub(LIST_CONT_W).max(1);
            for (ri, card) in col.cards.iter().enumerate() {
                let selected = is_selected_col && ri == board_row;
                let (prefix, mut style) = if selected {
                    (LIST_CARET, self.theme.text_focused)
                } else if card.checked {
                    (LIST_PLAIN_PREFIX, self.theme.text_dim)
                } else {
                    (LIST_PLAIN_PREFIX, self.theme.text_plain)
                };
                if !content_focused {
                    style = self.theme.text_dim;
                }
                if card.checked {
                    style = style.add_modifier(Modifier::CROSSED_OUT);
                }
                let mark = if card.checked {
                    "\u{2713} "
                } else {
                    "\u{2610} "
                };
                let full_text = format!("{mark}{}", card.text);
                let wrapped = word_wrap(&full_text, text_w, cont_w);
                for (wi, w) in wrapped.into_iter().enumerate() {
                    let row_prefix: &str = if wi == 0 { prefix } else { LIST_CONT_INDENT };
                    lines.push(Line::from(vec![
                        Span::styled(row_prefix.to_string(), style),
                        Span::styled(w.text, style),
                    ]));
                }
            }
            frame.render_widget(Paragraph::new(lines), inner);
        }

        if footer_rows > 0 {
            let hint = "  h/j/k/l select \u{b7} space/x toggle \u{b7} a dispatch \u{b7} H/L move column \u{b7} o new card \u{b7} t toggle board";
            let footer_rect = Rect {
                x: area.x,
                y: area.y + body_height,
                width: area.width,
                height: footer_rows,
            };
            let mut flines: Vec<Line<'static>> = Vec::with_capacity(footer_rows as usize);
            for _ in 0..footer_rows.saturating_sub(1) {
                flines.push(Line::from(""));
            }
            flines.push(Line::from(Span::styled(
                hint.to_string(),
                self.theme.text_dim,
            )));
            frame.render_widget(Paragraph::new(flines), footer_rect);
        }
    }

    fn render_content(&self, frame: &mut Frame, area: Rect, widget_focused: bool) {
        // `mut` so we can auto-scroll the viewport when the cursor
        // moves outside it (typing past the visible bottom in insert
        // mode used to leave the cursor stranded off-screen).
        let mut st = self.state.lock().expect("notes state poisoned");
        let content_focused = widget_focused && st.focus == SubFocus::Content;
        if let Some(sections) = st.group_view() {
            drop(st);
            self.render_group_content(frame, area, &sections, content_focused);
            return;
        }
        let body = match st.active.and_then(|i| st.notes.get(i)) {
            Some(n) => n.body.clone(),
            None => String::new(),
        };

        // Board notes get their own layout entirely — columns laid
        // out side by side rather than the flat word-wrapped buffer
        // below. Only in Normal mode: Insert mode always drops back
        // to the flat editor so typing/adding headings works exactly
        // like any other note (see `board.rs`'s module doc).
        if st.active.is_some() && st.mode == Mode::Normal && board::is_board(&body) {
            let model = board::parse(&body);
            let board_col = st.board_col;
            let board_row = st.board_row;
            drop(st);
            self.render_board(frame, area, &model, board_col, board_row, content_focused);
            return;
        }

        if st.active.is_none() {
            let dim = self.theme.text_dim;
            let plain = self.theme.text_plain;
            // Group the help into Notes / Navigation / Editing
            // sections. Each section header uses plain (slightly
            // brighter) text; rows are dim. Two-column layout: a
            // narrow key column and a wider description column.
            let row = |key: &str, desc: &str| {
                Line::from(vec![
                    Span::raw("  "),
                    Span::styled(format!("{:<14}", key), plain),
                    Span::styled(desc.to_string(), dim),
                ])
            };
            let header = |label: &str| {
                Line::from(vec![
                    Span::raw("  "),
                    Span::styled(label.to_string(), plain),
                ])
            };
            let hint = vec![
                Line::from(""),
                Line::from(Span::styled(
                    "  No note selected. Press + to create one.",
                    dim,
                )),
                Line::from(""),
                header("Notes"),
                row("n", "new note (or +)"),
                row("d", "delete current note (or -; confirms)"),
                row("y", "yank entire note to clipboard"),
                Line::from(""),
                header("Navigation (VIEW mode)"),
                row("h / l", "focus list / focus content"),
                row("j / k", "scroll content (or switch notes in list)"),
                row("gg / G", "scroll to top / bottom"),
                row("i", "switch to EDIT mode at end of note"),
                Line::from(""),
                header("Editing (EDIT mode)"),
                row("ESC", "leave EDIT → VIEW"),
                row("Ctrl-A / Ctrl-E", "jump to line start / end"),
                row("Ctrl-U", "delete current line"),
                row("Ctrl-V", "paste from system clipboard"),
                row("Ctrl-Z", "undo"),
                row("Ctrl-Shift-Z", "redo"),
                row("mouse click", "position cursor"),
            ];
            let para = Paragraph::new(hint).wrap(Wrap { trim: false });
            frame.render_widget(para, area);
            return;
        }

        // Each source line is word-wrapped to fit the pane width.
        // Continuation rows are prefixed with a 2-space hanging
        // indent. Each resulting visual row is rendered at its own
        // y offset; we map (cursor_row, cursor_col) onto whichever
        // visual row currently owns that source-column position.
        let source_lines: Vec<String> = if body.is_empty() {
            vec![String::new()]
        } else {
            // `split('\n')` returns one extra trailing "" when body ends
            // with '\n' — that's exactly the empty row the cursor needs
            // to sit on after pressing Enter at end-of-file. Keep it.
            body.split('\n').map(|s| s.to_string()).collect()
        };

        // Reserve the rightmost column for the scrollbar plus a 1-cell
        // gutter so body glyphs don't crowd the bar. Width math for
        // both wrap and click-to-cursor needs to use the reduced
        // width so visual columns match what the user sees.
        let scrollbar_w = CONTENT_SCROLLBAR_WIDTH.min(area.width);
        let gutter_w = if area.width > scrollbar_w {
            SCROLLBAR_GUTTER.min(area.width - scrollbar_w)
        } else {
            0
        };
        let text_w = area
            .width
            .saturating_sub(scrollbar_w)
            .saturating_sub(gutter_w);
        let pane_w = text_w as usize;
        let cont_w = pane_w.saturating_sub(CONTENT_HANGING_INDENT).max(1);

        // Build the flattened visual-row list. Each entry carries the
        // source row + source-column range it represents so the cursor
        // can be placed regardless of how the wrap splits the line.
        let mut visual: Vec<(usize, WrapRow, bool)> = Vec::new();
        for (sr, src) in source_lines.iter().enumerate() {
            let wraps = word_wrap(src, pane_w, cont_w);
            for (wi, wrap) in wraps.into_iter().enumerate() {
                visual.push((sr, wrap, wi > 0));
            }
        }

        let cursor_visible = content_focused && cursor_blink_visible(st.mode);
        let cursor_row = st.cursor_row;
        let cursor_col = st.cursor_col;
        let mode = st.mode;

        // Reserve the bottom rows for the mode/help hint, mirroring the
        // list pane's footer. Body rows render above; the footer label
        // sits in the reserved bottom row.
        let footer_rows = CONTENT_FOOTER_ROWS.min(area.height);
        let body_height = area.height.saturating_sub(footer_rows);
        let max_rows = body_height as usize;

        // Publish the max valid scroll for the key handler to clamp
        // against; the user can only scroll when the note exceeds the
        // visible row count. Then clamp the rendered scroll so a
        // previously-set value doesn't paint an empty pane.
        let max_scroll: u16 = (visual.len() as u16).saturating_sub(body_height);
        *self.last_max_content_scroll.lock().unwrap() = max_scroll;

        // Three-tier body brightness so the user can tell at a glance
        // what's happening: dim when input goes elsewhere, plain when
        // we own focus but aren't editing, brilliant when we're
        // actively editing. Mirrors the cursor blink as a redundant
        // "you are editing right now" signal.
        let body_style = if !content_focused {
            self.theme.text_dim
        } else if st.mode == Mode::Insert {
            self.theme.text_brilliant
        } else {
            self.theme.text_plain
        };

        // Identify which visual row owns the cursor. Prefer the *later*
        // matching row at a wrap boundary so the cursor "moves to the
        // next visual line" the moment the wrap kicks in, matching
        // editor convention.
        let cursor_visual_idx: Option<usize> = if cursor_visible {
            visual
                .iter()
                .enumerate()
                .rev()
                .find(|(_, (sr, w, _))| {
                    *sr == cursor_row
                        && cursor_col >= w.source_col_start
                        && cursor_col <= w.source_col_end
                })
                .map(|(i, _)| i)
        } else {
            None
        };

        // Auto-scroll: if the cursor moved outside the current
        // viewport (e.g. typing past the last visible row in insert
        // mode), nudge content_scroll just-enough to bring it back.
        // We snap rather than center, matching standard editor
        // behavior — no jarring viewport jumps from line-by-line edits.
        if let Some(cv) = cursor_visual_idx {
            let cv_u16 = cv as u16;
            if cv_u16 < st.content_scroll {
                st.content_scroll = cv_u16;
            } else if body_height > 0 && cv_u16 >= st.content_scroll + body_height {
                st.content_scroll = cv_u16 + 1 - body_height;
            }
        }
        let scroll = (st.content_scroll.min(max_scroll)) as usize;

        for (rendered_idx, vi) in (scroll..visual.len().min(scroll + max_rows)).enumerate() {
            let (_, wrap, is_cont) = &visual[vi];
            let indent: &str = if *is_cont { "  " } else { "" };
            let line = if Some(vi) == cursor_visual_idx {
                let visual_col = indent.chars().count() + (cursor_col - wrap.source_col_start);
                let combined = format!("{indent}{}", wrap.text);
                // Pass body_style so the non-cursor cells on the cursor
                // line stay at the same brightness as every other body
                // line — otherwise the whole line flashes plain↔brilliant
                // every 500ms as the cursor blinks.
                render_cursor_line(&combined, visual_col, mode, body_style, &self.theme)
            } else {
                Line::from(vec![
                    Span::styled(indent.to_string(), body_style),
                    Span::styled(wrap.text.clone(), body_style),
                ])
            };
            let row_rect = Rect {
                x: area.x,
                y: area.y + rendered_idx as u16,
                width: text_w,
                height: 1,
            };
            frame.render_widget(Paragraph::new(line), row_rect);
        }

        // Right-edge scroll indicator. Always painted (even when the
        // note fits in the pane) so the body's right column stays
        // stable — no reflow the first time a note grows past the
        // viewport. Thumb height is proportional to the visible
        // fraction; thumb top moves proportionally to scroll within
        // max_scroll. When the note fits, the bar fills the column
        // as "you can see everything."
        self.render_content_scrollbar(
            frame,
            area,
            body_height,
            visual.len(),
            scroll,
            max_scroll,
            content_focused,
        );

        let hint = content_footer_hint(mode, content_focused);
        self.render_content_footer(frame, area, body_height, footer_rows, hint);
    }

    /// Read-only combined view of every note below the selected
    /// group (see [`group_sections`]). Scrolls with the same
    /// `content_scroll` as a note body; there is no cursor.
    fn render_group_content(
        &self,
        frame: &mut Frame,
        area: Rect,
        sections: &[GroupSection],
        content_focused: bool,
    ) {
        let scrollbar_w = CONTENT_SCROLLBAR_WIDTH.min(area.width);
        let gutter_w = if area.width > scrollbar_w {
            SCROLLBAR_GUTTER.min(area.width - scrollbar_w)
        } else {
            0
        };
        let text_w = area
            .width
            .saturating_sub(scrollbar_w)
            .saturating_sub(gutter_w);
        let footer_rows = CONTENT_FOOTER_ROWS.min(area.height);
        let body_height = area.height.saturating_sub(footer_rows);

        let body_style = if content_focused {
            self.theme.text_plain
        } else {
            self.theme.text_dim
        };
        let lines = if sections.is_empty() {
            vec![Line::from(Span::styled(
                "  No notes in this group.",
                self.theme.text_dim,
            ))]
        } else {
            group_section_lines(
                sections,
                text_w as usize,
                self.theme.text_focused,
                body_style,
                self.theme.text_dim,
            )
        };

        let max_scroll = (lines.len() as u16).saturating_sub(body_height);
        *self.last_max_content_scroll.lock().unwrap() = max_scroll;
        let scroll = {
            let st = self.state.lock().expect("notes state poisoned");
            st.content_scroll.min(max_scroll) as usize
        };
        let total = lines.len();
        let visible: Vec<Line<'static>> = lines
            .into_iter()
            .skip(scroll)
            .take(body_height as usize)
            .collect();
        frame.render_widget(
            Paragraph::new(visible),
            Rect {
                width: text_w,
                height: body_height,
                ..area
            },
        );
        self.render_content_scrollbar(
            frame,
            area,
            body_height,
            total,
            scroll,
            max_scroll,
            content_focused,
        );
        let hint = if content_focused {
            "  READ-ONLY group · j/k scroll · h list · y copy all"
        } else {
            "  READ-ONLY group · e to read · y copy all"
        };
        self.render_content_footer(frame, area, body_height, footer_rows, hint);
    }

    /// Right-edge scroll indicator. Always painted (even when the
    /// content fits in the pane) so the body's right column stays
    /// stable — no reflow the first time a note grows past the
    /// viewport. Thumb height is proportional to the visible
    /// fraction; thumb top moves proportionally to scroll within
    /// max_scroll. When the content fits, the bar fills the column
    /// as "you can see everything."
    #[allow(clippy::too_many_arguments)]
    fn render_content_scrollbar(
        &self,
        frame: &mut Frame,
        area: Rect,
        body_height: u16,
        total_rows: usize,
        scroll: usize,
        max_scroll: u16,
        content_focused: bool,
    ) {
        let scrollbar_w = CONTENT_SCROLLBAR_WIDTH.min(area.width);
        if scrollbar_w == 0 || body_height == 0 {
            return;
        }
        let viewport = body_height as usize;
        let total = total_rows.max(viewport);
        let thumb_h = if total > viewport {
            ((viewport * viewport) / total).max(1)
        } else {
            viewport
        };
        let track_span = viewport.saturating_sub(thumb_h);
        let thumb_top = if max_scroll > 0 {
            (track_span * scroll) / max_scroll as usize
        } else {
            0
        };
        let thumb_style = if content_focused {
            self.theme.text_plain
        } else {
            self.theme.text_dim
        };
        let track_style = self.theme.text_dim;
        let mut bar_lines: Vec<Line<'_>> = Vec::with_capacity(viewport);
        for i in 0..viewport {
            let in_thumb = i >= thumb_top && i < thumb_top + thumb_h;
            let (glyph, style) = if in_thumb {
                ("█", thumb_style)
            } else {
                ("│", track_style)
            };
            bar_lines.push(Line::from(Span::styled(glyph.to_string(), style)));
        }
        let scrollbar_rect = Rect {
            x: area.x + area.width - scrollbar_w,
            y: area.y,
            width: scrollbar_w,
            height: body_height,
        };
        frame.render_widget(Paragraph::new(bar_lines), scrollbar_rect);
    }

    /// Mode/focus hint in the content pane's bottom row. Skipped
    /// entirely when there's no room.
    fn render_content_footer(
        &self,
        frame: &mut Frame,
        area: Rect,
        body_height: u16,
        footer_rows: u16,
        hint: &str,
    ) {
        if footer_rows == 0 {
            return;
        }
        let footer_rect = Rect {
            x: area.x,
            y: area.y + body_height,
            width: area.width,
            height: footer_rows,
        };
        let mut lines: Vec<Line<'static>> = Vec::with_capacity(footer_rows as usize);
        for _ in 0..footer_rows.saturating_sub(1) {
            lines.push(Line::from(""));
        }
        lines.push(Line::from(Span::styled(
            hint.to_string(),
            self.theme.text_dim,
        )));
        frame.render_widget(Paragraph::new(lines), footer_rect);
    }

    fn ask_dispatch(&self) {
        let mut st = self.state.lock().expect("notes state poisoned");
        if st.dispatching {
            st.set_status("Agent dispatch already in progress");
            return;
        }
        let Some(note) = st.active.and_then(|i| st.notes.get(i)) else {
            return;
        };
        if board::parse(&note.body)
            .columns
            .get(st.board_col)
            .and_then(|c| c.cards.get(st.board_row))
            .is_none()
        {
            return;
        }
        match dispatch::Dispatch::build(
            self.config.agent.as_deref().unwrap_or("codex"),
            note,
            st.board_col,
            st.board_row,
            &st.notes,
        ) {
            Ok(dispatch) => st.confirm_dispatch = Some(dispatch),
            Err(err) => st.set_status(err.to_string()),
        }
    }

    fn handle_dispatch_key(&self, key: KeyEvent) -> EventResult {
        let mut st = self.state.lock().expect("notes state poisoned");
        let Some(dispatch) = st.confirm_dispatch.take() else {
            return EventResult::Handled;
        };
        if !matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
            || crate::ui::modal::dispatch_key(key) != crate::ui::modal::ConfirmChoice::Confirm
        {
            return EventResult::Handled;
        }
        let workspace = match (
            std::env::var("HERDR_ENV"),
            std::env::var("HERDR_WORKSPACE_ID"),
        ) {
            (Ok(env), Ok(workspace)) if env == "1" && !workspace.is_empty() => workspace,
            _ => {
                st.set_status("Dispatch requires docket running inside Herdr");
                return EventResult::Handled;
            }
        };
        let notes_dir = store::notes_dir(&self.root, &self.instance);
        st.dispatching = true;
        st.set_status("Agent running in Herdr; result will be saved here…");
        let source_note_id = st
            .active
            .and_then(|i| st.notes.get(i))
            .map(|note| note.id.clone());
        let state = self.state.clone();
        tokio::spawn(async move {
            let result = dispatch.launch(&workspace, &notes_dir).await;
            let mut st = state.lock().expect("notes state poisoned");
            st.dispatching = false;
            match result {
                Ok(path) => {
                    st.load_dispatch_result(&notes_dir, &path, source_note_id.as_deref());
                }
                Err(err) => {
                    tracing::warn!(error = ?err, "notes: dispatch failed");
                    st.set_status(format!("{err:#}"));
                }
            }
            st.dirty = true;
        });
        EventResult::Handled
    }

    fn render_confirm_modal(&self, frame: &mut Frame, parent: Rect, name: &str) {
        // Truncate long note names so the modal body stays neat —
        // the shared helper renders the target string verbatim.
        let title = truncate_for_meta(name, 40);
        crate::ui::modal::render(
            frame,
            parent,
            &self.theme,
            crate::ui::modal::ConfirmModal {
                title: " Delete note? ",
                target: &title,
                hint: None,
                // Notes likes a slightly wider modal than tickers
                // (54 vs 48) to keep long-ish note names readable
                // without truncation at the body row.
                max_width: 54,
            },
        );
    }

    /// Centred, scrollable overlay showing the resolved bodies of
    /// every `[[wikilink]]` on the board card the preview was opened
    /// from (see `open_board_link_preview`). Bespoke rather than the
    /// shared `crate::ui::modal` primitive — that one is a fixed-size
    /// y/N confirm shape, this needs to fit and scroll arbitrary note
    /// bodies.
    fn render_link_preview_modal(&self, frame: &mut Frame, parent: Rect) {
        let (entries, scroll) = {
            let st = self.state.lock().expect("notes state poisoned");
            let Some(preview) = st.board_link_preview.as_ref() else {
                return;
            };
            (preview.entries.clone(), preview.scroll)
        };

        const MIN_W: u16 = 30;
        const MIN_H: u16 = 8;
        if parent.width < MIN_W + 2 || parent.height < MIN_H + 2 {
            return;
        }
        let w = (parent.width * 4 / 5)
            .max(MIN_W)
            .min(parent.width.saturating_sub(2));
        let h = (parent.height * 4 / 5)
            .max(MIN_H)
            .min(parent.height.saturating_sub(2));
        let rect = Rect {
            x: parent.x + (parent.width - w) / 2,
            y: parent.y + (parent.height - h) / 2,
            width: w,
            height: h,
        };
        frame.render_widget(Clear, rect);

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(self.theme.border_focused)
            .title(Span::styled(
                " Linked notes ",
                self.theme.selected_row_style(),
            ));
        let inner = block.inner(rect);
        frame.render_widget(block, rect);

        let footer_rows: u16 = 1;
        let body_height = inner.height.saturating_sub(footer_rows);
        let text_w = inner.width as usize;

        let mut lines: Vec<Line<'static>> = Vec::new();
        for (i, (name, target)) in entries.iter().enumerate() {
            if i > 0 {
                lines.push(Line::from(""));
            }
            lines.push(Line::from(Span::styled(
                format!("[[{name}]]"),
                self.theme.text_focused,
            )));
            match target {
                LinkTarget::Note(text) => {
                    for raw_line in text.lines() {
                        for wrap in word_wrap(raw_line, text_w, text_w) {
                            lines.push(Line::from(Span::styled(wrap.text, self.theme.text_plain)));
                        }
                    }
                }
                LinkTarget::Group(sections) => {
                    lines.push(Line::from(""));
                    lines.extend(group_section_lines(
                        sections,
                        text_w,
                        self.theme.text_brilliant,
                        self.theme.text_plain,
                        self.theme.text_dim,
                    ));
                }
                LinkTarget::Missing => {
                    lines.push(Line::from(Span::styled(
                        "  (note not found)",
                        self.theme.text_dim,
                    )));
                }
            }
        }

        let max_scroll = (lines.len() as u16).saturating_sub(body_height);
        *self.last_link_preview_max_scroll.lock().unwrap() = max_scroll;
        let scroll = scroll.min(max_scroll);

        let visible: Vec<Line<'static>> = lines
            .into_iter()
            .skip(scroll as usize)
            .take(body_height as usize)
            .collect();
        let body_rect = Rect {
            x: inner.x,
            y: inner.y,
            width: inner.width,
            height: body_height,
        };
        frame.render_widget(Paragraph::new(visible), body_rect);

        let footer_rect = Rect {
            x: inner.x,
            y: inner.y + body_height,
            width: inner.width,
            height: footer_rows,
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "  j/k scroll  ·  any other key closes",
                self.theme.text_dim,
            ))),
            footer_rect,
        );
    }

    fn handle_confirm_key(&self, key: KeyEvent) -> EventResult {
        match crate::ui::modal::dispatch_key(key) {
            crate::ui::modal::ConfirmChoice::Confirm => self.delete_active(),
            crate::ui::modal::ConfirmChoice::Cancel => {
                self.state
                    .lock()
                    .expect("notes state poisoned")
                    .confirm_delete = None;
            }
        }
        EventResult::Handled
    }

    /// `e`/Enter on a board card: if the card carries a hidden email
    /// reference (written by Email's extract-to-notes action just
    /// above the checklist line), request opening that email instead
    /// — see `take_open_email_request`. Otherwise falls back to the
    /// `[[wikilink]]` preview modal below. No-op (with a status hint)
    /// if neither applies. Links are resolved against every loaded
    /// note's title — a match is exact (trimmed), same as Obsidian's
    /// default behavior.
    fn open_board_link_preview(&self) {
        let mut st = self.state.lock().expect("notes state poisoned");
        let Some(active) = st.active else { return };
        let Some(note) = st.notes.get(active) else {
            return;
        };
        let model = board::parse(&note.body);
        let Some(card) = model
            .columns
            .get(st.board_col)
            .and_then(|c| c.cards.get(st.board_row))
        else {
            return;
        };
        // An extracted card's email reference sits one or two lines
        // above the checklist line itself (marker comment, then the
        // ref comment) — check both rather than assuming a fixed
        // offset, so hand-edited notes stay tolerant.
        let lines: Vec<&str> = note.body.split('\n').collect();
        let email_ref = [1usize, 2usize].into_iter().find_map(|back| {
            card.line
                .checked_sub(back)
                .and_then(|i| lines.get(i))
                .and_then(|l| parse_email_ref_line(l))
        });
        if let Some((account, message_ref)) = email_ref {
            st.open_email_request = Some((account, message_ref));
            return;
        }
        let links = board::extract_links(&card.text);
        if links.is_empty() {
            st.set_status("No [[links]] in this card");
            return;
        }
        let entries = links
            .into_iter()
            .map(|name| {
                let target = resolve_link(&st.notes, &name);
                (name, target)
            })
            .collect();
        st.board_link_preview = Some(LinkPreview { entries, scroll: 0 });
    }

    /// Key dispatch while the link-preview modal is open: `j`/`k`
    /// (and arrows) scroll, anything else closes it — same "any other
    /// key cancels" convention as the delete-confirm modal.
    fn handle_link_preview_key(&self, key: KeyEvent) -> EventResult {
        let mut st = self.state.lock().expect("notes state poisoned");
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                let max = *self.last_link_preview_max_scroll.lock().unwrap();
                if let Some(p) = st.board_link_preview.as_mut() {
                    p.scroll = p.scroll.saturating_add(1).min(max);
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let Some(p) = st.board_link_preview.as_mut() {
                    p.scroll = p.scroll.saturating_sub(1);
                }
            }
            _ => st.board_link_preview = None,
        }
        EventResult::Handled
    }

    fn handle_normal_key(&self, key: KeyEvent) -> EventResult {
        let mut st = self.state.lock().expect("notes state poisoned");
        st.status = None;

        // Whether board-specific navigation/mutation keys apply: only
        // when the content pane has focus and the active note carries
        // the board marker (see `board.rs`). Gates every board-only
        // arm below so a plain note's normal-mode behavior is
        // unchanged.
        let group_view = st.list_group_sel.is_some();
        let board_ctx = !group_view
            && st.focus == SubFocus::Content
            && st
                .active
                .and_then(|i| st.notes.get(i))
                .map(|n| board::is_board(&n.body))
                .unwrap_or(false);

        // Two-key chord handling. `gg` jumps to top in this view-only
        // mode; `dd` was removed because there's no cursor to anchor
        // a "current line" against — line edits happen in insert mode.
        //
        // Chord completion is scoped to the content sub-pane (same as
        // the `g` / `G` bindings below). When the chord was started
        // from content focus and the user has since moved to list
        // focus, drop the pending state and fall through.
        match st.pending {
            PendingChord::G if st.focus == SubFocus::Content => {
                st.pending = PendingChord::None;
                if matches!(key.code, KeyCode::Char('g')) {
                    st.content_scroll = 0;
                    return EventResult::Handled;
                }
            }
            PendingChord::G => {
                st.pending = PendingChord::None;
            }
            PendingChord::None => {}
        }

        match key.code {
            // `n` and `+` both create; `d` and `-` both delete. The
            // letter forms match the platform convention (`n` =
            // new, `d` = delete); the punctuation forms preserve
            // muscle memory from the original bindings. Both will
            // continue to work — pick whichever you reach for.
            KeyCode::Char('n') | KeyCode::Char('+') => {
                drop(st);
                self.create_note();
                EventResult::Handled
            }
            KeyCode::Char('d') | KeyCode::Char('-') if group_view => {
                st.set_status("Select a note to delete");
                EventResult::Handled
            }
            KeyCode::Char('i') | KeyCode::Char('t') if group_view => {
                st.set_status("Group view is read-only — select a note to edit");
                EventResult::Handled
            }
            KeyCode::Char('d') | KeyCode::Char('-') => {
                if let Some(active) = st.active {
                    if let Some(note) = st.notes.get(active) {
                        st.confirm_delete = Some(note.display_name().to_string());
                    }
                }
                EventResult::Handled
            }
            KeyCode::Char('i') => {
                st.mode = Mode::Insert;
                st.focus = SubFocus::Content;
                // Land the cursor at end-of-note so insert continues
                // from where typing would naturally pick up. Cleaner
                // than resuming wherever the cursor happened to be
                // from a previous insert session.
                if let Some(active) = st.active {
                    if let Some((row, col)) = st.notes.get(active).map(|note| {
                        let total = active_line_count_for(&note.body);
                        let last_row = total.saturating_sub(1);
                        (last_row, line_char_len(&note.body, last_row))
                    }) {
                        st.cursor_row = row;
                        st.cursor_col = col;
                    }
                }
                EventResult::Handled
            }
            KeyCode::Char('y') => {
                drop(st);
                self.yank_active();
                EventResult::Handled
            }
            // Toggle the active note between plain and board rendering
            // (see `board.rs`). Works either direction; only needs
            // content focus and an active note. Lowercase, so it
            // doesn't collide with the app-wide Shift+<letter> widget-
            // shortcut dispatcher.
            KeyCode::Char('t') if st.focus == SubFocus::Content && st.active.is_some() => {
                drop(st);
                self.toggle_board_marker();
                EventResult::Handled
            }
            KeyCode::Char('a') if board_ctx => {
                drop(st);
                self.ask_dispatch();
                EventResult::Handled
            }
            // Board-only: append a new card to the selected column and
            // drop into EDIT mode with the cursor at its end — the
            // "add a card" affordance, mirroring vim's `o`.
            KeyCode::Char('o') if board_ctx => {
                drop(st);
                self.append_board_card();
                EventResult::Handled
            }
            // Board-only: toggle the selected card's checkbox.
            KeyCode::Char(' ') | KeyCode::Char('x') if board_ctx => {
                drop(st);
                self.toggle_board_checkbox();
                EventResult::Handled
            }
            // Board-only: open the selected card's [[wikilink]]
            // preview — same `e`/`Enter` expand convention News,
            // Feeds, and Email already use.
            KeyCode::Char('e') | KeyCode::Enter if board_ctx => {
                drop(st);
                self.open_board_link_preview();
                EventResult::Handled
            }
            // Board-only: move the selected card into the adjacent
            // column. Shift+letter, so it's scoped to board_ctx the
            // same way `G` reserves fallthrough to the app's global
            // widget-shortcut dispatcher when it doesn't apply.
            KeyCode::Char('H') if board_ctx => {
                drop(st);
                self.move_board_card(-1);
                EventResult::Handled
            }
            KeyCode::Char('L') if board_ctx => {
                drop(st);
                self.move_board_card(1);
                EventResult::Handled
            }
            // Board-only: k/j move the selection within the current
            // column; l/h move it across columns, falling through to
            // the plain h/l sub-pane-focus toggle at the left boundary
            // (same boundary convention as the flat editor).
            KeyCode::Char('k') | KeyCode::Up if board_ctx => {
                st.board_row = st.board_row.saturating_sub(1);
                EventResult::Handled
            }
            KeyCode::Char('j') | KeyCode::Down if board_ctx => {
                drop(st);
                self.move_board_selection_down();
                EventResult::Handled
            }
            KeyCode::Char('l') | KeyCode::Right if board_ctx => {
                drop(st);
                self.move_board_column(1);
                EventResult::Handled
            }
            KeyCode::Char('h') | KeyCode::Left if board_ctx => {
                if st.board_col == 0 {
                    st.focus = SubFocus::List;
                } else {
                    drop(st);
                    self.move_board_column(-1);
                }
                EventResult::Handled
            }
            // `gg` / `G` are content-scroll gestures, so they only
            // bind when the content sub-pane has focus. With list
            // focus they fall through (Ignored) so the app's
            // `Shift+<letter>` focus dispatcher can claim `Shift+G`
            // for the Gallery widget — otherwise notes would shadow
            // every G-prefix shortcut letter no matter which sub-
            // pane was active.
            KeyCode::Char('g') if st.focus == SubFocus::Content => {
                st.pending = PendingChord::G;
                EventResult::Handled
            }
            KeyCode::Char('G') if st.focus == SubFocus::Content => {
                // Scroll to bottom — use the render-published max so
                // we land exactly at the last visual row instead of
                // having render clamp from u16::MAX on the next pass.
                let max = *self.last_max_content_scroll.lock().unwrap();
                st.content_scroll = max;
                EventResult::Handled
            }
            KeyCode::Char(' ') if st.focus == SubFocus::List => {
                drop(st);
                self.list_toggle();
                EventResult::Handled
            }
            // List focus: h / l walk the note tree — collapse/expand a
            // group, or step to its parent/first child. `l` on a leaf
            // still hands focus to the content pane.
            KeyCode::Char('h') | KeyCode::Left if st.focus == SubFocus::List => {
                drop(st);
                self.list_left();
                EventResult::Handled
            }
            KeyCode::Char('l') | KeyCode::Right if st.focus == SubFocus::List => {
                drop(st);
                self.list_right();
                EventResult::Handled
            }
            // h / l switch sub-pane focus directly — they never move
            // a "cursor" in normal mode because normal mode has none.
            KeyCode::Char('h') | KeyCode::Left => {
                st.focus = SubFocus::List;
                EventResult::Handled
            }
            KeyCode::Char('l') | KeyCode::Right => {
                st.focus = SubFocus::Content;
                EventResult::Handled
            }
            // `e` in the list reads the selected row in the content
            // pane — the only keyboard way into a group's combined
            // view, since h/l/Enter on a group walk the tree.
            KeyCode::Char('e') if st.focus == SubFocus::List => {
                st.focus = SubFocus::Content;
                EventResult::Handled
            }
            // Enter while the list is focused: "open" the selected note
            // by jumping focus to the content pane, or toggle a group
            // row that has no note of its own. Ignored when the content
            // pane already has focus.
            KeyCode::Enter if st.focus == SubFocus::List => {
                drop(st);
                self.list_enter();
                EventResult::Handled
            }
            // j / k:
            //   - List focused: cycle through notes.
            //   - Content focused: scroll the note viewport by one row.
            KeyCode::Char('j') | KeyCode::Down => {
                if st.focus == SubFocus::List {
                    drop(st);
                    self.move_list_cursor(1);
                } else {
                    // Only advance if the note actually has more rows
                    // than the viewport — `max_scroll` of zero means
                    // everything already fits, so j is a no-op.
                    let max = *self.last_max_content_scroll.lock().unwrap();
                    st.content_scroll = st.content_scroll.saturating_add(1).min(max);
                }
                EventResult::Handled
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if st.focus == SubFocus::List {
                    drop(st);
                    self.move_list_cursor(-1);
                } else {
                    st.content_scroll = st.content_scroll.saturating_sub(1);
                }
                EventResult::Handled
            }
            // Normal mode has no pending state to clear, so Esc propagates to
            // the app-level zoom handler (zoom-contract requirement: every widget
            // must let Esc exit zoom when nothing internal is pending).
            KeyCode::Esc => EventResult::Ignored,
            _ => EventResult::Ignored,
        }
    }

    fn handle_insert_key(&self, key: KeyEvent) -> EventResult {
        // Ctrl chords (insert mode only): editor-style line/edit ops.
        //   Ctrl-A / Ctrl-E — line start / line end
        //   Ctrl-U          — delete current line
        //   Ctrl-V          — paste from system clipboard
        //   Ctrl-Z          — undo
        //   Ctrl-Shift-Z    — redo
        // Other Ctrl chords are ignored; the app suppresses globals while editing.
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            let shift = key.modifiers.contains(KeyModifiers::SHIFT);
            match key.code {
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    let mut st = self.state.lock().expect("notes state poisoned");
                    st.cursor_col = 0;
                    return EventResult::Handled;
                }
                KeyCode::Char('e') | KeyCode::Char('E') => {
                    let mut st = self.state.lock().expect("notes state poisoned");
                    let len = active_line_len(&st);
                    st.cursor_col = len;
                    return EventResult::Handled;
                }
                KeyCode::Char('u') | KeyCode::Char('U') => {
                    self.delete_current_line();
                    return EventResult::Handled;
                }
                // Direct system-clipboard read via arboard. Bracketed
                // paste (Cmd+V on macOS terminals) is the primary path
                // via `handle_paste`, but some terminal / event-reader
                // combinations swallow the OSC sequence (notably Kitty's
                // Cmd+V on some configurations), so Ctrl-V gives the
                // user a deterministic fallback that talks to
                // NSPasteboard / X11 directly. Routes through
                // `paste_text` so a multi-paragraph paste still produces
                // exactly one undo snapshot.
                KeyCode::Char('v') | KeyCode::Char('V') => {
                    if let Some(text) = crate::clipboard::paste() {
                        self.paste_text(&text);
                    } else {
                        self.state
                            .lock()
                            .expect("notes state poisoned")
                            .set_status("Clipboard empty or unreachable");
                    }
                    return EventResult::Handled;
                }
                KeyCode::Char('z') | KeyCode::Char('Z') => {
                    if shift {
                        self.redo();
                    } else {
                        self.undo();
                    }
                    return EventResult::Handled;
                }
                _ => return EventResult::Ignored,
            }
        }
        // Strip Shift — letter codes already encode case.
        if key.modifiers != KeyModifiers::NONE && key.modifiers != KeyModifiers::SHIFT {
            return EventResult::Ignored;
        }
        match key.code {
            KeyCode::Esc => {
                let mut st = self.state.lock().expect("notes state poisoned");
                st.mode = Mode::Normal;
                EventResult::Handled
            }
            KeyCode::Char(c) => {
                self.insert_char(c);
                EventResult::Handled
            }
            KeyCode::Enter => {
                self.insert_char('\n');
                EventResult::Handled
            }
            KeyCode::Backspace => {
                self.backspace();
                EventResult::Handled
            }
            KeyCode::Left => {
                let mut st = self.state.lock().expect("notes state poisoned");
                let _ = self.move_cursor_h(&mut st, -1);
                EventResult::Handled
            }
            KeyCode::Right => {
                let mut st = self.state.lock().expect("notes state poisoned");
                let _ = self.move_cursor_h(&mut st, 1);
                EventResult::Handled
            }
            KeyCode::Up => {
                let mut st = self.state.lock().expect("notes state poisoned");
                self.move_cursor_v(&mut st, -1);
                EventResult::Handled
            }
            KeyCode::Down => {
                let mut st = self.state.lock().expect("notes state poisoned");
                self.move_cursor_v(&mut st, 1);
                EventResult::Handled
            }
            _ => EventResult::Ignored,
        }
    }
}

/// Translate a click inside the content pane into a `(source_row,
/// source_col)` cursor position. Walks the same word-wrap the
/// renderer uses so the click lands on the source column the user
/// actually sees under their cursor cell. Returns `None` when the
/// click falls past the last rendered visual row (e.g. clicked into
/// the bottom-pad area) — caller leaves the cursor where it was.
fn cursor_position_for_click(
    st: &NotesState,
    local_y: u16,
    local_x: u16,
    pane_w: usize,
) -> Option<(usize, usize)> {
    let active = st.active?;
    let body = st
        .notes
        .get(active)
        .map(|n| n.body.clone())
        .unwrap_or_default();
    let source_lines: Vec<String> = if body.is_empty() {
        vec![String::new()]
    } else {
        body.split('\n').map(|s| s.to_string()).collect()
    };
    let cont_w = pane_w.saturating_sub(CONTENT_HANGING_INDENT).max(1);

    // Build visual rows exactly as render_content does.
    let mut visual: Vec<(usize, WrapRow, bool)> = Vec::new();
    for (sr, src) in source_lines.iter().enumerate() {
        for (wi, wrap) in word_wrap(src, pane_w, cont_w).into_iter().enumerate() {
            visual.push((sr, wrap, wi > 0));
        }
    }

    let target_visual = (st.content_scroll as usize) + (local_y as usize);
    let (source_row, wrap, is_cont) = visual.get(target_visual)?;
    let indent_w = if *is_cont { CONTENT_HANGING_INDENT } else { 0 };
    // Column offset within the visual row, in source-char units:
    //   - clicks inside the indent map to col 0 of the wrap chunk
    //   - clicks past the rendered chars clamp to end-of-chunk
    let visual_col = local_x as usize;
    let in_chunk = visual_col.saturating_sub(indent_w);
    let chunk_chars = wrap.text.chars().count();
    let col_within = in_chunk.min(chunk_chars);
    Some((*source_row, wrap.source_col_start + col_within))
}

fn point_in(rect: Rect, x: u16, y: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && x >= rect.x
        && x < rect.x.saturating_add(rect.width)
        && y >= rect.y
        && y < rect.y.saturating_add(rect.height)
}

/// Compute the list column's target width for a given pane width.
/// Caps at `LIST_COL_TARGET` cells and `LIST_COL_PCT_OF_PANE` percent
/// of the pane — the percent cap keeps narrow panes from giving the
/// list a disproportionate share of the available cells.
fn list_col_width(pane_width: u16) -> u16 {
    let pct_cap = (pane_width as u32 * LIST_COL_PCT_OF_PANE as u32 / 100) as u16;
    pct_cap.min(LIST_COL_TARGET)
}

/// Shrink `rect` by trimming from each side. Each saturating-subtracts
/// against the relevant dimension, so over-padding yields a zero-sized
/// rect rather than panicking. Callers guard against rendering into
/// empty rects.
fn pad_rect(rect: Rect, top: u16, bottom: u16, right: u16) -> Rect {
    let top_take = top.min(rect.height);
    let after_top = Rect {
        x: rect.x,
        y: rect.y.saturating_add(top_take),
        width: rect.width,
        height: rect.height.saturating_sub(top_take),
    };
    let bottom_take = bottom.min(after_top.height);
    let after_bottom = Rect {
        height: after_top.height.saturating_sub(bottom_take),
        ..after_top
    };
    Rect {
        width: after_bottom
            .width
            .saturating_sub(right.min(after_bottom.width)),
        ..after_bottom
    }
}

/// Cursor visibility: insert mode blinks (500 ms half-period), normal
/// mode hides the cursor entirely.
fn cursor_blink_visible(mode: Mode) -> bool {
    match mode {
        Mode::Normal => false,
        Mode::Insert => {
            let elapsed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            (elapsed / CURSOR_BLINK_HALF_PERIOD_MS) % 2 == 0
        }
    }
}

/// Render a single source line with the cursor overlay. Splits the
/// line into "before cursor" / "cursor cell" / "after cursor" spans;
/// the cursor cell shows the underlying char (or a space for end-of-line)
/// painted with reversed video. `body_style` is the brightness the rest
/// of the body is using on this frame — must match so the cursor line
/// doesn't flash brightness as the cursor blinks.
fn render_cursor_line(
    line: &str,
    cursor_col: usize,
    mode: Mode,
    body_style: Style,
    theme: &Theme,
) -> Line<'static> {
    let chars: Vec<char> = line.chars().collect();
    let cursor_col = cursor_col.min(chars.len());
    let before: String = chars[..cursor_col].iter().collect();
    let cursor_char: String = if cursor_col < chars.len() {
        chars[cursor_col].to_string()
    } else {
        " ".to_string()
    };
    let after: String = if cursor_col < chars.len() {
        chars[cursor_col + 1..].iter().collect()
    } else {
        String::new()
    };
    let cursor_style = match mode {
        Mode::Normal => Style::default()
            .fg(theme.foreground_on(theme.text_focused.fg.unwrap_or(Color::Cyan)))
            .bg(theme.text_focused.fg.unwrap_or(Color::Cyan))
            .add_modifier(Modifier::BOLD),
        Mode::Insert => Style::default()
            .fg(theme.foreground_on(theme.text_selected.fg.unwrap_or(Color::Yellow)))
            .bg(theme.text_selected.fg.unwrap_or(Color::Yellow))
            .add_modifier(Modifier::BOLD),
    };
    Line::from(vec![
        Span::styled(before, body_style),
        Span::styled(cursor_char, cursor_style),
        Span::styled(after, body_style),
    ])
}

/// Content-pane footer hint, selected by current mode + content focus.
/// Insert mode always shows the escape hint; Normal mode shows the
/// view-mode hint only when the content sub-pane has focus (the list
/// pane has its own footer when focused there).
fn content_footer_hint(mode: Mode, content_focused: bool) -> &'static str {
    match mode {
        Mode::Insert => "  ESC exit  ·  ^V paste  ·  ^U del-line  ·  ^Z undo  ·  ^⇧Z redo",
        Mode::Normal if content_focused => {
            "  VIEW mode  ·  i switch to EDIT  ·  ↑/↓ scroll  ·  ← navigate notes"
        }
        Mode::Normal => "",
    }
}

/// Word-aware wrap. Splits `text` into rows that fit `first_w` (first
/// row) and `cont_w` (continuation rows) cells. Breaks at spaces when
/// one exists at or before the row boundary; falls back to a hard
/// mid-word break when a single word exceeds the row width. Trailing
/// space at a wrap point is consumed (not echoed) so two consecutive
/// rows don't both end with whitespace artifacts.
///
/// Returns at least one row even for empty input. The output carries
/// no indent prefix — the caller applies its own hanging-indent in
/// rendering.
fn word_wrap(text: &str, first_w: usize, cont_w: usize) -> Vec<WrapRow> {
    if first_w == 0 || text.is_empty() {
        return vec![WrapRow::single(text)];
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut start = 0;
    let mut first = true;
    while start < chars.len() {
        let w = if first { first_w } else { cont_w.max(1) };
        let remaining = chars.len() - start;
        if remaining <= w {
            out.push(WrapRow {
                text: chars[start..].iter().collect(),
                source_col_start: start,
                source_col_end: chars.len(),
            });
            break;
        }
        let upper = start + w;
        // Prefer breaking on whitespace; hard-cut mid-word only when
        // the window holds no space at all.
        let (end_excl, next_start) = if chars.get(upper) == Some(&' ') {
            (upper, upper + 1)
        } else {
            let break_at = chars[start..upper]
                .iter()
                .rposition(|c| *c == ' ')
                .map(|i| start + i);
            match break_at {
                Some(i) if i > start => (i, i + 1),
                _ => (upper, upper),
            }
        };
        out.push(WrapRow {
            text: chars[start..end_excl].iter().collect(),
            source_col_start: start,
            source_col_end: end_excl,
        });
        start = next_start;
        first = false;
    }
    if out.is_empty() {
        out.push(WrapRow {
            text: String::new(),
            source_col_start: 0,
            source_col_end: 0,
        });
    }
    out
}

/// One wrapped visual row + its character-range within the source line.
/// The source-col range lets the content renderer map cursor positions
/// onto visual rows when auto-wrap reflows long lines.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WrapRow {
    text: String,
    source_col_start: usize,
    /// Exclusive end. May skip a trailing space when the wrap broke
    /// on whitespace, so `source_col_end` of row N may differ from
    /// `source_col_start` of row N+1.
    source_col_end: usize,
}

impl WrapRow {
    /// Single-row wrap covering `text` from column 0 — used by
    /// `word_wrap`'s "trivial input" early returns.
    fn single(text: &str) -> Self {
        Self {
            text: text.to_string(),
            source_col_start: 0,
            source_col_end: text.chars().count(),
        }
    }
}

/// List-pane wrap helper. Word-wraps a title to at most `max_lines`
/// rows, ellipsizing the final row with `…` when more text remains.
/// First row uses `first_w` cells; continuation rows use `cont_w`
/// (typically smaller to account for the hanging-indent prefix).
fn wrap_title_lines(text: &str, first_w: usize, cont_w: usize, max_lines: usize) -> Vec<String> {
    if max_lines == 0 || first_w == 0 {
        return vec![text.to_string()];
    }
    let mut rows = word_wrap(text, first_w, cont_w);
    if rows.len() <= max_lines {
        return rows.into_iter().map(|r| r.text).collect();
    }
    // More text than max_lines can show — keep the first (max_lines-1)
    // rows verbatim, then re-wrap the remaining text into a single
    // row trimmed-and-ellipsized to `cont_w` cells.
    let head: Vec<String> = rows.drain(..max_lines - 1).map(|r| r.text).collect();
    let tail_start = rows.first().map(|r| r.source_col_start).unwrap_or(0);
    let chars: Vec<char> = text.chars().collect();
    let tail: String = chars[tail_start..].iter().collect();
    let last_w = cont_w.max(1);
    let mut tail_row = String::new();
    let tail_chars: Vec<char> = tail.chars().collect();
    let take = last_w.saturating_sub(1).min(tail_chars.len());
    tail_row.extend(tail_chars[..take].iter());
    if tail_chars.len() > take {
        tail_row.push('…');
    }
    let mut out = head;
    out.push(tail_row);
    out
}

/// Cells a tree row's depth indent + marker take ahead of its
/// label, on top of the list's own caret prefix.
fn tree_row_lead_w(row: &TreeRow) -> usize {
    row.depth * 2 + 2
}

/// Label as shown in the list — collapsed groups carry a count of the
/// notes hidden inside them.
fn tree_row_text(row: &TreeRow) -> String {
    if row.has_children && !row.expanded {
        format!("{} ({})", row.label, row.descendant_notes)
    } else {
        row.label.clone()
    }
}

fn truncate_for_meta(s: &str, max: usize) -> String {
    crate::text::truncate(s, max)
}

/// Run the store's three-tier root resolver and translate its result
/// into a `(root, optional_toast)` pair for the widget. Toast text is
/// the user-facing summary of any fallback that occurred; `None` means
/// the configured (or default) path worked first try.
fn resolve_root_or_emergency(
    configured: Option<&str>,
    instance: &str,
) -> (std::path::PathBuf, Option<String>) {
    match store::resolve_root(configured) {
        Ok((root, store::Resolution::Configured)) => (root, None),
        Ok((root, store::Resolution::FellBackToDefault { rejected })) => {
            tracing::warn!(
                instance = %instance,
                rejected = %rejected.display(),
                using = %root.display(),
                "notes: configured dir unwritable; using per-profile notes dir"
            );
            (
                root.clone(),
                Some(format!(
                    "Notes dir {} unwritable — using {}",
                    rejected.display(),
                    root.display()
                )),
            )
        }
        Ok((root, store::Resolution::FellBackToLegacy { rejected })) => {
            tracing::warn!(
                instance = %instance,
                rejected = ?rejected,
                using = %root.display(),
                "notes: configured + per-profile dirs unwritable; using shared legacy ~/.docket/notes"
            );
            (
                root.clone(),
                Some(format!("Notes dir fallback — using {}", root.display())),
            )
        }
        Err(err) => {
            // All three candidates failed — extremely unusual (home
            // dir unwritable). Use the legacy path as a dead anchor
            // so per-note saves error individually with a clear
            // message, rather than refusing to mount the widget.
            tracing::error!(error = %err, "notes: no writable root; saves will fail");
            let dead = crate::config::config_dir()
                .map(|p| p.join("notes"))
                .unwrap_or_else(|_| std::path::PathBuf::from("./docket-notes"));
            (
                dead,
                Some("Notes storage unavailable — saves will fail".to_string()),
            )
        }
    }
}

/// Parse a `<!-- docket:email-ref:<account>|<id> -->` comment line —
/// used by older extracted notes — into `(account, id)`.
/// Deliberately duplicated rather than imported from the email module
/// so Notes recognizes the marker syntax without needing
/// `widget-email` compiled in.
fn parse_email_ref_line(line: &str) -> Option<(String, String)> {
    let rest = line
        .trim()
        .strip_prefix("<!-- docket:email-ref:")?
        .strip_suffix("-->")?
        .trim();
    let (account, id) = rest.split_once('|')?;
    Some((account.to_string(), id.to_string()))
}

pub fn build(ctx: &WidgetCtx) -> Box<dyn Widget> {
    let cfg: NotesConfig = serde_json::from_value(ctx.config.clone()).unwrap_or_default();
    Box::new(NotesWidget::with_config(
        ctx.instance.clone(),
        cfg,
        ctx.theme.clone(),
    ))
}

#[cfg(test)]
mod tests;
