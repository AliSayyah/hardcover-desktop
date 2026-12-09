//! `reading_digest`, `goals`, `stats`, `followed_series` and `coming_soon`:
//! what the reader is doing, worked out as Home, the goal section, Stats,
//! the Series page and Coming soon work it out, from the same models and
//! the same pure functions.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use gpui_kit::{App, AsyncApp, Task};
use hardcover_core::auth::scopes::{READ_CATALOG, READ_SOCIAL};
use hardcover_core::mcp::catalogue::{
    StatsPeriod, TrackerFilter, TrackerQuery, TrackerSort, status_name, want_to_read_limit,
};
use hardcover_core::mcp::link::{CallError, CallReply};
use hardcover_core::mcp::server::ToolOutput;
use hardcover_core::{
    BookId, Date, Goal, GoalMetric, LibraryEntry, ReadingStatus, SeriesId, UpcomingBook,
};
use serde_json::{Map, Value, json};

use super::reads::{self, loaded};
use super::shape::{self, put};
use super::{CallContext, invalid, not_signed_in, ready, session_for, tool};
use crate::dates::today;
use crate::format::{goal_pace, status_label};
use crate::goals::model::GoalsModel;
use crate::home::digest::{self, Digest};
use crate::home::home_view::goal_sentence;
use crate::home::recent_model::RecentProgressModel;
use crate::library::model::LibraryModel;
use crate::library::shelf_tags::{ShelfTags, ShelfTagsModel};
use crate::resource::{Demand, LoadStatus};
use crate::series::model::SeriesModel;
use crate::series::progress::{
    self, Activity, Filter, Group, NextKind, SeriesSummary, Shown, Sort,
};
use crate::stats::reading_stats::{self, BookFigure, LENGTH_BUCKETS, OverTime, Period};
use crate::stats::tag_stats;
use crate::upcoming::model::UpcomingModel;
use crate::upcoming::schedule;

/// How long `stats` waits for the genres and moods of the books finished,
/// at most: they are a part of the answer, not worth holding it up for.
const TAGS_WAIT: Duration = Duration::from_secs(8);

/// What `entry`'s row in the digest starts with.
fn brief(entry: &LibraryEntry) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("book_id".into(), json!(entry.book.id.get()));
    map.insert("entry_id".into(), json!(entry.user_book_id.get()));
    map.insert("title".into(), json!(entry.book.title));
    map.insert("authors".into(), json!(entry.book.authors));
    map
}

fn brief_line(entry: &LibraryEntry) -> String {
    format!("- {}", brief_text(entry))
}

/// [`brief_line`] without the list item's marker.
fn brief_text(entry: &LibraryEntry) -> String {
    format!(
        "{} (book {}, entry {})",
        shape::title_by(&entry.book.title, &entry.book.authors),
        entry.book.id,
        entry.user_book_id
    )
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

// ----- the digest -----

/// `reading_digest`: Home's sections.
pub fn reading_digest(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let started = (|| {
        let limit = want_to_read_limit(&args).map_err(invalid)?;
        Ok((session_for(tool("reading_digest"), cx)?, limit))
    })();
    let (session, want_to_read_limit) = match started {
        Ok(session) => session,
        Err(e) => return ready(Err(e)),
    };
    cx.spawn(async move |cx| {
        let library = reads::library(context.deadline, cx).await?;
        // Up next looks only at the series followed: unknown, it says why
        // rather than suggest nothing.
        let followed = if session.allows(READ_SOCIAL) {
            let by = context.deadline.min(Instant::now() + reads::FOLLOWS_WAIT);
            reads::follows(by, cx).await
        } else {
            Err(crate::format::needs_permission(READ_SOCIAL))
        };
        Ok(cx.update(|cx| {
            let today = today();
            let unreleased = UpcomingModel::global(cx)
                .map(|u| u.read(cx).unreleased(today))
                .unwrap_or_default();
            let library = library.read(cx);
            let set = followed.as_ref().cloned().unwrap_or_default();
            let recent = RecentProgressModel::current(cx);
            let digest = digest::compute(
                library.entries(),
                today,
                &unreleased,
                &set,
                recent.as_deref(),
            );
            let (to_rate, unrated) = digest::to_rate(library.entries(), today, &HashSet::new());
            digest_output(
                library,
                &digest,
                &to_rate,
                unrated,
                followed.err(),
                want_to_read_limit,
                today,
            )
        }))
    })
}

pub fn digest_output(
    library: &LibraryModel,
    digest: &Digest,
    to_rate: &[digest::ToRate],
    unrated: usize,
    up_next_unavailable: Option<String>,
    want_to_read_limit: usize,
    today: Date,
) -> ToolOutput {
    let entry = |id| library.entry(id);
    let mut structured = Map::new();
    let mut text = String::new();

    let mut reading = Vec::new();
    text.push_str(if digest.reading.is_empty() {
        "Continue reading: nothing on Currently Reading."
    } else {
        "Continue reading:"
    });
    for r in &digest.reading {
        let Some(e) = entry(r.id) else { continue };
        let mut map = brief(e);
        let mut line = brief_line(e);
        if let Some(read) = e.current_read() {
            if let Some(progress) = shape::progress(e, read) {
                line.push_str(&format!(", {}", shape::progress_text(&progress)));
                map.insert("progress".into(), progress);
            }
            put(&mut map, "started", read.started_at.map(|d| d.to_string()));
        }
        if let Some(pace) = r.pace {
            let per_day = (pace.pages_per_day * 10.0).round() / 10.0;
            map.insert("pages_per_day".into(), json!(per_day));
            line.push_str(&format!(", {per_day} pages a day"));
            if let Some(finish) = pace.finish {
                map.insert("expected_finish".into(), json!(finish.to_string()));
                line.push_str(&format!(", should finish {finish}"));
            }
        }
        if let Some(days) = r.idle_days {
            map.insert("idle_days".into(), json!(days));
            line.push_str(&format!(", last updated {days} days ago"));
        }
        text.push('\n');
        text.push_str(&line);
        reading.push(Value::Object(map));
    }
    structured.insert("continue_reading".into(), Value::Array(reading));

    if let Some(e) = digest.paused.and_then(entry) {
        let mut map = brief(e);
        let mut line = format!(
            "\nPaused ({} in all):\n{}",
            digest.paused_count,
            brief_line(e)
        );
        if let Some(progress) = e.current_read().and_then(|r| shape::progress(e, r)) {
            line.push_str(&format!(", {}", shape::progress_text(&progress)));
            map.insert("progress".into(), progress);
        }
        put(&mut map, "updated_at", e.updated_at.map(shape::timestamp));
        text.push_str(&line);
        structured.insert("paused".into(), Value::Object(map));
    }
    structured.insert("paused_count".into(), json!(digest.paused_count));

    let rows: Vec<Value> = to_rate
        .iter()
        .filter_map(|r| {
            let e = entry(r.id)?;
            let mut map = brief(e);
            map.insert("finished".into(), json!(r.finished.to_string()));
            Some(Value::Object(map))
        })
        .collect();
    if unrated > 0 {
        text.push_str(&format!(
            "\nFinished lately with no rating ({unrated} in the last {} days):",
            digest::RATE_DAYS
        ));
        for r in to_rate {
            if let Some(e) = entry(r.id) {
                text.push_str(&format!("\n{}, finished {}", brief_line(e), r.finished));
            }
        }
    }
    structured.insert("to_rate".into(), Value::Array(rows));
    structured.insert("unrated_count".into(), json!(unrated));

    match (&digest.series_next, up_next_unavailable) {
        (_, Some(why)) => {
            text.push_str(&format!("\nUp next in a series: unknown just now. {why}"));
            structured.insert("up_next_unavailable".into(), json!(why));
        }
        (Some(next), None) => {
            if let Some(e) = entry(next.id) {
                let mut map = brief(e);
                let series_id = e
                    .series
                    .iter()
                    .find(|s| s.name == next.series)
                    .and_then(|s| s.id);
                put(&mut map, "series_id", series_id.map(SeriesId::get));
                map.insert("series".into(), json!(next.series));
                map.insert("position".into(), json!(shape::rounded(next.position, 2)));
                let after = entry(next.after);
                put(&mut map, "after_book_id", after.map(|a| a.book.id.get()));
                put(&mut map, "after_title", after.map(|a| a.book.title.clone()));
                text.push_str(&format!(
                    "\nUp next: {}, {} #{}",
                    brief_text(e),
                    next.series,
                    shape::rounded(next.position, 2)
                ));
                if let Some(after) = after {
                    text.push_str(&format!(", after “{}”", after.book.title));
                }
                text.push_str(" (on Want to read).");
                structured.insert("up_next".into(), Value::Object(map));
            }
        }
        (None, None) => {}
    }

    // The newest first, as many as asked for; the text lists the same.
    let newest: Vec<&LibraryEntry> = digest
        .up_next
        .iter()
        .filter_map(|id| entry(*id))
        .take(want_to_read_limit)
        .collect();
    let want: Vec<Value> = newest
        .iter()
        .map(|e| {
            let mut map = brief(e);
            put(&mut map, "added", e.date_added.map(|d| d.to_string()));
            Value::Object(map)
        })
        .collect();
    if !want.is_empty() {
        text.push_str(&format!(
            "\nNewest on Want to read ({} there in all):",
            digest.want_to_read
        ));
        for e in &newest {
            text.push('\n');
            text.push_str(&brief_line(e));
        }
    }
    structured.insert("want_to_read".into(), Value::Array(want));
    structured.insert("want_to_read_count".into(), json!(digest.want_to_read));
    structured.insert("today".into(), json!(today.to_string()));
    ToolOutput {
        structured: Value::Object(structured),
        text,
    }
}

// ----- goals -----

/// `goals`: every goal, and how each stands today.
pub fn goals(args: Map<String, Value>, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let started = (|| {
        (tool("goals").validate)(&args).map_err(invalid)?;
        session_for(tool("goals"), cx)?;
        GoalsModel::global(cx).ok_or_else(not_signed_in)
    })();
    let model = match started {
        Ok(model) => model,
        Err(e) => return ready(Err(e)),
    };
    cx.spawn(async move |cx| {
        let goals = loaded(
            &model,
            context.deadline,
            "your goals",
            cx,
            |m, _| {
                let failed = matches!(m.status(), LoadStatus::Failed(_));
                (m.has_loaded() && (!failed || !m.goals().is_empty())).then(|| m.goals().to_vec())
            },
            |m, _| m.status(),
            GoalsModel::load,
        )
        .await?;
        Ok(cx.update(|cx| {
            let today = today();
            // The books being read that should finish in time, as Home
            // names them.
            let library = super::library_model(cx).ok();
            let library = library.as_ref().map(|m| m.read(cx));
            let recent = RecentProgressModel::current(cx);
            let digest = library.map(|l| {
                let (books, series) = (HashSet::new(), HashSet::new());
                digest::compute(l.entries(), today, &books, &series, recent.as_deref())
            });
            goals_output(&goals, today, |goal| {
                let (Some(l), Some(d)) = (library, digest.as_ref()) else {
                    return Vec::new();
                };
                if goal.progress >= f64::from(goal.target) {
                    return Vec::new();
                }
                digest::finishing_by(goal, d, today)
                    .into_iter()
                    .filter_map(|id| l.entry(id).cloned())
                    .collect()
            })
        }))
    })
}

fn metric_name(metric: &GoalMetric) -> String {
    match metric {
        GoalMetric::Books => "books".to_owned(),
        GoalMetric::Pages => "pages".to_owned(),
        GoalMetric::Hours => "hours".to_owned(),
        GoalMetric::Other(name) => name.clone(),
    }
}

pub fn goals_output(
    goals: &[Goal],
    today: Date,
    finishing: impl Fn(&Goal) -> Vec<LibraryEntry>,
) -> ToolOutput {
    // Current first, then the latest end first.
    let mut sorted: Vec<&Goal> = goals.iter().collect();
    sorted.sort_by(|a, b| {
        b.is_current(today)
            .cmp(&a.is_current(today))
            .then(b.last_day().cmp(&a.last_day()))
            .then(b.id.cmp(&a.id))
    });
    let mut text = if sorted.is_empty() {
        "You have no reading goals.".to_owned()
    } else {
        "Your reading goals:".to_owned()
    };
    let rows: Vec<Value> = sorted
        .iter()
        .map(|goal| {
            let current = goal.is_current(today);
            let round = |x: f64| (x * 10.0).round() / 10.0;
            let mut map = Map::new();
            map.insert("goal_id".into(), json!(goal.id.get()));
            map.insert("metric".into(), json!(metric_name(&goal.metric)));
            map.insert("target".into(), json!(goal.target));
            map.insert("progress".into(), json!(round(goal.progress)));
            map.insert("percent".into(), json!(round(goal.fraction() * 100.0)));
            map.insert("start".into(), json!(goal.start.to_string()));
            map.insert("end".into(), json!(goal.last_day().to_string()));
            put(&mut map, "description", goal.description.clone());
            map.insert("current".into(), json!(current));
            let standing = goal_pace(goal, today);
            put(&mut map, "standing", standing.clone());
            let finishing = finishing(goal);
            let titles: Vec<String> = finishing.iter().map(|e| e.book.title.clone()).collect();
            let summary = goal_sentence(goal, today, &titles).map(|(s, _)| s);
            put(&mut map, "summary", summary.clone());
            let reached = goal.progress >= f64::from(goal.target);
            if current && !reached {
                map.insert("expected".into(), json!(round(goal.expected_by(today))));
                map.insert("ahead_by".into(), json!(round(goal.pace(today))));
            }
            put(
                &mut map,
                "completed_at",
                goal.completed_at.map(shape::timestamp),
            );
            if current && !finishing.is_empty() {
                map.insert(
                    "finishing_in_time".into(),
                    Value::Array(
                        finishing
                            .iter()
                            .map(|e| {
                                json!({
                                    "book_id": e.book.id.get(),
                                    "title": e.book.title,
                                    "entry_id": e.user_book_id.get(),
                                })
                            })
                            .collect(),
                    ),
                );
            }

            let name = goal
                .description
                .clone()
                .filter(|d| !d.trim().is_empty())
                .unwrap_or_else(|| format!("{} {}", goal.target, metric_name(&goal.metric)));
            let mut line = format!(
                "\n- {name} (goal {}, {} to {}{}): {} of {} {}",
                goal.id,
                goal.start,
                goal.last_day(),
                if current { ", current" } else { "" },
                round(goal.progress),
                goal.target,
                metric_name(&goal.metric),
            );
            if let Some(s) = summary.or(standing) {
                line.push_str(&format!(". {}", s.trim_end_matches('.')));
            }
            line.push('.');
            text.push_str(&line);
            Value::Object(map)
        })
        .collect();
    ToolOutput {
        structured: json!({ "goals": rows, "today": today.to_string() }),
        text,
    }
}

// ----- stats -----

/// `stats`: the Stats page's figures for a period.
pub fn stats(args: Map<String, Value>, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let started = (|| {
        let period = StatsPeriod::parse(&args).map_err(invalid)?;
        let session = session_for(tool("stats"), cx)?;
        Ok((period, session))
    })();
    let (period, session) = match started {
        Ok(started) => started,
        Err(e) => return ready(Err(e)),
    };
    let period = match period {
        StatsPeriod::All => Period::All,
        StatsPeriod::Year(year) => Period::Year(year),
    };
    let tags = if session.allows(READ_CATALOG) {
        ShelfTagsModel::global(cx).ok_or_else(|| "Sign in to Hardcover Desktop first.".to_owned())
    } else {
        Err(crate::format::needs_permission(READ_CATALOG))
    };
    cx.spawn(async move |cx| {
        let library = reads::library(context.deadline, cx).await?;
        let today = today();
        let (stats, years) = cx.update(|cx| {
            let entries = library.read(cx).entries();
            (
                reading_stats::compute(entries, today, period),
                reading_stats::finish_years(entries, today),
            )
        });
        let genres = match tags {
            Err(why) => Err(why),
            Ok(model) => {
                let by = context.deadline.min(Instant::now() + TAGS_WAIT);
                tags_of(&model, stats.books.clone(), by, cx).await
            }
        };
        Ok(stats_output(&stats, &years, genres))
    })
}

/// The genres and moods of `books`, from the shelves' tags: asked for as
/// Stats asks, and waited for until `by`. With them comes why some books'
/// tags are missing, when they are.
async fn tags_of(
    model: &gpui_kit::Entity<ShelfTagsModel>,
    books: Vec<BookId>,
    by: Instant,
    cx: &mut AsyncApp,
) -> Result<Genres, String> {
    cx.update(|cx| model.update(cx, |m, cx| m.show_books(books.clone(), Demand::Shown, cx)));
    let watch = cx.update(|cx| super::wait::Watch::new().model(model, cx));
    let still = "The genres and moods of these books are still loading. Ask again in a moment.";
    let outcome = watch
        .until(
            by,
            cx,
            |cx| {
                let m = model.read(cx);
                match m.shelf(&books) {
                    ShelfTags::Loading => None,
                    ShelfTags::Unavailable => Some(Err(CallError::failed(
                        crate::format::needs_permission(READ_CATALOG),
                    ))),
                    ShelfTags::Failed(why) => Some(Err(CallError::failed(why.to_string()))),
                    ShelfTags::Ready { failure } => Some(Ok(Genres {
                        stats: tag_stats::compute(&books, |b| m.facts(b)),
                        partial: failure.map(|why| why.to_string()),
                    })),
                }
            },
            still,
        )
        .await;
    outcome.map_err(|e| e.message)
}

/// The genres and moods of the books finished in the period, and why some
/// of their tags couldn't be loaded, if so.
pub struct Genres {
    pub stats: tag_stats::TagStats,
    pub partial: Option<String>,
}

fn figure(f: &BookFigure, field: &str) -> Value {
    json!({ "book_id": f.book.id.get(), "title": f.book.title, field: f.value })
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

pub fn stats_output(
    stats: &reading_stats::ReadingStats,
    years: &[i32],
    genres: Result<Genres, String>,
) -> ToolOutput {
    let round = |x: f64| (x * 10.0).round() / 10.0;
    let mut s = Map::new();
    let period = match stats.period {
        Period::All => "all".to_owned(),
        Period::Year(y) => y.to_string(),
    };
    s.insert("period".into(), json!(period));
    s.insert("years".into(), json!(years));
    let books = stats.distinct_books();
    s.insert("books".into(), json!(books));
    s.insert("reads".into(), json!(stats.reads));
    s.insert("pages".into(), json!(stats.pages));
    s.insert("hours_listened".into(), json!(stats.hours_listened()));
    put(&mut s, "average_rating", stats.ratings.average.map(round));
    s.insert("read_without_date".into(), json!(stats.read_without_date));

    let mut text = format!(
        "Reading stats, {}: {} finished ({}), {} pages",
        stats.period.label(),
        plural(books as usize, "book", "books"),
        plural(stats.reads as usize, "read", "reads"),
        stats.pages,
    );
    match stats.hours_listened() {
        0 => text.push('.'),
        hours => text.push_str(&format!(", {hours} hours listened.")),
    }
    if let Some(avg) = stats.ratings.average {
        text.push_str(&format!(" Average rating {:.2}.", avg));
    }

    let over_time = match &stats.over_time {
        OverTime::Years { years, earlier } => {
            let rows: Vec<Value> = years
                .iter()
                .map(|y| json!({ "label": y.year.to_string(), "books": y.books, "pages": y.pages }))
                .collect();
            let mut map = Map::new();
            map.insert("unit".into(), json!("year"));
            map.insert("rows".into(), Value::Array(rows));
            if earlier.books > 0 {
                map.insert(
                    "earlier".into(),
                    json!({ "books": earlier.books, "pages": earlier.pages }),
                );
            }
            let counts: Vec<String> = years
                .iter()
                .filter(|y| y.books > 0)
                .map(|y| format!("{} {}", y.year, y.books))
                .collect();
            if !counts.is_empty() {
                text.push_str(&format!("\nBooks per year: {}.", counts.join(", ")));
            }
            map
        }
        OverTime::Months { months, .. } => {
            let rows: Vec<Value> = months
                .iter()
                .zip(MONTHS)
                .map(|(m, name)| json!({ "label": name, "books": m.books, "pages": m.pages }))
                .collect();
            let counts: Vec<String> = months
                .iter()
                .zip(MONTHS)
                .filter(|(m, _)| m.books > 0)
                .map(|(m, name)| format!("{name} {}", m.books))
                .collect();
            if !counts.is_empty() {
                text.push_str(&format!("\nBooks per month: {}.", counts.join(", ")));
            }
            let mut map = Map::new();
            map.insert("unit".into(), json!("month"));
            map.insert("rows".into(), Value::Array(rows));
            map
        }
    };
    s.insert("over_time".into(), Value::Object(over_time));

    if let Some(pace) = &stats.pace {
        let mut map = Map::new();
        map.insert("days_per_book".into(), json!(round(pace.days_per_book())));
        map.insert(
            "books_per_month".into(),
            json!(round(pace.books_per_month())),
        );
        map.insert("pages_per_day".into(), json!(round(pace.pages_per_day())));
        put(
            &mut map,
            "average_days_to_finish",
            pace.to_finish.map(round),
        );
        put(
            &mut map,
            "quickest",
            pace.quickest.as_ref().map(|f| figure(f, "days")),
        );
        put(
            &mut map,
            "longest",
            pace.longest.as_ref().map(|f| figure(f, "days")),
        );
        put(&mut map, "forecast", pace.forecast);
        text.push_str(&format!(
            "\nPace: a book every {:.1} days, {:.1} pages a day.",
            pace.days_per_book(),
            pace.pages_per_day()
        ));
        if let Some(forecast) = pace.forecast {
            text.push_str(&format!(" At this pace, {forecast} books by December 31."));
        }
        s.insert("pace".into(), Value::Object(map));
    }

    let f = &stats.formats;
    let formats: Vec<Value> = [
        ("physical", f.physical),
        ("ebook", f.ebook),
        ("audiobook", f.audiobook),
        ("unknown", f.unknown),
    ]
    .into_iter()
    .filter(|(_, n)| *n > 0)
    .map(|(name, n)| json!({ "format": name, "books": n }))
    .collect();
    s.insert("formats".into(), Value::Array(formats));

    let lengths = &stats.lengths;
    let buckets: Vec<Value> = lengths
        .buckets
        .iter()
        .enumerate()
        .map(|(ix, n)| {
            let label = match (
                ix.checked_sub(1).map(|p| LENGTH_BUCKETS[p] + 1),
                LENGTH_BUCKETS.get(ix),
            ) {
                (None, Some(top)) => format!("up to {top}"),
                (Some(low), Some(top)) => format!("{low}–{top}"),
                (Some(low), None) => format!("{low}+"),
                (None, None) => String::new(),
            };
            json!({ "pages": label, "books": n })
        })
        .collect();
    let mut length_map = Map::new();
    length_map.insert("buckets".into(), Value::Array(buckets));
    put(&mut length_map, "average_pages", lengths.average);
    put(
        &mut length_map,
        "longest",
        lengths.longest.as_ref().map(|f| figure(f, "pages")),
    );
    length_map.insert("without_pages".into(), json!(lengths.without));
    s.insert("lengths".into(), Value::Object(length_map));

    let ratings = &stats.ratings;
    let compared = |list: &[reading_stats::Compared]| -> Value {
        Value::Array(
            list.iter()
                .map(|c| {
                    json!({
                        "book_id": c.book.id.get(),
                        "title": c.book.title,
                        "yours": shape::rounded(c.yours, 1),
                        "hardcover": shape::rounded(c.hardcover, 2),
                    })
                })
                .collect(),
        )
    };
    let mut rating_map = Map::new();
    rating_map.insert("count".into(), json!(ratings.count));
    put(
        &mut rating_map,
        "average",
        ratings.average.map(|a| (a * 100.0).round() / 100.0),
    );
    rating_map.insert(
        "distribution".into(),
        Value::Array(
            ratings
                .counts
                .iter()
                .enumerate()
                .filter(|(_, n)| **n > 0)
                .map(|(ix, n)| json!({ "rating": (ix + 1) as f64 / 2.0, "books": n }))
                .collect(),
        ),
    );
    rating_map.insert("above_hardcover".into(), compared(&stats.higher));
    rating_map.insert("below_hardcover".into(), compared(&stats.lower));
    s.insert("ratings".into(), Value::Object(rating_map));

    s.insert("authors_count".into(), json!(stats.authors));
    s.insert(
        "top_authors".into(),
        Value::Array(
            stats
                .top_authors
                .iter()
                .map(|a| {
                    let mut map = Map::new();
                    map.insert("name".into(), json!(a.name));
                    map.insert("books".into(), json!(a.books));
                    put(&mut map, "average_rating", a.average.map(round));
                    Value::Object(map)
                })
                .collect(),
        ),
    );
    if !stats.top_authors.is_empty() {
        let names: Vec<String> = stats
            .top_authors
            .iter()
            .map(|a| format!("{} ({})", a.name, a.books))
            .collect();
        text.push_str(&format!("\nAuthors read most: {}.", names.join(", ")));
    }
    s.insert(
        "series".into(),
        Value::Array(
            stats
                .series
                .iter()
                .map(|x| {
                    let mut map = Map::new();
                    put(&mut map, "series_id", x.id.map(SeriesId::get));
                    map.insert("name".into(), json!(x.name));
                    map.insert("books".into(), json!(x.books));
                    map.insert("pages".into(), json!(x.pages));
                    put(&mut map, "average_rating", x.average.map(round));
                    Value::Object(map)
                })
                .collect(),
        ),
    );
    s.insert(
        "rereads".into(),
        Value::Array(
            stats
                .rereads
                .iter()
                .map(|r| json!({ "book_id": r.book.id.get(), "title": r.book.title, "times": r.times }))
                .collect(),
        ),
    );
    if let Some(wait) = &stats.wait {
        s.insert(
            "wait".into(),
            json!({
                "measured": wait.measured,
                "average_days": round(wait.average_days),
                "quickest": figure(&wait.quickest, "days"),
                "longest": figure(&wait.longest, "days"),
            }),
        );
        text.push_str(&format!(
            "\nFrom adding to finishing: {:.0} days on average.",
            wait.average_days
        ));
    }
    let d = &stats.decades;
    let mut publication = Map::new();
    publication.insert(
        "decades".into(),
        Value::Array(
            d.decades
                .iter()
                .map(|(decade, n)| json!({ "decade": decade, "books": n }))
                .collect(),
        ),
    );
    publication.insert("before_1950".into(), json!(d.earlier));
    publication.insert("no_year".into(), json!(d.no_year));
    put(
        &mut publication,
        "oldest",
        d.oldest.as_ref().map(|f| figure(f, "year")),
    );
    s.insert("publication".into(), Value::Object(publication));
    s.insert(
        "shelves".into(),
        Value::Array(
            stats
                .shelves
                .iter()
                .map(|(status, books, added)| {
                    let mut map = Map::new();
                    map.insert("status".into(), json!(status_name(*status)));
                    map.insert("books".into(), json!(books));
                    put(&mut map, "added_in_period", *added);
                    Value::Object(map)
                })
                .collect(),
        ),
    );
    let shelves: Vec<String> = stats
        .shelves
        .iter()
        .map(|(status, n, _)| format!("{} {n}", status_label(*status)))
        .collect();
    text.push_str(&format!("\nShelves: {}.", shelves.join(", ")));

    match genres {
        Ok(Genres { stats: t, partial }) => {
            let rows = |list: Vec<(String, u32)>, field: &str| -> Value {
                Value::Array(
                    list.into_iter()
                        .map(|(name, n)| json!({ field: name, "books": n }))
                        .collect(),
                )
            };
            let genre_list: Vec<(String, u32)> = t
                .genres
                .iter()
                .map(|g| (g.genre.name.clone(), g.books))
                .collect();
            let mood_list: Vec<(String, u32)> = t
                .moods
                .iter()
                .map(|(m, n)| (m.name().to_owned(), *n))
                .collect();
            let top = |list: &[(String, u32)]| -> String {
                list.iter()
                    .take(5)
                    .map(|(n, c)| format!("{n} ({c})"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            if !genre_list.is_empty() {
                text.push_str(&format!("\nGenres: {}.", top(&genre_list)));
            }
            if !mood_list.is_empty() {
                text.push_str(&format!("\nMoods: {}.", top(&mood_list)));
            }
            s.insert(
                "genres".into(),
                json!({
                    "fiction": t.fiction,
                    "non_fiction": t.non_fiction,
                    "neither": t.neither,
                    "genres": rows(genre_list, "genre"),
                    "moods": rows(mood_list, "mood"),
                    "unknown": t.unknown,
                }),
            );
            if let Some(why) = partial {
                text.push_str(&format!(
                    "\nSome books' genres and moods couldn't be loaded, so these counts leave \
                     them out. {why}"
                ));
                s.insert("genres_partial".into(), json!(why));
            }
        }
        Err(why) => {
            text.push_str(&format!("\nGenres and moods: left out. {why}"));
            s.insert("genres_unavailable".into(), json!(why));
        }
    }
    if !years.is_empty() {
        let years: Vec<String> = years.iter().map(ToString::to_string).collect();
        text.push_str(&format!(
            "\nYears with a finished read: {}.",
            years.join(", ")
        ));
    }
    ToolOutput {
        structured: Value::Object(s),
        text,
    }
}

// ----- the series tracker -----

/// `followed_series`: the Series page's rows.
pub fn followed_series(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let started = (|| {
        let query = TrackerQuery::parse(&args).map_err(invalid)?;
        session_for(tool("followed_series"), cx)?;
        let model = SeriesModel::global(cx).ok_or_else(not_signed_in)?;
        Ok((query, model))
    })();
    let (query, model) = match started {
        Ok(started) => started,
        Err(e) => return ready(Err(e)),
    };
    cx.spawn(async move |cx| {
        reads::library(context.deadline, cx).await?;
        loaded(
            &model,
            context.deadline,
            "your series",
            cx,
            |m, _| m.is_loaded().then_some(()),
            |m, cx| m.status(cx),
            SeriesModel::load,
        )
        .await?;
        Ok(cx.update(|cx| {
            let today = today();
            let m = model.read(cx);
            let summaries = m.summaries(today, cx);
            let unavailable = match m.status(cx) {
                LoadStatus::Failed(why) => Some(why.to_string()),
                _ => None,
            };
            tracker_output(&summaries, &query, unavailable, today)
        }))
    })
}

fn group_name(group: Group) -> &'static str {
    match group {
        Group::InProgress => "in_progress",
        Group::Waiting => "waiting",
        Group::NotStarted => "not_started",
        Group::Untouched => "untouched",
        Group::Finished => "finished",
    }
}

fn step_name(kind: NextKind) -> &'static str {
    match kind {
        NextKind::Reading => "reading",
        NextKind::Paused => "paused",
        NextKind::Start => "start",
        NextKind::Add => "add",
        NextKind::Waiting => "waiting",
    }
}

pub fn tracker_output(
    summaries: &[SeriesSummary],
    query: &TrackerQuery,
    unavailable: Option<String>,
    today: Date,
) -> ToolOutput {
    let shown = Shown {
        filter: match query.filter {
            TrackerFilter::NotFinished => Filter::NotFinished,
            TrackerFilter::Finished => Filter::Finished,
            TrackerFilter::All => Filter::All,
        },
        sort: match query.sort {
            TrackerSort::Status => Sort::Status,
            TrackerSort::RecentlyActive => Sort::RecentlyActive,
            TrackerSort::Name => Sort::Name,
            TrackerSort::Author => Sort::Author,
            TrackerSort::MostRead => Sort::MostRead,
            TrackerSort::FewestLeft => Sort::FewestLeft,
        },
        query: query.query.as_deref().unwrap_or(""),
    };
    let sections = progress::sections(summaries, shown);
    let counts = progress::counts(summaries, shown.query);
    let mut text = format!(
        "Series you follow: {} not finished, {} finished. Showing {}, by {}:",
        counts.not_finished,
        counts.finished,
        shown.filter.label().to_lowercase(),
        shown.sort.label().to_lowercase()
    );
    if summaries.is_empty() {
        text = "You follow no series on Hardcover.".to_owned();
    }
    let mut rows = Vec::new();
    for (group, series) in &sections {
        if let Some(group) = group {
            text.push_str(&format!("\n{}:", group.label()));
        }
        for s in series {
            rows.push(tracker_row(s, today, &mut text));
        }
    }
    if let Some(why) = &unavailable {
        text.push_str(&format!("\nSome series couldn't be loaded: {why}"));
    }
    let mut structured = Map::new();
    structured.insert("series".into(), Value::Array(rows));
    structured.insert(
        "counts".into(),
        json!({ "not_finished": counts.not_finished, "finished": counts.finished }),
    );
    structured.insert("filter".into(), json!(query.filter.name()));
    structured.insert("sort".into(), json!(query.sort.name()));
    put(&mut structured, "unavailable", unavailable);
    ToolOutput {
        structured: Value::Object(structured),
        text,
    }
}

fn tracker_row(s: &SeriesSummary, today: Date, text: &mut String) -> Value {
    let mut map = Map::new();
    map.insert("series_id".into(), json!(s.id.get()));
    map.insert("name".into(), json!(s.name));
    put(&mut map, "author", s.author.clone());
    map.insert("group".into(), json!(group_name(s.group)));
    map.insert("read".into(), json!(s.read_count()));
    map.insert("out".into(), json!(s.out_count()));
    map.insert("total".into(), json!(s.books.len()));
    map.insert("left".into(), json!(s.left_count()));
    let activity = s.activity.text(today);
    put(&mut map, "activity", activity.clone());
    put(
        &mut map,
        "last_activity",
        s.last_activity.map(|d| d.to_string()),
    );
    let mut line = format!("\n- “{}” (series {})", s.name, s.id);
    if let Some(author) = &s.author {
        line.push_str(&format!(" by {author}"));
    }
    line.push_str(&format!(": {}", s.read_text()));
    if let Some(activity) = activity.filter(|_| s.activity != Activity::None) {
        line.push_str(&format!(" · {activity}"));
    }
    if let (Some(book), Some(kind)) = (s.next_book(), s.next_kind()) {
        let mut next = Map::new();
        next.insert("book_id".into(), json!(book.book.id.get()));
        put(&mut next, "entry_id", book.entry.map(|e| e.get()));
        next.insert("title".into(), json!(book.book.title));
        next.insert("position".into(), json!(shape::rounded(book.position, 2)));
        next.insert("step".into(), json!(step_name(kind)));
        next.insert("out".into(), json!(book.out));
        put(
            &mut next,
            "release_date",
            book.release_date.map(|d| d.to_string()),
        );
        put(&mut next, "status", book.status.map(status_name));
        map.insert("next".into(), Value::Object(next));
        let what = match kind {
            NextKind::Reading => "reading",
            NextKind::Paused => "paused at",
            NextKind::Start => "next, on Want to read:",
            NextKind::Add => "next, not in the library:",
            NextKind::Waiting => "waiting for",
        };
        line.push_str(&format!(
            "; {what} #{} “{}” (book {})",
            shape::rounded(book.position, 2),
            book.book.title,
            book.book.id
        ));
        if let (NextKind::Waiting, Some(date)) = (kind, book.release_date) {
            line.push_str(&format!(", out {}", schedule::release_text(date, today)));
        }
    }
    text.push_str(&line);
    Value::Object(map)
}

// ----- coming soon -----

/// `coming_soon`: the books still to come in the followed series.
pub fn coming_soon(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let started = (|| {
        (tool("coming_soon").validate)(&args).map_err(invalid)?;
        session_for(tool("coming_soon"), cx)?;
        UpcomingModel::global(cx).ok_or_else(not_signed_in)
    })();
    let model = match started {
        Ok(model) => model,
        Err(e) => return ready(Err(e)),
    };
    cx.spawn(async move |cx| {
        // The upcoming books wait on the follows.
        reads::follows(context.deadline, cx)
            .await
            .map_err(CallError::failed)?;
        let books = loaded(
            &model,
            context.deadline,
            "the books coming soon",
            cx,
            |m, _| {
                let failed = matches!(m.status(), LoadStatus::Failed(_));
                (m.has_loaded() && (!failed || !m.books().is_empty())).then(|| m.books().to_vec())
            },
            |m, _| m.status(),
            UpcomingModel::load,
        )
        .await?;
        let shelf = cx.update(|cx| reads::shelves(cx));
        Ok(coming_soon_output(&books, shelf, today()))
    })
}

pub fn coming_soon_output(
    books: &[UpcomingBook],
    shelf: impl Fn(BookId) -> Option<ReadingStatus>,
    today: Date,
) -> ToolOutput {
    let shown = schedule::shown(books, &shelf, today);
    let mut text = if shown.is_empty() {
        "Nothing is coming soon in the series you follow.".to_owned()
    } else {
        "Coming soon in the series you follow:".to_owned()
    };
    let rows: Vec<Value> = shown
        .iter()
        .map(|b| {
            let mut when = schedule::release_text(b.release_date, today);
            if let Some(soon) = schedule::soon_text(b.release_date, today) {
                when = format!("{soon}, {when}");
            }
            let status = shelf(b.book.id);
            let mut map = Map::new();
            map.insert("book_id".into(), json!(b.book.id.get()));
            map.insert("title".into(), json!(b.book.title));
            map.insert("authors".into(), json!(b.book.authors));
            map.insert("release_date".into(), json!(b.release_date.to_string()));
            map.insert("when".into(), json!(when));
            map.insert(
                "series".into(),
                Value::Array(b.series.iter().map(shape::series).collect()),
            );
            put(&mut map, "status", status.map(status_name));
            let mut line = format!(
                "\n- {}: {} (book {})",
                when,
                shape::title_by(&b.book.title, &b.book.authors),
                b.book.id
            );
            let series = schedule::series_text(b);
            if !series.is_empty() {
                line.push_str(&format!(", {series}"));
            }
            if status.is_some() {
                line.push_str(", on Want to read");
            }
            text.push_str(&line);
            Value::Object(map)
        })
        .collect();
    ToolOutput {
        structured: json!({ "books": rows, "today": today.to_string() }),
        text,
    }
}
