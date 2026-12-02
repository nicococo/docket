// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 ntrospect0
// Copyright (C) 2026 nicococo

//! Feeds widget — topic-grouped multi-source RSS reader.
//!
//! One widget kind, many instances. Each instance picks a built-in
//! sources from `[[feeds.feeds]]` config entries. Each source belongs
//! to a category; the topic row filters the merged stream, and the
//! source row narrows it to a single feed.
//!
//! Framework note: this widget lives entirely under
//! `src/widgets/feeds/`. The only central edit is the
//! `WidgetDescriptor` entry in `widgets/registry.rs` and the feature
//! gate.

pub mod provider;
pub mod templates;

use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result};
use async_trait::async_trait;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use ratatui::{
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph, Wrap},
    Frame,
};
use serde::Deserialize;

use crate::cache::ScopedCache;
use crate::theme::Theme;
use crate::ui::status::{live_value, TimedFeedback};
use crate::ui::{apply_title_row, MetadataEmphasis};

use super::{AppContext, EventResult, Widget, WidgetCtx};

use provider::{dedup_by_url, FeedArticle, FeedDefinition, FeedsRssProvider, FetchOutcome};

pub const KIND: &str = "feeds";

/// Loaded from `~/.config/docket/feeds.toml` (or
/// `feeds@<instance>.toml`).
///
/// The catalogue lives directly inside this file as `[[feeds]]`
/// blocks — no separate "source preset" indirection. Built-in
/// starter catalogues (WSJ, MarketWatch) live under
/// `src/widgets/feeds/templates/` and seed a brand-new instance
/// that has no `[[feeds]]` blocks yet, but at runtime the
/// per-instance TOML is the sole source of truth.
#[derive(Debug, Clone, Deserialize)]
pub struct FeedsConfig {
    /// Title-bar / dashboard label. When unset (or empty), falls back to
    /// the instance name (or "Feeds" for the default `main`
    /// instance).
    #[serde(default)]
    pub display_name: Option<String>,

    #[serde(default = "default_poll_interval")]
    pub poll_interval_secs: u64,

    /// Preferred `Shift+<letter>` shortcut keys. The app's first-fit
    /// dispatcher walks this list and claims the first letter not
    /// already taken by another widget. Empty list opts out of the
    /// shortcut dispatcher entirely (widget still reachable via Tab
    /// and mouse).
    #[serde(default)]
    pub shortcuts: Vec<char>,

    /// Per-instance command aliases. The kind-level commands
    /// (`:feeds <terms>`, `:feeds-refresh`) are
    /// always available; entries here add additional aliases so
    /// instances can be addressed by their source name (e.g.
    /// `commands = ["wsj"]` adds `:wsj <terms>` and `:wsj-refresh`).
    #[serde(default)]
    pub commands: Vec<String>,

    /// One entry per source. Sources with the same category form a
    /// topic and are fetched into a merged stream.
    #[serde(default)]
    pub feeds: Vec<FeedSpec>,

    /// Topic names selected for display. Missing means show every topic.
    #[serde(default)]
    pub enabled_topics: Option<Vec<String>>,
    /// Compatibility with earlier configs that stored hidden topics.
    #[serde(default)]
    pub disabled_topics: Vec<String>,
}

/// One source in `[[feeds.feeds]]`. The legacy `category` field and
/// topic-as-source-name shape are accepted when loading existing configs.
#[derive(Debug, Clone, Deserialize)]
pub struct FeedSpec {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    pub url: String,
}

fn feed_definition(spec: &FeedSpec) -> FeedDefinition {
    let legacy = spec.name.is_none();
    let name = spec
        .name
        .as_deref()
        .or_else(|| spec.topic.as_deref())
        .unwrap_or_default();
    let topic = if legacy {
        spec.category
            .as_deref()
            .filter(|topic| !topic.trim().is_empty())
            .unwrap_or("Other")
    } else {
        spec.topic
            .as_deref()
            .filter(|topic| !topic.trim().is_empty())
            .unwrap_or("Other")
    };
    FeedDefinition {
        topic: name.to_string(),
        category: topic.to_string(),
        url: spec.url.clone(),
    }
}

fn default_poll_interval() -> u64 {
    900
}

impl Default for FeedsConfig {
    fn default() -> Self {
        Self {
            display_name: None,
            poll_interval_secs: default_poll_interval(),
            shortcuts: Vec::new(),
            commands: Vec::new(),
            feeds: Vec::new(),
            enabled_topics: None,
            disabled_topics: Vec::new(),
        }
    }
}

/// Decoded shape of a `:<word>` command for this widget. The
/// dispatcher accepts both the kind-level `feeds*` triple and any
/// per-instance alias declared in `FeedsConfig.commands`
/// (`<alias>`, `<alias>-summary`, `<alias>-refresh`).
#[derive(Debug, Clone, Copy)]
enum CommandAction {
    /// `:<root> <terms>` — keyword search; bare `:<root>` clears.
    Search,
    /// `:<root>-refresh` — force a refresh.
    Refresh,
}

/// Free-text search built by `:feeds <terms>`. Articles match if any
/// term appears (case-insensitive substring) in the title, topic, or
/// summary; results are ranked by total occurrence count so the most
/// densely-matching headline floats to the top.
///
/// Tokenization is aggressive: any non-alphanumeric character is
/// treated as a separator, so `:feeds climate, change; AI/tech` and
/// `:feeds climate change AI tech` produce the same four terms. Apostrophes
/// and other punctuation inside a token are *also* split — a small wart
/// for words like "don't" but in exchange the user never has to think
/// about how to delimit their query.
#[derive(Debug, Clone)]
struct SearchFilter {
    /// Original cleaned query — used for the search-tab label.
    query: String,
    /// Lowercased tokens to match against article text.
    terms: Vec<String>,
}

impl SearchFilter {
    fn new(raw: &str) -> Option<Self> {
        let terms: Vec<String> = raw
            .split(|c: char| !c.is_alphanumeric())
            .filter(|t| !t.is_empty())
            .map(|t| t.to_lowercase())
            .collect();
        if terms.is_empty() {
            return None;
        }
        // Reconstruct a tidy display query by space-joining the tokens —
        // this also normalizes weird separators in the tab label.
        Some(Self {
            query: terms.join(" "),
            terms,
        })
    }

    /// Total case-insensitive substring matches across title, topic,
    /// and (if present) summary. Used both as the "include?" predicate
    /// (>0 means include) and as the sort key (higher wins).
    fn hit_count(&self, article: &FeedArticle, category: &str) -> usize {
        let title = article.title.to_lowercase();
        let topic = article.topic.to_lowercase();
        let category = category.to_lowercase();
        let summary = article
            .summary
            .as_deref()
            .map(str::to_lowercase)
            .unwrap_or_default();
        let mut total = 0usize;
        for term in &self.terms {
            total += count_substring(&title, term);
            total += count_substring(&topic, term);
            total += count_substring(&category, term);
            total += count_substring(&summary, term);
        }
        total
    }
}

fn count_substring(haystack: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    let mut count = 0usize;
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        count += 1;
        start += pos + needle.len();
    }
    count
}

#[derive(Default)]
struct FeedsState {
    /// `Arc<FeedArticle>` so the per-render `Vec::clone()` is O(N)
    /// atomic increments instead of O(N) deep FeedArticle copies. With
    /// 50–200 items × multiple Strings each, the prior pattern cloned
    /// hundreds of Strings per dashboard redraw.
    articles: Vec<Arc<FeedArticle>>,
    /// Index into the *filtered* article list (after the active topic
    /// tab is applied). Cleared on tab change.
    selected: usize,
    /// First-visible row in the list panel. Auto-adjusted on render.
    list_scroll: usize,
    /// Currently active topic selector. "All" => no topic filter; a
    /// topic label => only show articles tagged with that label.
    active_tab: String,
    /// Active feed source inside the selected topic. "All sources"
    /// keeps the topic's merged stream.
    active_source: String,
    /// True when the user has expanded the selected article. Shows
    /// the article details panel.
    expanded: bool,
    /// True once the user has explicitly toggled expand on or off
    /// (via key or click). When false the render path uses
    /// ViewTier::Full as the auto-on signal so a zoomed pane opens
    /// the article panel without requiring a manual keypress.
    expand_user_set: bool,
    /// First-visible row of the expanded panel's content. PgUp/PgDn
    /// adjust this so long summaries can be read fully without
    /// resizing the widget. Reset to 0 on every article change.
    expanded_scroll: u16,
    /// Total rendered rows of the expanded panel's content, captured
    /// at render time. Used by PgDn to clamp scrolling so it doesn't
    /// run past the end of the body.
    expanded_content_height: u16,
    /// Hit-test rectangles captured at render time so `handle_mouse`
    /// can route clicks / scrolls to the right sub-panel without
    /// recomputing the layout. `None` when the widget hasn't rendered
    /// yet (very first frame); mouse events safely no-op.
    list_rect: Option<Rect>,
    expanded_rect: Option<Rect>,
    /// Per-article `(article_idx, abs_y_first, abs_y_last_inclusive)`
    /// captured at render time. Lets click-on-list map back to the
    /// article index when each article spans 1–3 rows (titles wrap).
    list_rows: Vec<(usize, u16, u16)>,
    /// Per-tab `(label, abs_x_start, abs_x_end_exclusive, abs_y)`
    /// captured at render time so left-click on the tab strip can
    /// route to the corresponding topic filter.
    tab_rects: Vec<(String, u16, u16, u16)>,
    source_rects: Vec<(String, u16, u16, u16)>,
    /// Active `:feeds <terms>` filter, if any. When set, an extra
    /// `🔎 <query>` tab is appended to the tab bar and articles whose
    /// title/topic/summary contain at least one term surface there,
    /// ranked by hit count. Cleared by `x` or `:feeds` with no args.
    search: Option<SearchFilter>,
    /// True between a refresh kick-off and the corresponding
    /// articles update landing in `articles`.
    fetching: bool,
    poll: crate::polling::PollTracker,
    /// Transient status feedback.
    status: Option<TimedFeedback<String>>,
    /// Display-state dirty bit drained by `take_dirty`. Set true by
    /// every async-task / tick-time mutation site so the main loop's
    /// dirty-flag gate triggers a redraw.
    dirty: bool,
}

const ALL_SOURCE_LABEL: &str = "All sources";
/// Prefix for the dynamic search tab built by `:feeds <terms>`. Matches
/// the news widget's `🔎 <query>` convention so users transferring
/// muscle memory between the two read the same icon as "search".
const SEARCH_TAB_PREFIX: &str = "🔎 ";

fn selector_window(
    labels: &[String],
    active: usize,
    width: u16,
    label_padding: usize,
    separator_width: usize,
) -> (usize, usize, bool, bool) {
    let available = usize::from(width);
    let full_width = labels
        .iter()
        .map(|label| label.chars().count() + label_padding)
        .sum::<usize>()
        .saturating_add(labels.len().saturating_sub(1) * separator_width);
    if full_width <= available {
        return (0, labels.len(), false, false);
    }

    let start = active.min(labels.len().saturating_sub(1));
    let left_hidden = start > 0;
    let mut used = if left_hidden { 2 } else { 0 };
    let mut end = start;
    for index in start..labels.len() {
        let label_width = labels[index].chars().count() + label_padding;
        let separator = usize::from(index > start) * separator_width;
        let right_marker = usize::from(index + 1 < labels.len()) * 2;
        if index > start && used + separator + label_width + right_marker > available {
            break;
        }
        used += separator + label_width;
        end = index + 1;
    }
    let right_hidden = end < labels.len();
    (
        start,
        end.max(start + 1).min(labels.len()),
        left_hidden,
        right_hidden,
    )
}
/// Maximum number of rows a single article's title is allowed to
/// occupy in the list view. Longer titles get truncated with `…` on
/// the third line. Anything beyond 3 rows would push too few
/// articles into view.
const MAX_TITLE_LINES: usize = 3;

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct SessionState {
    active_tab: String,
    active_source: String,
    selected: usize,
    list_scroll: usize,
    expanded: bool,
    expand_user_set: bool,
    expanded_scroll: u16,
    search: String,
}

pub struct FeedsWidget {
    id: String,
    instance: String,
    display_name_cache: String,
    config: FeedsConfig,
    state: Arc<Mutex<FeedsState>>,
    /// Active feeds — exactly the per-instance `[[feeds]]` blocks.
    /// When the config arrived empty, this is seeded from the WSJ
    /// starter template at construction time (with a warning) so a
    /// fresh install still paints headlines.
    feeds: Vec<FeedDefinition>,
    cache: ScopedCache,
    app_theme: Arc<Theme>,
    theme: Theme,
    shortcut: Option<char>,
    shortcut_prefs: Vec<char>,
    /// Atomic gate over the per-tick status-TTL drain. Set on every
    /// `set_status` call; cleared from `update()` once the slot is
    /// drained. Lets idle ticks skip the state lock. See the same
    /// field on `StocksWidget`.
    feedback_pending: AtomicBool,
}

impl FeedsWidget {
    pub fn with_config(
        instance: String,
        config: FeedsConfig,
        app_theme: Arc<Theme>,
        cache: ScopedCache,
    ) -> Self {
        let theme = (*app_theme).clone();
        let shortcut_prefs = config.shortcuts.clone();
        let id = if instance == "main" {
            KIND.to_string()
        } else {
            format!("{KIND}@{instance}")
        };
        // Explicit `display_name` wins; otherwise we
        // try the instance name, then fall back to "Feeds".
        let display_name_cache = config
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if instance == "main" || instance == "ai" {
                    "Feeds".to_string()
                } else {
                    // Title-case the instance ("wsj" → "Wsj") so the
                    // dashboard label looks deliberate even when the
                    // user didn't set `display_name = "…"`. Users
                    // who care about exact casing override via
                    // `display_name`.
                    title_case_ascii(&instance)
                }
            });

        // Resolve the active catalogue. Per-instance `[[feeds]]`
        // blocks are the source of truth; when none are configured,
        // seed from the WSJ starter template so a brand-new install
        // still has something to render — but emit a warning so the
        // user knows their TOML is empty.
        let feeds: Vec<FeedDefinition> = if config.feeds.is_empty() {
            tracing::warn!(
                instance = %instance,
                "feeds: no [[feeds]] blocks configured, seeding from the WSJ starter template — \
                 add `[[feeds]]` entries to your TOML to customize"
            );
            match templates::by_id("wsj") {
                Some(t) => t
                    .feeds
                    .into_iter()
                    .filter(|f| f.default)
                    .map(|f| FeedDefinition {
                        topic: f.name,
                        category: f.topic,
                        url: f.url,
                    })
                    .collect(),
                None => Vec::new(),
            }
        } else {
            config.feeds.iter().map(feed_definition).collect()
        };
        let poll_interval = Duration::from_secs(config.poll_interval_secs.max(60));

        // Seed articles from the on-disk cache so the first render
        // paints content immediately while the next fetch happens.
        let initial_topic = feeds
            .iter()
            .find(|feed| {
                config.enabled_topics.as_ref().is_none_or(|topics| {
                    topics
                        .iter()
                        .any(|topic| topic.eq_ignore_ascii_case(&feed.category))
                }) && !config
                    .disabled_topics
                    .iter()
                    .any(|topic| topic.eq_ignore_ascii_case(&feed.category))
            })
            .map(|feed| feed.category.clone())
            .unwrap_or_default();
        let mut initial_state = FeedsState {
            active_tab: initial_topic,
            active_source: ALL_SOURCE_LABEL.to_string(),
            poll: crate::polling::PollTracker::new(poll_interval),
            ..Default::default()
        };
        if let Some(entry) = cache.load::<Vec<FeedArticle>>(CACHE_KEY_ARTICLES) {
            initial_state.poll.seed_from_cache_age(entry.age());
            initial_state.articles = entry.value.into_iter().map(Arc::new).collect();
        }
        initial_state
            .poll
            .apply_jitter(&format!("{KIND}@{instance}"));

        Self {
            id,
            instance,
            display_name_cache,
            config,
            state: Arc::new(Mutex::new(initial_state)),
            feeds,
            cache,
            app_theme,
            theme,
            shortcut: None,
            shortcut_prefs,
            feedback_pending: AtomicBool::new(false),
        }
    }

    fn mark_dirty(&self) {
        self.state
            .lock()
            .expect("feeds state poisoned")
            .poll
            .mark_dirty();
    }

    fn article_category<'a>(&'a self, article: &'a FeedArticle) -> &'a str {
        if !article.category.is_empty() {
            return &article.category;
        }
        self.feeds
            .iter()
            .find(|feed| feed.topic.eq_ignore_ascii_case(&article.topic))
            .map(|feed| feed.category.as_str())
            .unwrap_or(&article.topic)
    }

    fn active_feeds(&self) -> Vec<FeedDefinition> {
        self.feeds
            .iter()
            .filter(|feed| self.topic_enabled(&feed.category))
            .cloned()
            .collect()
    }

    fn topic_enabled(&self, topic: &str) -> bool {
        (self
            .config
            .enabled_topics
            .as_ref()
            .is_none_or(|enabled_topics| {
                enabled_topics
                    .iter()
                    .any(|enabled| enabled.eq_ignore_ascii_case(topic))
            }))
            && !self
                .config
                .disabled_topics
                .iter()
                .any(|disabled| disabled.eq_ignore_ascii_case(topic))
    }

    fn is_due(&self) -> bool {
        let st = self.state.lock().expect("feeds state poisoned");
        if st.fetching {
            return false;
        }
        st.poll.is_due()
    }

    fn spawn_refresh(&self) {
        let feeds = self.active_feeds();
        if feeds.is_empty() {
            return;
        }
        {
            let mut st = self.state.lock().expect("feeds state poisoned");
            st.fetching = true;
            st.poll.mark_attempted();
            st.dirty = true;
        }
        let state = self.state.clone();
        let cache = self.cache.clone();
        tokio::spawn(async move {
            let provider = FeedsRssProvider::new(feeds);
            let outcome = provider.fetch().await;

            let mut st = state.lock().expect("feeds state poisoned");
            let articles = merge_with_stale_topics(outcome, &st.articles);

            if !articles.is_empty() {
                if let Err(err) = cache.store(CACHE_KEY_ARTICLES, &articles) {
                    tracing::warn!(error = %err, "feeds: articles cache store failed");
                }
                // Clamp selection so the new list doesn't leave the
                // cursor pointing past the end.
                let max = articles.len().saturating_sub(1);
                st.selected = st.selected.min(max);
                st.articles = articles.into_iter().map(Arc::new).collect();
            }
            st.fetching = false;
            st.dirty = true;
        });
    }

    /// Filter `articles` by the active topic or dynamic search tab. Returns indices
    /// into the unfiltered list so selection math stays anchored to
    /// the canonical article identity. The search tab additionally
    /// sorts results by hit count (descending) so the most densely-
    /// matching headlines appear first.
    fn filtered_indices(&self) -> Vec<usize> {
        let st = self.state.lock().expect("feeds state poisoned");
        if let Some(search) = st.search.as_ref() {
            if st.active_tab.starts_with(SEARCH_TAB_PREFIX) {
                let mut scored: Vec<(usize, usize)> = st
                    .articles
                    .iter()
                    .enumerate()
                    .filter_map(|(i, a)| {
                        let category = self.article_category(a);
                        if !self.topic_enabled(category) {
                            return None;
                        }
                        let source_matches = st.active_source == ALL_SOURCE_LABEL
                            || a.topic.eq_ignore_ascii_case(&st.active_source);
                        if !source_matches {
                            return None;
                        }
                        let n = search.hit_count(a, category);
                        if n > 0 {
                            Some((i, n))
                        } else {
                            None
                        }
                    })
                    .collect();
                // Sort by hit count desc; stable tie-break preserves
                // the provider's published-time ordering.
                scored.sort_by(|a, b| b.1.cmp(&a.1));
                return scored.into_iter().map(|(i, _)| i).collect();
            }
        }
        st.articles
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                let category = self.article_category(a);
                category.eq_ignore_ascii_case(&st.active_tab)
                    && (st.active_source == ALL_SOURCE_LABEL
                        || a.topic.eq_ignore_ascii_case(&st.active_source))
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn selected_article(&self) -> Option<Arc<FeedArticle>> {
        let filtered = self.filtered_indices();
        let idx = self.state.lock().expect("feeds state poisoned").selected;
        let real = filtered.get(idx).copied()?;
        self.state
            .lock()
            .expect("feeds state poisoned")
            .articles
            .get(real)
            .cloned()
    }

    fn move_selection(&self, delta: isize) {
        let total = self.filtered_indices().len();
        if total == 0 {
            return;
        }
        let mut st = self.state.lock().expect("feeds state poisoned");
        let new = (st.selected as isize + delta).clamp(0, total as isize - 1);
        if new as usize != st.selected {
            // Article change → reset the expanded-panel scroll so
            // the new article's content starts from the top.
            st.expanded_scroll = 0;
        }
        st.selected = new as usize;
    }

    fn cycle_tab(&self, forward: bool) {
        let tabs = self.tab_labels();
        if tabs.is_empty() {
            return;
        }
        let mut st = self.state.lock().expect("feeds state poisoned");
        let cur = tabs.iter().position(|t| t == &st.active_tab).unwrap_or(0);
        let n = tabs.len();
        let next = if forward {
            (cur + 1) % n
        } else {
            (cur + n - 1) % n
        };
        st.active_tab = tabs[next].clone();
        st.active_source = ALL_SOURCE_LABEL.to_string();
        st.selected = 0;
        st.list_scroll = 0;
        st.expanded_scroll = 0;
    }

    /// One tab per activated topic, plus a dynamic `🔎 <query>` tab when a
    /// `:feeds <terms>` search is active.
    fn tab_labels(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for f in &self.feeds {
            if !self.topic_enabled(&f.category)
                || out
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&f.category))
            {
                continue;
            }
            out.push(f.category.to_string());
        }
        if let Some(search) = self
            .state
            .lock()
            .expect("feeds state poisoned")
            .search
            .as_ref()
        {
            out.push(format!("{SEARCH_TAB_PREFIX}{}", search.query));
        }
        out
    }

    fn source_labels(&self) -> Vec<String> {
        let active_topic = self
            .state
            .lock()
            .expect("feeds state poisoned")
            .active_tab
            .clone();
        let mut out = vec![ALL_SOURCE_LABEL.to_string()];
        for feed in &self.feeds {
            if !self.topic_enabled(&feed.category)
                || (!active_topic.starts_with(SEARCH_TAB_PREFIX)
                    && !feed.category.eq_ignore_ascii_case(&active_topic))
                || out
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&feed.topic))
            {
                continue;
            }
            out.push(feed.topic.clone());
        }
        out
    }

    fn cycle_source(&self, forward: bool) {
        let sources = self.source_labels();
        if sources.is_empty() {
            return;
        }
        let mut st = self.state.lock().expect("feeds state poisoned");
        let cur = sources
            .iter()
            .position(|source| source == &st.active_source)
            .unwrap_or(0);
        let next = if forward {
            (cur + 1) % sources.len()
        } else {
            (cur + sources.len() - 1) % sources.len()
        };
        st.active_source = sources[next].clone();
        st.selected = 0;
        st.list_scroll = 0;
        st.expanded_scroll = 0;
    }

    fn select_topic(&self, index: usize) {
        let topics: Vec<String> = self
            .tab_labels()
            .into_iter()
            .filter(|label| !label.starts_with(SEARCH_TAB_PREFIX))
            .collect();
        let Some(topic) = topics.get(index) else {
            return;
        };
        let mut state = self.state.lock().expect("feeds state poisoned");
        state.active_tab = topic.clone();
        state.active_source = ALL_SOURCE_LABEL.to_string();
        state.selected = 0;
        state.list_scroll = 0;
        state.expanded_scroll = 0;
    }

    /// `:feeds <terms>` — install or replace the active search filter,
    /// append the search tab, and jump to it so the user sees results
    /// immediately. Empty / whitespace-only / punctuation-only input
    /// degrades to `clear_search` so a typo in the terminal can't get
    /// the widget stuck on an empty match set.
    fn set_search(&mut self, raw: &str) {
        let Some(filter) = SearchFilter::new(raw) else {
            self.clear_search();
            return;
        };
        let tab_label = format!("{SEARCH_TAB_PREFIX}{}", filter.query);
        let mut st = self.state.lock().expect("feeds state poisoned");
        st.search = Some(filter);
        st.active_tab = tab_label;
        st.active_source = ALL_SOURCE_LABEL.to_string();
        st.selected = 0;
        st.list_scroll = 0;
        st.expanded = false;
        st.expand_user_set = false;
        st.expanded_scroll = 0;
        st.dirty = true;
    }

    /// `x` or bare `:feeds` — drop any active search filter and snap
    /// back to the first available topic. No-op when no search was active.
    fn clear_search(&mut self) {
        let first_topic = self
            .tab_labels()
            .into_iter()
            .find(|label| !label.starts_with(SEARCH_TAB_PREFIX))
            .unwrap_or_default();
        let mut st = self.state.lock().expect("feeds state poisoned");
        if st.search.take().is_some() {
            st.active_tab = first_topic;
            st.active_source = ALL_SOURCE_LABEL.to_string();
            st.selected = 0;
            st.list_scroll = 0;
            st.expanded = false;
            st.expand_user_set = false;
            st.expanded_scroll = 0;
            st.dirty = true;
        }
    }

    /// Recognize `cmd` against this instance's command surface:
    /// the kind-level `feeds` and `feeds-refresh` plus aliases configured in
    /// `commands = [...]` (so an instance with `commands = ["wsj"]`
    /// also answers to `:wsj` and `:wsj-refresh`).
    /// Returns `None` for commands this widget doesn't claim, which
    /// lets the dispatcher try the next widget.
    fn match_command(&self, cmd: &str) -> Option<CommandAction> {
        // Kind-level baseline — every feeds instance answers to these.
        match cmd {
            "feeds" => return Some(CommandAction::Search),
            "feeds-refresh" => return Some(CommandAction::Refresh),
            _ => {}
        }
        // Per-instance aliases. Empty trims and case-insensitive
        // matches so a stray space or capitalization in the TOML
        // doesn't silently break the alias.
        for alias in &self.config.commands {
            let alias = alias.trim();
            if alias.is_empty() {
                continue;
            }
            if cmd.eq_ignore_ascii_case(alias) {
                return Some(CommandAction::Search);
            }
            // `{alias}-refresh`. We build the
            // expected strings rather than splitting `cmd` on '-' so
            // aliases that themselves contain '-' (e.g. "mw-pro")
            // still match correctly.
            if cmd.len() == alias.len() + "-refresh".len()
                && cmd[..alias.len()].eq_ignore_ascii_case(alias)
                && cmd[alias.len()..].eq_ignore_ascii_case("-refresh")
            {
                return Some(CommandAction::Refresh);
            }
        }
        None
    }

    fn live_status(&self) -> Option<String> {
        let mut st = self.state.lock().expect("feeds state poisoned");
        live_value(&mut st.status).cloned()
    }

    fn toggle_expanded(&self) {
        let mut st = self.state.lock().expect("feeds state poisoned");
        st.expand_user_set = true;
        st.expanded = !st.expanded;
    }

    fn jump_to_external(&self) {
        if let Some(article) = self.selected_article() {
            if let Err(err) = open::that(&article.url) {
                tracing::warn!(error = %err, url = %article.url, "feeds: failed to open URL");
            }
        }
    }

    // ─── render helpers ───────────────────────────────────────────

    fn render_tabs(&self, frame: &mut Frame, area: Rect) {
        let active = self
            .state
            .lock()
            .expect("feeds state poisoned")
            .active_tab
            .clone();
        let tabs = self.tab_labels();
        let active_index = tabs.iter().position(|label| label == &active).unwrap_or(0);
        let (start, end, left_hidden, right_hidden) =
            selector_window(&tabs, active_index, area.width, 0, 1);
        let mut spans: Vec<Span> = Vec::with_capacity(tabs.len() * 2);
        let mut hits: Vec<(String, u16, u16, u16)> = Vec::with_capacity(tabs.len());
        // Keep the compact topic labels mouse-selectable.
        let mut x = area.x;
        if left_hidden {
            spans.push(Span::styled("‹ ", self.theme.text_dim));
            x = x.saturating_add(2);
        }
        for (i, label) in tabs.iter().enumerate().take(end).skip(start) {
            if i > start {
                spans.push(Span::raw("|"));
                x = x.saturating_add(1);
            }
            let width = label.chars().count() as u16;
            let style = if label == &active {
                self.theme.text_selected
            } else {
                self.theme.text_dim
            };
            spans.push(Span::styled(label.as_str(), style));
            hits.push((label.clone(), x, x.saturating_add(width), area.y));
            x = x.saturating_add(width);
        }
        if right_hidden {
            spans.push(Span::styled(" ›", self.theme.text_dim));
        }
        self.state.lock().expect("feeds state poisoned").tab_rects = hits;
        frame.render_widget(
            Paragraph::new(Line::from(spans)).alignment(Alignment::Left),
            area,
        );
    }

    fn render_source_tabs(&self, frame: &mut Frame, area: Rect) {
        let active = self
            .state
            .lock()
            .expect("feeds state poisoned")
            .active_source
            .clone();
        let sources = self.source_labels();
        let active_index = sources
            .iter()
            .position(|source| source == &active)
            .unwrap_or(0);
        let (start, end, left_hidden, right_hidden) =
            selector_window(&sources, active_index, area.width, 0, 1);
        let mut spans: Vec<Span> = Vec::with_capacity(sources.len() * 2);
        let mut hits = Vec::with_capacity(sources.len());
        let mut x = area.x;
        if left_hidden {
            spans.push(Span::styled("‹ ", self.theme.text_dim));
            x = x.saturating_add(2);
        }
        for (i, label) in sources.iter().enumerate().take(end).skip(start) {
            if i > start {
                spans.push(Span::raw("|"));
                x = x.saturating_add(1);
            }
            let display_label = if label == ALL_SOURCE_LABEL {
                "all"
            } else {
                label.as_str()
            };
            let width = display_label.chars().count() as u16;
            let style = if label == &active {
                self.theme.text_selected
            } else {
                self.theme.text_dim
            };
            spans.push(Span::styled(display_label, style));
            hits.push((label.clone(), x, x.saturating_add(width), area.y));
            x = x.saturating_add(width);
        }
        if right_hidden {
            spans.push(Span::styled(" ›", self.theme.text_dim));
        }
        self.state
            .lock()
            .expect("feeds state poisoned")
            .source_rects = hits;
        frame.render_widget(
            Paragraph::new(Line::from(spans)).alignment(Alignment::Left),
            area,
        );
    }

    fn render_list(&self, frame: &mut Frame, area: Rect) {
        let filtered = self.filtered_indices();
        let (selected, scroll) = {
            let st = self.state.lock().expect("feeds state poisoned");
            (st.selected, st.list_scroll)
        };
        let articles = self
            .state
            .lock()
            .expect("feeds state poisoned")
            .articles
            .clone();

        if filtered.is_empty() {
            let fetching = self.state.lock().expect("feeds state poisoned").fetching;
            let msg = if fetching {
                format!("Fetching {} headlines…", self.display_name_cache)
            } else {
                "No articles. Press `r` to refresh.".to_string()
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(msg, self.theme.text_dim)))
                    .wrap(Wrap { trim: false }),
                area,
            );
            return;
        }

        let row_budget = area.height as usize;
        if row_budget == 0 {
            return;
        }

        // Pre-compute how many rows each article occupies at the
        // current width. Used for variable-height scrolling so the
        // selected article is fully visible regardless of how many
        // lines its title wraps to.
        let prefix_widths: Vec<usize> = filtered
            .iter()
            .map(|&i| {
                articles
                    .get(i)
                    .map(|a| article_prefix_width(self.article_category(a)))
                    .unwrap_or(0)
            })
            .collect();
        // `LIST_RIGHT_BUFFER = 1` leaves a one-column gutter between
        // the title text and the right border so headlines don't
        // touch the panel edge. Subtracting it from the wrap width
        // is enough; the cell remains empty on its own.
        const LIST_RIGHT_BUFFER: usize = 1;
        let row_counts: Vec<usize> = filtered
            .iter()
            .enumerate()
            .map(|(idx, &real_i)| {
                let Some(a) = articles.get(real_i) else {
                    return 1;
                };
                let prefix_w = prefix_widths[idx];
                let avail = (area.width as usize).saturating_sub(prefix_w + LIST_RIGHT_BUFFER);
                wrap_title(&a.title, avail.max(1), MAX_TITLE_LINES)
                    .len()
                    .max(1)
            })
            .collect();

        // Adjust scroll to keep `selected` fully visible. Scroll up
        // when the selection moves above the viewport; scroll down
        // when the cumulative rows of [scroll..=selected] exceed the
        // visible row budget.
        let mut new_scroll = scroll.min(filtered.len().saturating_sub(1));
        if selected < new_scroll {
            new_scroll = selected;
        }
        // Walk forward from the candidate `new_scroll` and grow it
        // until the selected article fits inside `row_budget`.
        loop {
            let mut used = 0usize;
            let mut fits_selected = false;
            for i in new_scroll..=selected {
                let need = row_counts.get(i).copied().unwrap_or(1);
                if used + need > row_budget {
                    break;
                }
                used += need;
                if i == selected {
                    fits_selected = true;
                }
            }
            if fits_selected || new_scroll >= selected {
                break;
            }
            new_scroll += 1;
        }
        self.state.lock().expect("feeds state poisoned").list_scroll = new_scroll;

        // Render with the dynamic per-article row budget. We track
        // (article_idx, abs_y_start, abs_y_last) ranges so mouse
        // clicks on a multi-line headline still map back to the
        // right article.
        let mut lines: Vec<Line> = Vec::with_capacity(row_budget);
        let mut rows_used = 0u16;
        let mut hit_ranges: Vec<(usize, u16, u16)> = Vec::new();
        for (i, &real_i) in filtered.iter().enumerate().skip(new_scroll) {
            let Some(article) = articles.get(real_i) else {
                continue;
            };
            let needed = row_counts.get(i).copied().unwrap_or(1) as u16;
            if rows_used + needed > row_budget as u16 {
                break;
            }
            let is_sel = i == selected;
            let marker = if is_sel { "▶ " } else { "  " };
            let category = self.article_category(article);
            let topic_tag = format!("[{category}]");
            let line_style = if is_sel {
                self.theme.text_focused
            } else {
                self.theme.text_plain
            };
            let prefix_w = prefix_widths[i];
            let avail = (area.width as usize)
                .saturating_sub(prefix_w + LIST_RIGHT_BUFFER)
                .max(1);
            let chunks = wrap_title(&article.title, avail, MAX_TITLE_LINES);
            let y_start = area.y + rows_used;
            let y_end = y_start + needed.saturating_sub(1);
            hit_ranges.push((i, y_start, y_end));
            for (line_idx, chunk) in chunks.iter().enumerate() {
                if line_idx == 0 {
                    lines.push(Line::from(vec![
                        Span::styled(marker.to_string(), line_style),
                        Span::styled(topic_tag.clone(), self.theme.text_dim),
                        Span::raw(" "),
                        Span::styled(chunk.clone(), line_style),
                    ]));
                } else {
                    // Hanging indent of 4 spaces — pushes wrapped
                    // lines visibly to the right of the topic label
                    // anchor so it's obvious they're a continuation
                    // of the headline above, not a separate row.
                    lines.push(Line::from(vec![
                        Span::raw("    "),
                        Span::styled(chunk.clone(), line_style),
                    ]));
                }
            }
            rows_used += needed;
        }
        // Store the hit-test data for handle_mouse.
        {
            let mut st = self.state.lock().expect("feeds state poisoned");
            st.list_rect = Some(area);
            st.list_rows = hit_ranges;
        }
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
    }

    /// Narrow + tall stacked layout: list-on-top, horizontal-line
    /// separator, article-details-on-bottom. Targets sidebar-style
    /// widget placements where a side-by-side split would crush both
    /// panels.
    ///
    fn render_expanded_vertical(&self, frame: &mut Frame, area: Rect) {
        const MIN_LIST_ROWS: u16 = 8;
        const SEP_ROWS: u16 = 3; // blank · horizontal line · blank
        const DETAILS_PREFERRED: u16 = 22;
        const DETAILS_MIN: u16 = 6;

        let total = area.height;
        if total < MIN_LIST_ROWS + SEP_ROWS + DETAILS_MIN {
            // Truly too small — degrade to list-only so the user can
            // still scroll headlines. Mouse-collapse via `e` puts
            // them back in flat-list mode anyway.
            self.render_list(frame, area);
            self.state
                .lock()
                .expect("feeds state poisoned")
                .expanded_rect = None;
            return;
        }

        let details_h = (total - SEP_ROWS - MIN_LIST_ROWS).min(DETAILS_PREFERRED);
        let list_h = total - SEP_ROWS - details_h;

        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(list_h),
                Constraint::Length(SEP_ROWS),
                Constraint::Length(details_h),
            ])
            .split(area);

        self.render_list(frame, rows[0]);
        self.render_horizontal_separator(frame, rows[1]);
        self.render_expanded(frame, rows[2]);
        self.state
            .lock()
            .expect("feeds state poisoned")
            .expanded_rect = Some(rows[2]);
    }

    /// Three-row separator: blank · `─` line · blank. The line uses
    /// the dim style so it sits between the list and the details
    /// panel as a quiet visual divider rather than competing for
    /// attention.
    fn render_horizontal_separator(&self, frame: &mut Frame, area: Rect) {
        if area.height < 3 || area.width == 0 {
            return;
        }
        let line_y = area.y + 1;
        let line_rect = Rect {
            x: area.x,
            y: line_y,
            width: area.width,
            height: 1,
        };
        let bar: String = "─".repeat(area.width as usize);
        frame.render_widget(
            Paragraph::new(Span::styled(bar, self.theme.text_dim)),
            line_rect,
        );
        // Top + bottom rows of `area` are intentionally left blank.
    }

    /// Paint the right-aligned timestamp column next to the article
    /// list (collapsed-mode only). Walks the `list_rows` hit-test
    /// cache that `render_list` populated and writes a relative-age
    /// label at each article's first y-row, dimmed so the headline
    /// stays the visual anchor.
    fn render_timestamps(&self, frame: &mut Frame, area: Rect) {
        let (rows, articles) = {
            let st = self.state.lock().expect("feeds state poisoned");
            (st.list_rows.clone(), st.articles.clone())
        };
        if rows.is_empty() {
            return;
        }
        let now = chrono::Utc::now();
        for (idx, y_start, _) in &rows {
            // Skip rows whose y is outside `area` (defensive — the
            // list and timestamp columns share the same vertical
            // extent, so this should always hit).
            if *y_start < area.y || *y_start >= area.y + area.height {
                continue;
            }
            let Some(article) = articles.get(*idx) else {
                continue;
            };
            let label = format_relative_time(article.published, now);
            let cell = Rect {
                x: area.x,
                y: *y_start,
                width: area.width,
                height: 1,
            };
            frame.render_widget(
                Paragraph::new(Span::styled(label, self.theme.text_dim))
                    .alignment(Alignment::Right),
                cell,
            );
        }
    }

    fn render_expanded(&self, frame: &mut Frame, area: Rect) {
        let Some(article) = self.selected_article() else {
            return;
        };
        // Reserve a 1-cell right margin so the article text does not run flush against
        // the widget's right border. Matches the list-side
        // LIST_RIGHT_BUFFER convention so both panels look balanced.
        let area = Rect {
            width: area.width.saturating_sub(1),
            ..area
        };
        // Body: title + byline + summary state. Composed as a
        // Vec<Line>, then we slice off the top `expanded_scroll`
        // lines so PgUp/PgDn can scroll long summaries.
        let mut lines: Vec<Line> = Vec::new();
        lines.push(Line::from(Span::styled(
            article.title.clone(),
            self.theme.text_brilliant,
        )));
        if !article.authors.is_empty() {
            lines.push(Line::from(Span::styled(
                format!("by {}", article.authors.join(", ")),
                self.theme.text_dim,
            )));
        }
        lines.push(Line::from(Span::styled(
            format!(
                "{} · {} · {}",
                article.source,
                self.article_category(&article),
                article.published.format("%b %d, %Y %H:%M UTC")
            ),
            self.theme.text_dim,
        )));
        lines.push(Line::from(""));
        if let Some(summary) = article.summary.as_ref() {
            lines.push(Line::from(Span::styled(
                summary.clone(),
                self.theme.text_plain,
            )));
        }

        // Estimate how many *rendered* rows the lines will take at
        // this width so we can clamp scroll and decide whether to
        // paint the "more below" arrow. The ratatui Paragraph word-
        // wraps each Line; we approximate by ceil-dividing each
        // line's char count by the available width. Good enough for
        // the indicator + clamp; off-by-one is harmless.
        let body_w = area.width.max(1) as usize;
        let body_h = area.height;
        let estimated_rows: u16 = lines
            .iter()
            .map(|l| {
                let chars: usize = l.spans.iter().map(|s| s.content.chars().count()).sum();
                ((chars + body_w - 1) / body_w).max(1) as u16
            })
            .sum();
        let max_scroll = estimated_rows.saturating_sub(body_h);
        let scroll = {
            let mut st = self.state.lock().expect("feeds state poisoned");
            // Clamp + persist back so PgDn at the end is a no-op.
            st.expanded_scroll = st.expanded_scroll.min(max_scroll);
            st.expanded_content_height = estimated_rows;
            st.expanded_scroll
        };

        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .scroll((scroll, 0)),
            area,
        );

        // "More below" cue: a small `↓` glyph in the bottom-right of
        // the body when content extends past the visible area.
        if scroll < max_scroll && body_h > 0 && area.width > 0 {
            let glyph_area = Rect {
                x: area.x + area.width - 1,
                y: area.y + body_h - 1,
                width: 1,
                height: 1,
            };
            frame.render_widget(
                Paragraph::new(Span::styled("↓", self.theme.text_selected)),
                glyph_area,
            );
        }
    }
}

const CACHE_KEY_ARTICLES: &str = "articles";
/// Merge a fetch round's fresh articles with the previous in-memory list,
/// carrying forward stale articles for any topic whose feed failed this
/// round rather than dropping them. Without this, a single transient
/// failure (Reddit's RSS endpoint rate-limits aggressively, e.g. HTTP 429,
/// even at typical poll intervals) would wipe that topic's articles from
/// both live state and the on-disk cache on the very next otherwise-
/// successful refresh, since the old code replaced the whole list
/// unconditionally whenever *any* feed in the instance still returned data.
fn merge_with_stale_topics(
    outcome: FetchOutcome,
    previous: &[Arc<FeedArticle>],
) -> Vec<FeedArticle> {
    let mut articles = outcome.articles;
    if !outcome.failed_topics.is_empty() {
        let stale = previous
            .iter()
            .filter(|a| outcome.failed_topics.contains(&a.topic))
            .map(|a| (**a).clone());
        articles.extend(stale);
        dedup_by_url(&mut articles);
        articles.sort_by_key(|a| std::cmp::Reverse(a.published));
    }
    articles
}

/// Compact relative-age label, delegating to the shared
/// [`crate::format::relative_time_label`].
fn format_relative_time(
    when: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    crate::format::relative_time_label(when, now)
}

/// Split the body row's total width into `(list_w, summary_w)`.
///
/// Constraints:
/// - List gets up to 60% of total width.
/// - Summary always retains ≥ `MIN_SUMMARY_W` columns.
/// - When the total width is too narrow to satisfy both, returns
///   `(total, 0)` so the caller can collapse back to a list-only
///   layout rather than showing a useless 1-column summary panel.
fn split_list_summary_widths(total_w: u16) -> (u16, u16) {
    const MIN_SUMMARY_W: u16 = 45;
    const MIN_LIST_W: u16 = 20;
    if total_w < MIN_SUMMARY_W + MIN_LIST_W {
        return (total_w, 0);
    }
    let sixty_pct = ((total_w as u32 * 60 + 50) / 100) as u16;
    let cap_to_keep_summary = total_w - MIN_SUMMARY_W;
    let list_w = sixty_pct.min(cap_to_keep_summary).max(MIN_LIST_W);
    let summary_w = total_w - list_w;
    (list_w, summary_w)
}

/// Column count consumed by the article's row prefix (marker + topic
/// tag + trailing space). Used both to size the title's available
/// width on line 1 and to set the hanging indent on lines 2/3.
fn article_prefix_width(topic: &str) -> usize {
    // marker (2) + "[" + topic + "]" + " "
    2 + 1 + topic.chars().count() + 1 + 1
}

/// Word-wrap an article headline. Delegates to the shared
/// [`crate::text::wrap`] with `preserve_paragraphs = false` since
/// titles are always single-line input.
fn wrap_title(text: &str, width: usize, max_lines: usize) -> Vec<String> {
    crate::text::wrap(text, width, max_lines, false)
}

/// Title-case the first ASCII letter of an instance name so the
/// dashboard label looks deliberate when the user didn't set
/// `display_name = "…"` (e.g., instance `"wsj"` → `"Wsj"`,
/// `"marketwatch"` → `"Marketwatch"`). For exact casing the user
/// should set `display_name` explicitly.
fn title_case_ascii(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_ascii_uppercase().to_string() + chars.as_str(),
        None => String::new(),
    }
}

#[async_trait]
impl Widget for FeedsWidget {
    fn session_state(&self) -> serde_json::Value {
        let st = self.state.lock().expect("feeds state poisoned");
        serde_json::to_value(SessionState {
            active_tab: st.active_tab.clone(),
            active_source: st.active_source.clone(),
            selected: st.selected,
            list_scroll: st.list_scroll,
            expanded: st.expanded,
            expand_user_set: st.expand_user_set,
            expanded_scroll: st.expanded_scroll,
            search: st
                .search
                .as_ref()
                .map(|search| search.query.clone())
                .unwrap_or_default(),
        })
        .expect("session state is serializable")
    }

    fn restore_session(&mut self, value: serde_json::Value) {
        let Ok(saved) = serde_json::from_value::<SessionState>(value) else {
            return;
        };
        {
            let mut st = self.state.lock().expect("feeds state poisoned");
            st.search = SearchFilter::new(&saved.search);
        }
        let tabs = self.tab_labels();
        if !tabs.contains(&saved.active_tab) {
            return;
        }
        self.state.lock().expect("feeds state poisoned").active_tab = saved.active_tab.clone();
        let sources = self.source_labels();
        let mut st = self.state.lock().expect("feeds state poisoned");
        st.active_tab = saved.active_tab;
        st.active_source = saved.active_source;
        st.selected = saved.selected;
        st.list_scroll = saved.list_scroll;
        st.expanded = saved.expanded;
        st.expand_user_set = saved.expand_user_set;
        st.expanded_scroll = saved.expanded_scroll;
        if !sources.contains(&st.active_source) {
            st.active_source = ALL_SOURCE_LABEL.to_string();
        }
        drop(st);
        let count = self.filtered_indices().len();
        let mut st = self.state.lock().expect("feeds state poisoned");
        st.selected = st.selected.min(count.saturating_sub(1));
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
        if self.is_due() {
            self.spawn_refresh();
        }
        // Atomic-gated status drain — skips the state lock on idle
        // ticks. See the same pattern on stocks / forex / calendar.
        if self.feedback_pending.load(Ordering::Relaxed) {
            let mut st = self.state.lock().expect("feeds state poisoned");
            if crate::ui::status::drain_if_expired(&mut st.status) {
                st.dirty = true;
            }
            if st.status.is_none() {
                self.feedback_pending.store(false, Ordering::Relaxed);
            }
        }
        Ok(())
    }

    fn take_dirty(&mut self) -> bool {
        let mut st = self.state.lock().expect("feeds state poisoned");
        std::mem::replace(&mut st.dirty, false)
    }

    fn render(&self, frame: &mut Frame, area: Rect, focused: bool) {
        let metadata = Some(format!("{} feeds", self.feeds.len()));
        let block = apply_title_row(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(self.theme.border_style(focused)),
            focused,
            &self.display_name_cache,
            metadata.as_deref(),
            MetadataEmphasis::Default,
            self.shortcut,
            &self.theme,
            area.width,
        );
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        let footer_h: u16 = if inner.height >= 2 { 1 } else { 0 };
        let body = Rect {
            x: inner.x,
            y: inner.y,
            width: inner.width,
            height: inner.height - footer_h,
        };

        // Topic row, source row, breathing space, then merged articles.
        let tab_h: u16 = 1;
        let source_h: u16 = 1;
        let gap_h: u16 = 1;
        if body.height < tab_h + source_h + gap_h + 1 {
            return;
        }
        let body_rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(tab_h),
                Constraint::Length(source_h),
                Constraint::Length(gap_h),
                Constraint::Min(1),
            ])
            .split(body);
        self.render_tabs(frame, body_rows[0]);
        self.render_source_tabs(frame, body_rows[1]);
        // body_rows[2] is intentionally left blank.

        let tier = crate::widgets::ViewTier::from_rect(area);
        let (expanded_stored, expand_user_set) = {
            let st = self.state.lock().expect("feeds state poisoned");
            (st.expanded, st.expand_user_set)
        };
        // Effective expanded: honour an explicit user toggle, otherwise
        // auto-on at Full tier (zoomed / dashboard-filling pane).
        let expanded = if expand_user_set {
            expanded_stored
        } else {
            tier == crate::widgets::ViewTier::Full
        };
        // Layout switch: when the widget cell is narrow (width <
        // NARROW_VS_WIDE_THRESHOLD), the horizontal list|details
        // split crowds both columns, so we vertically stack
        // list-on-top / details-on-bottom instead. The threshold
        // matches the smallest width where a 45-col summary + a
        // 40-col list still both feel comfortable.
        const NARROW_VS_WIDE_THRESHOLD: u16 = 80;
        let content = body_rows[3];
        let prefer_vertical = content.width < NARROW_VS_WIDE_THRESHOLD;
        if expanded && content.height >= 8 && prefer_vertical {
            self.render_expanded_vertical(frame, content);
        } else if expanded && content.height >= 8 {
            // Two-column split with a 1-cell visual gap between the
            // list and the article-details panel so titles in the
            // list don't visually run into the image / summary on
            // the right. The list grows up to 60% of the body width
            // but yields whatever's needed to keep the expanded
            // summary at ≥45 columns. On very narrow panels
            // (< ~50 cols) we collapse back to list-only.
            let usable = content.width.saturating_sub(1); // reserve 1 col for the gap
            let (list_w, summary_w) = split_list_summary_widths(usable);
            if summary_w == 0 {
                self.render_list(frame, content);
            } else {
                let cols = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([
                        Constraint::Length(list_w),
                        Constraint::Length(1),
                        Constraint::Length(summary_w),
                    ])
                    .split(content);
                self.render_list(frame, cols[0]);
                // cols[1] is the gap — intentionally left blank.
                self.render_expanded(frame, cols[2]);
                // Cache the expanded-pane rect for mouse hit-tests.
                self.state
                    .lock()
                    .expect("feeds state poisoned")
                    .expanded_rect = Some(cols[2]);
            }
        } else {
            // Not expanded: carve off a small right-aligned column
            // for relative-time stamps next to each article. When
            // the user expands an article, we want the maximum width
            // for headlines + the details panel, so the timestamp
            // column only appears in collapsed mode.
            const TS_W: u16 = 7;
            const TS_GAP: u16 = 1;
            // Right buffer keeps the timestamp text from touching
            // the widget's right border (matches the same 1-cell
            // right margin we apply to the list and details panes).
            const TS_RIGHT_BUFFER: u16 = 1;
            let total = content.width;
            if total >= TS_W + TS_GAP + TS_RIGHT_BUFFER + 12 {
                let cols = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([
                        Constraint::Min(12),
                        Constraint::Length(TS_GAP),
                        Constraint::Length(TS_W),
                        Constraint::Length(TS_RIGHT_BUFFER),
                    ])
                    .split(content);
                self.render_list(frame, cols[0]);
                self.render_timestamps(frame, cols[2]);
                // cols[3] is the right buffer — intentionally blank.
            } else {
                // Too narrow for a separate column — just render
                // the list and skip the timestamps. Headlines stay
                // legible.
                self.render_list(frame, content);
            }
            self.state
                .lock()
                .expect("feeds state poisoned")
                .expanded_rect = None;
        }

        // Footer
        if footer_h > 0 {
            let footer = Rect {
                x: inner.x,
                y: inner.y + inner.height - 1,
                width: inner.width,
                height: 1,
            };
            let (text, style) = match self.live_status() {
                Some(msg) => (msg, self.theme.text_selected),
                None => {
                    // Only show "[/] scroll" when the article is
                    // actually expanded — the keys aren't bound in
                    // collapsed mode, so advertising them just
                    // clutters the footer.
                    let scroll_hint = if expanded { "[/] scroll · " } else { "" };
                    (
                        format!("↑/↓ select · ←/→ source · t topic · ⏎ expand · {scroll_hint}o open · r refresh"),
                        self.theme.text_dim,
                    )
                }
            };
            frame.render_widget(
                Paragraph::new(Span::styled(text, style)).alignment(Alignment::Right),
                footer,
            );
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> EventResult {
        if key.modifiers != KeyModifiers::NONE && key.modifiers != KeyModifiers::SHIFT {
            return EventResult::Ignored;
        }
        // Leave uppercase letters to the focus-jump dispatcher.
        if let KeyCode::Char(c) = key.code {
            if c.is_ascii_uppercase() {
                return EventResult::Ignored;
            }
        }

        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.move_selection(-1);
                EventResult::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.move_selection(1);
                EventResult::Handled
            }
            KeyCode::Left => {
                self.cycle_source(false);
                EventResult::Handled
            }
            KeyCode::Right => {
                self.cycle_source(true);
                EventResult::Handled
            }
            KeyCode::Char('t') => {
                self.cycle_tab(true);
                EventResult::Handled
            }
            KeyCode::Char('1'..='9') => {
                if let KeyCode::Char(digit) = key.code {
                    self.select_topic(digit as usize - '1' as usize);
                }
                EventResult::Handled
            }
            KeyCode::Char('0') => {
                self.select_topic(9);
                EventResult::Handled
            }
            // `e` is the primary expand toggle; Space is the
            // Convention: Enter is the in-place primary action
            // (expand), `o` opens externally. `e` and Space are
            // back-compat aliases for users who reach for them
            // reflexively.
            KeyCode::Enter | KeyCode::Char('e') | KeyCode::Char(' ') => {
                self.toggle_expanded();
                EventResult::Handled
            }
            KeyCode::Char('o') => {
                self.jump_to_external();
                EventResult::Handled
            }
            // Refresh the feeds.
            KeyCode::Char('r') => {
                self.mark_dirty();
                EventResult::Handled
            }
            // `x` drops any active :feeds <terms> search filter and
            // snaps back to the All tab. No-op when no search is
            // active so a stray `x` press isn't disruptive.
            KeyCode::Char('x') => {
                self.clear_search();
                EventResult::Handled
            }
            // PgUp / PgDn / [ / ] scroll the article-details panel
            // when it overflows the visible body. j/k still navigate
            // articles — using a separate key avoids stealing the
            // primary navigation gesture inside expanded mode. The
            // bracket aliases are easier to reach without leaving
            // the home row.
            KeyCode::PageDown | KeyCode::Char(']') => {
                let mut st = self.state.lock().expect("feeds state poisoned");
                if st.expanded_rect.is_some() {
                    let step = 5u16;
                    let max = st.expanded_content_height.saturating_sub(1);
                    st.expanded_scroll = (st.expanded_scroll.saturating_add(step)).min(max);
                }
                EventResult::Handled
            }
            KeyCode::PageUp | KeyCode::Char('[') => {
                let mut st = self.state.lock().expect("feeds state poisoned");
                if st.expanded_rect.is_some() {
                    st.expanded_scroll = st.expanded_scroll.saturating_sub(5);
                }
                EventResult::Handled
            }
            _ => EventResult::Ignored,
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent, _area: Rect) -> EventResult {
        use crossterm::event::{MouseButton, MouseEventKind};
        // Snapshot hit-test rects (release the lock before doing
        // anything that re-locks state).
        let (list_rect, expanded_rect, list_rows, tab_rects, source_rects) = {
            let st = self.state.lock().expect("feeds state poisoned");
            (
                st.list_rect,
                st.expanded_rect,
                st.list_rows.clone(),
                st.tab_rects.clone(),
                st.source_rects.clone(),
            )
        };
        let col = mouse.column;
        let row = mouse.row;
        let over_list = list_rect
            .map(|r| col >= r.x && col < r.x + r.width && row >= r.y && row < r.y + r.height)
            .unwrap_or(false);
        let over_expanded = expanded_rect
            .map(|r| col >= r.x && col < r.x + r.width && row >= r.y && row < r.y + r.height)
            .unwrap_or(false);

        match mouse.kind {
            // Scroll wheel: route by cursor position. Over the list,
            // wheel = navigate articles. Over the expanded panel,
            // wheel = scroll the body. Anywhere else: ignore.
            MouseEventKind::ScrollUp => {
                if over_expanded {
                    let mut st = self.state.lock().expect("feeds state poisoned");
                    st.expanded_scroll = st.expanded_scroll.saturating_sub(3);
                    EventResult::Handled
                } else if over_list {
                    self.move_selection(-1);
                    EventResult::Handled
                } else {
                    EventResult::Ignored
                }
            }
            MouseEventKind::ScrollDown => {
                if over_expanded {
                    let mut st = self.state.lock().expect("feeds state poisoned");
                    let max = st.expanded_content_height.saturating_sub(1);
                    st.expanded_scroll = st.expanded_scroll.saturating_add(3).min(max);
                    EventResult::Handled
                } else if over_list {
                    self.move_selection(1);
                    EventResult::Handled
                } else {
                    EventResult::Ignored
                }
            }
            // Left click: route to whichever hit-tested region the
            // cursor lands in. Tab strip → switch topic filter;
            // list row → select that article (multi-line wrapped
            // titles all map back to the right index via list_rows);
            // Other areas are ignored.
            MouseEventKind::Down(MouseButton::Left) => {
                // Tab strip first — its row sits above the list, so
                // an explicit hit-test on it avoids any ambiguity.
                if let Some((label, _, _, _)) = tab_rects
                    .iter()
                    .find(|(_, x0, x1, y)| row == *y && col >= *x0 && col < *x1)
                {
                    let label = label.clone();
                    let mut st = self.state.lock().expect("feeds state poisoned");
                    if st.active_tab != label {
                        st.active_tab = label;
                        st.active_source = ALL_SOURCE_LABEL.to_string();
                        st.selected = 0;
                        st.list_scroll = 0;
                        st.expanded_scroll = 0;
                    }
                    return EventResult::Handled;
                }
                if let Some((label, _, _, _)) = source_rects
                    .iter()
                    .find(|(_, x0, x1, y)| row == *y && col >= *x0 && col < *x1)
                {
                    let label = label.clone();
                    let mut st = self.state.lock().expect("feeds state poisoned");
                    if st.active_source != label {
                        st.active_source = label;
                        st.selected = 0;
                        st.list_scroll = 0;
                        st.expanded_scroll = 0;
                    }
                    return EventResult::Handled;
                }
                if !over_list {
                    return EventResult::Ignored;
                }
                if let Some((idx, _, _)) = list_rows
                    .iter()
                    .find(|(_, y0, y1)| row >= *y0 && row <= *y1)
                {
                    let new_idx = *idx;
                    let mut st = self.state.lock().expect("feeds state poisoned");
                    if new_idx == st.selected {
                        // Second click on the already-selected article
                        // toggles its expanded state — mirrors the `e`
                        // / Enter / Space key behavior so a pointer-
                        // only user can collapse / expand without
                        // reaching for the keyboard.
                        st.expand_user_set = true;
                        st.expanded = !st.expanded;
                    } else {
                        st.selected = new_idx;
                        // Different article → reset the expanded-
                        // panel scroll so a long previous summary
                        // doesn't strand the new article off-screen.
                        // We deliberately keep `expanded` as-is so a
                        // user navigating through articles in
                        // expanded mode stays in expanded mode.
                        st.expanded_scroll = 0;
                    }
                    EventResult::Handled
                } else {
                    EventResult::Ignored
                }
            }
            _ => EventResult::Ignored,
        }
    }

    fn handle_command(&mut self, cmd: &str, args: &[&str]) -> Result<bool> {
        let Some(action) = self.match_command(cmd) else {
            return Ok(false);
        };
        match action {
            CommandAction::Search => {
                // `:<root> <terms>` → keyword search; bare `:<root>` → clear
                // any active search filter (mirrors `:news` semantics).
                // Explicit refresh stays on `:<root>-refresh` so users
                // haven't lost that capability.
                let query = args.join(" ");
                let trimmed = query.trim();
                if trimmed.is_empty() {
                    self.clear_search();
                } else {
                    self.set_search(trimmed);
                }
                Ok(true)
            }
            CommandAction::Refresh => {
                self.mark_dirty();
                Ok(true)
            }
        }
    }

    fn config(&self) -> serde_json::Value {
        serde_json::json!({
            "display_name": self.display_name_cache,
            "feed_count": self.config.feeds.len(),
            "poll_interval_secs": self.config.poll_interval_secs,
        })
    }

    fn apply_config(&mut self, config: serde_json::Value) -> Result<()> {
        let new_config: FeedsConfig =
            serde_json::from_value(config).context("invalid feeds config")?;
        let app_theme = self.app_theme.clone();
        let cache = self.cache.clone();
        let replaced = Self::with_config(self.instance.clone(), new_config, app_theme, cache);
        self.config = replaced.config;
        self.feeds = replaced.feeds;
        self.theme = replaced.theme;
        self.display_name_cache = replaced.display_name_cache;
        self.shortcut_prefs = replaced.shortcut_prefs;
        let visible_tabs = self.tab_labels();
        let visible_sources = self.source_labels();
        {
            let mut state = self.state.lock().expect("feeds state poisoned");
            if !visible_tabs.contains(&state.active_tab) {
                state.active_tab = visible_tabs.first().cloned().unwrap_or_default();
                state.active_source = ALL_SOURCE_LABEL.to_string();
                state.selected = 0;
                state.list_scroll = 0;
                state.expanded_scroll = 0;
            } else if !visible_sources.contains(&state.active_source) {
                state.active_source = ALL_SOURCE_LABEL.to_string();
                state.selected = 0;
                state.list_scroll = 0;
                state.expanded_scroll = 0;
            }
        }
        // Reset poll interval to the new config's value.
        {
            let mut st = self.state.lock().expect("feeds state poisoned");
            st.poll
                .set_interval(Duration::from_secs(self.config.poll_interval_secs.max(60)));
        }
        self.mark_dirty();
        Ok(())
    }

    fn set_theme(&mut self, theme: Arc<Theme>) {
        self.app_theme = theme.clone();
        self.theme = (*theme).clone();
        self.mark_dirty();
    }

    fn keybindings(&self) -> Vec<(&'static str, &'static str)> {
        vec![
            ("↑ / ↓ / j / k", "select article"),
            ("t", "switch topic"),
            ("← / →", "switch feed source"),
            ("1–9, 0", "jump to topic 1–10"),
            ("Enter / e / Space", "expand / collapse selected article"),
            ("PgUp / PgDn / [ / ]", "scroll the expanded article details"),
            ("click article", "select that article"),
            ("click topic/source", "select a topic or feed source"),
            ("scroll over list", "navigate selection up / down"),
            ("scroll over details", "scroll article body up / down"),
            ("o", "open article in browser"),
            ("r", "force refresh"),
            ("x", "clear :feeds <terms> search filter"),
            (
                ":feeds <terms>",
                "filter articles by keyword (ranked by hits, commas/semicolons ignored)",
            ),
        ]
    }

    fn poll_snapshot(&self) -> Option<crate::polling::PollSnapshot> {
        Some(
            self.state
                .lock()
                .expect("feeds state poisoned")
                .poll
                .snapshot(),
        )
    }

    fn shortcut_preferences(&self) -> &[char] {
        &self.shortcut_prefs
    }

    fn set_shortcut(&mut self, shortcut: Option<char>) {
        self.shortcut = shortcut;
    }
}

pub fn build(ctx: &WidgetCtx) -> Box<dyn Widget> {
    let cfg: FeedsConfig = serde_json::from_value(ctx.config.clone()).unwrap_or_default();
    Box::new(FeedsWidget::with_config(
        ctx.instance.clone(),
        cfg,
        ctx.theme.clone(),
        ctx.cache.clone(),
    ))
}

#[cfg(test)]
mod tests;
