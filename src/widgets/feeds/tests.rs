// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 ntrospect0
// Copyright (C) 2026 nicococo

//! Unit tests for the feeds widget. Split out of `mod.rs` per the repo standard.

use super::*;

fn article(topic: &str, url: &str, minutes_ago: i64) -> FeedArticle {
    FeedArticle {
        title: url.to_string(),
        url: url.to_string(),
        topic: topic.to_string(),
        category: topic.to_string(),
        source: "src".to_string(),
        published: chrono::Utc::now() - chrono::Duration::minutes(minutes_ago),
        summary: None,
        authors: vec![],
    }
}

/// A topic whose feed failed this round must keep its previous articles
/// instead of vanishing, while a topic that succeeded gets fully replaced
/// by the fresh fetch.
#[test]
fn merge_with_stale_topics_keeps_previous_articles_for_failed_topics() {
    let previous: Vec<Arc<FeedArticle>> = vec![
        Arc::new(article("Reddit", "https://reddit/old", 60)),
        Arc::new(article("WSJ", "https://wsj/old", 60)),
    ];
    let outcome = FetchOutcome {
        articles: vec![article("WSJ", "https://wsj/new", 1)],
        failed_topics: ["Reddit".to_string()].into_iter().collect(),
    };

    let merged = merge_with_stale_topics(outcome, &previous);

    assert!(
        merged.iter().any(|a| a.url == "https://reddit/old"),
        "stale Reddit article should be carried forward, not dropped"
    );
    assert!(merged.iter().any(|a| a.url == "https://wsj/new"));
    assert!(
        !merged.iter().any(|a| a.url == "https://wsj/old"),
        "successfully-refreshed topic should not keep its stale article"
    );
}

/// When every feed succeeds, no stale articles are pulled in.
#[test]
fn merge_with_stale_topics_is_a_noop_when_nothing_failed() {
    let previous: Vec<Arc<FeedArticle>> = vec![Arc::new(article("WSJ", "https://wsj/old", 60))];
    let outcome = FetchOutcome {
        articles: vec![article("WSJ", "https://wsj/new", 1)],
        failed_topics: Default::default(),
    };

    let merged = merge_with_stale_topics(outcome, &previous);

    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].url, "https://wsj/new");
}

#[test]
fn split_widths_gives_list_60pct_when_room_for_summary() {
    // 200 cols → list = 120 (60%), summary = 80.
    let (l, s) = split_list_summary_widths(200);
    assert_eq!(l, 120);
    assert_eq!(s, 80);
}

#[test]
fn split_widths_caps_list_to_preserve_summary_min() {
    // 90 cols, 60% = 54 → would leave 36 for summary which is
    // < 45 minimum. List must shrink to 90-45 = 45.
    let (l, s) = split_list_summary_widths(90);
    assert_eq!(l, 45);
    assert_eq!(s, 45);
}

#[test]
fn split_widths_collapses_when_total_too_narrow() {
    // 50 cols can't satisfy 45-col summary + 20-col list min.
    let (l, s) = split_list_summary_widths(50);
    assert_eq!(s, 0, "summary collapsed");
    assert_eq!(l, 50, "list takes everything");
}

#[test]
fn wrap_title_returns_single_line_when_fits() {
    let out = wrap_title("hello world", 20, 3);
    assert_eq!(out, vec!["hello world"]);
}

#[test]
fn wrap_title_wraps_on_word_boundary() {
    let out = wrap_title("the quick brown fox jumps", 10, 3);
    for line in &out {
        assert!(line.chars().count() <= 10, "line over budget: {line:?}");
    }
    // Words shouldn't be split mid-word.
    assert!(out
        .iter()
        .all(|l| !l.contains(" the ") || l.starts_with("the ")));
}

#[test]
fn wrap_title_caps_at_max_lines_with_ellipsis() {
    let out = wrap_title(
        "one two three four five six seven eight nine ten eleven",
        8,
        3,
    );
    assert_eq!(out.len(), 3);
    assert!(out[2].ends_with('…'), "last line should end with …");
}

#[test]
fn wrap_title_handles_very_long_word() {
    // A word longer than width gets mid-broken.
    let out = wrap_title("verylongunbreakableword", 5, 2);
    assert_eq!(out[0].chars().count(), 5);
}

#[test]
fn format_relative_time_buckets_cover_the_common_ranges() {
    use chrono::Duration as ChronoDuration;
    let now = chrono::Utc::now();
    assert_eq!(format_relative_time(now, now), "now");
    assert_eq!(
        format_relative_time(now - ChronoDuration::seconds(30), now),
        "now"
    );
    assert_eq!(
        format_relative_time(now - ChronoDuration::minutes(5), now),
        "5m"
    );
    assert_eq!(
        format_relative_time(now - ChronoDuration::minutes(59), now),
        "59m"
    );
    assert_eq!(
        format_relative_time(now - ChronoDuration::hours(3), now),
        "3h"
    );
    assert_eq!(
        format_relative_time(now - ChronoDuration::hours(23), now),
        "23h"
    );
    assert_eq!(
        format_relative_time(now - ChronoDuration::days(2), now),
        "2d"
    );
    assert_eq!(
        format_relative_time(now - ChronoDuration::days(6), now),
        "6d"
    );
    assert_eq!(
        format_relative_time(now - ChronoDuration::days(14), now),
        "2w"
    );
}

#[test]
fn format_relative_time_falls_back_to_month_day_after_a_few_weeks() {
    use chrono::Duration as ChronoDuration;
    let now = chrono::Utc::now();
    let out = format_relative_time(now - ChronoDuration::days(60), now);
    // Expect "Mon DD" — 6 chars, contains a space.
    assert_eq!(out.chars().count(), 6, "{out:?}");
    assert!(out.contains(' '));
}

#[test]
fn format_relative_time_handles_future_timestamps() {
    use chrono::Duration as ChronoDuration;
    let now = chrono::Utc::now();
    // Article published "later" than now → clamp to "now"
    // rather than emitting negative buckets.
    assert_eq!(
        format_relative_time(now + ChronoDuration::minutes(5), now),
        "now"
    );
}

#[test]
fn article_prefix_width_matches_marker_plus_topic_tag() {
    // "▶ " (counted as 2 chars in display terms — `▶` + space) +
    // "[" + topic + "]" + trailing " ".
    assert_eq!(article_prefix_width("Tech"), 2 + 1 + 4 + 1 + 1);
    assert_eq!(article_prefix_width("Politics"), 2 + 1 + 8 + 1 + 1);
}

// ─────────────────────────────────────────────────────────────────────
// expand_user_set / auto-expand render tests
// ─────────────────────────────────────────────────────────────────────

fn build_widget_for_expand_tests() -> FeedsWidget {
    use std::sync::Arc;

    let cfg = FeedsConfig {
        feeds: vec![FeedSpec {
            name: Some("Test".to_string()),
            topic: Some("Other".to_string()),
            category: None,
            url: "https://example.com/feed".to_string(),
        }],
        ..FeedsConfig::default()
    };
    let widget = FeedsWidget::with_config(
        "main".to_string(),
        cfg,
        Arc::new(crate::theme::Theme::builtin_defaults()),
        crate::cache::ScopedCache::ephemeral(),
    );
    // Seed one article so selected_article() returns Some.
    {
        use chrono::Utc;
        let article = Arc::new(provider::FeedArticle {
            title: "Test Expand Article Title".to_string(),
            url: "https://example.com/article/1".to_string(),
            topic: "Test".to_string(),
            category: "Test".to_string(),
            source: "example.com".to_string(),
            published: Utc::now(),
            summary: Some("Test article body.".to_string()),
            authors: vec![],
        });
        widget.state.lock().unwrap().articles.push(article);
    }
    widget
}

/// At Full size (105 × 30), with no manual toggle, the article panel
/// auto-expands (expand_user_set = false, tier = Full → effective = true).
/// expanded_rect is Some after render.
#[test]
fn full_tier_auto_expands_when_no_manual_toggle() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let (w, h) = (
        crate::widgets::view_tier::FULL_MIN_W,
        crate::widgets::view_tier::FULL_MIN_H,
    );
    assert_eq!(
        crate::widgets::ViewTier::from_rect(ratatui::layout::Rect::new(0, 0, w, h)),
        crate::widgets::ViewTier::Full,
        "precondition: must resolve to Full"
    );

    let widget = build_widget_for_expand_tests();
    // No manual toggle — expand_user_set stays false.
    assert!(!widget.state.lock().unwrap().expand_user_set);

    let backend = TestBackend::new(w, h);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| widget.render(frame, frame.area(), false))
        .unwrap();

    assert!(
        widget.state.lock().unwrap().expanded_rect.is_some(),
        "expanded panel must be shown automatically at Full tier"
    );
}

/// At Standard size (50 × 20), the tier is not Full so auto-expand does
/// not fire. expanded_rect remains None.
#[test]
fn non_full_tier_does_not_auto_expand() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let (w, h) = (50u16, 20u16);
    assert_eq!(
        crate::widgets::ViewTier::from_rect(ratatui::layout::Rect::new(0, 0, w, h)),
        crate::widgets::ViewTier::Standard,
        "precondition: must resolve to Standard"
    );

    let widget = build_widget_for_expand_tests();

    let backend = TestBackend::new(w, h);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| widget.render(frame, frame.area(), false))
        .unwrap();

    assert!(
        widget.state.lock().unwrap().expanded_rect.is_none(),
        "expanded panel must not show at Standard tier without a manual toggle"
    );
}

/// At Full size, a manual toggle-off (expand_user_set = true, expanded = false)
/// overrides auto-expand — the panel stays collapsed.
#[test]
fn manual_toggle_off_overrides_auto_expand_at_full() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let (w, h) = (
        crate::widgets::view_tier::FULL_MIN_W,
        crate::widgets::view_tier::FULL_MIN_H,
    );

    let widget = build_widget_for_expand_tests();
    // Simulate the user explicitly pressing `e` to collapse.
    {
        let mut st = widget.state.lock().unwrap();
        st.expand_user_set = true;
        st.expanded = false;
    }

    let backend = TestBackend::new(w, h);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| widget.render(frame, frame.area(), false))
        .unwrap();

    assert!(
        widget.state.lock().unwrap().expanded_rect.is_none(),
        "manual toggle-off must keep the panel collapsed even at Full tier"
    );
}

// ─────────────────────────────────────────────────────────────────────

#[test]
fn feeds_expose_only_article_tabs_and_supported_commands() {
    let widget = build_widget_for_expand_tests();
    assert_eq!(widget.tab_labels(), vec!["Other"]);
    assert!(widget.match_command("feeds-digest").is_none());
    assert!(widget.match_command("feeds-summary").is_none());
    assert!(matches!(
        widget.match_command("feeds-refresh"),
        Some(CommandAction::Refresh)
    ));
}

#[test]
fn ai_cache_instance_is_displayed_as_feeds() {
    let widget = FeedsWidget::with_config(
        "ai".into(),
        FeedsConfig::default(),
        std::sync::Arc::new(crate::theme::Theme::builtin_defaults()),
        crate::cache::ScopedCache::ephemeral(),
    );
    assert_eq!(widget.display_name(), "Feeds");
    assert_eq!(widget.id(), "feeds@ai");
}

#[test]
fn startup_shows_cached_articles_without_switching_tabs() {
    let cache = crate::cache::ScopedCache::ephemeral();
    let mut cached = article("Test", "https://example.com/cached", 1);
    cached.category = "Other".into();
    cache.store(CACHE_KEY_ARTICLES, &vec![cached]).unwrap();
    let widget = FeedsWidget::with_config(
        "main".into(),
        FeedsConfig {
            feeds: vec![FeedSpec {
                name: Some("Test".into()),
                topic: Some("Other".into()),
                category: None,
                url: "https://example.com/feed".into(),
            }],
            ..Default::default()
        },
        Arc::new(Theme::builtin_defaults()),
        cache,
    );
    assert_eq!(widget.filtered_indices(), vec![0]);
    assert_eq!(
        widget.selected_article().unwrap().url,
        "https://example.com/cached"
    );
}

#[test]
fn saved_feed_source_that_was_removed_falls_back_to_all_sources() {
    let mut widget = build_widget_for_expand_tests();
    let mut state = widget.session_state();
    state["active_source"] = serde_json::json!("Removed source");
    widget.restore_session(state);
    assert_eq!(widget.state.lock().unwrap().active_source, ALL_SOURCE_LABEL);
}

#[test]
fn feed_session_restores_topic_source_selection_and_reader() {
    let original = build_widget_for_expand_tests();
    let mut item = article("Test", "https://example.com/second", 2);
    item.category = "Other".into();
    {
        let mut st = original.state.lock().unwrap();
        st.articles[0] = Arc::new({
            let mut first = article("Test", "https://example.com/first", 1);
            first.category = "Other".into();
            first
        });
        st.articles.push(Arc::new(item));
        st.active_source = "Test".into();
        st.selected = 1;
        st.expanded = true;
        st.expand_user_set = true;
        st.expanded_scroll = 3;
    }
    let saved = original.session_state();
    original.cycle_tab(true);
    let mut restored = build_widget_for_expand_tests();
    restored.state.lock().unwrap().articles = original.state.lock().unwrap().articles.clone();
    restored.restore_session(saved.clone());
    assert_eq!(restored.session_state(), saved);
    assert_eq!(
        restored.selected_article().unwrap().url,
        "https://example.com/second"
    );
}
