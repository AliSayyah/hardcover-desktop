//! The write tools beyond a library entry: series follows, lists and the
//! Owned list, reading goals, and leaving a book out of the reader's
//! recommendations.

use serde_json::{Map, Value, json};

use super::parts::{boolean, integer, string};
use super::writes_library::{
    CONFIRM_TIMEOUT, Field, WRITE_TIMEOUT, asks, date_field, flag, raw_text, write,
};
use super::{Tool, fields, input, object, required_id};
use crate::auth::scopes::{
    READ_CATALOG, READ_GOALS, READ_LIBRARY, READ_LISTS, READ_SOCIAL, READ_VIBES, WRITE_GOALS,
    WRITE_LISTS, WRITE_SOCIAL, WRITE_VIBES,
};
use crate::{BookId, Date, GoalId, GoalMetric, ListId, Privacy, SeriesId, VibeKind};

// ----- arguments -----

/// `follow_series` and `unfollow_series`.
///
/// # Errors
///
/// Returns a message for the model if `series_id` is missing or wrong.
pub fn series_only(args: &Map<String, Value>) -> Result<SeriesId, String> {
    required_id(fields(args, &["series_id"])?, "series_id").map(SeriesId::new)
}

/// `add_to_list` and `remove_from_list`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListBookArgs {
    pub list: ListId,
    pub book: BookId,
}

impl ListBookArgs {
    /// # Errors
    ///
    /// Returns a message for the model if an argument is wrong.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &["list_id", "book_id"])?;
        Ok(Self {
            list: ListId::new(required_id(args, "list_id")?),
            book: BookId::new(required_id(args, "book_id")?),
        })
    }
}

/// The `list_id` of a tool that takes only that.
///
/// # Errors
///
/// Returns a message for the model if it is missing or wrong.
pub fn list_only(args: &Map<String, Value>) -> Result<ListId, String> {
    required_id(fields(args, &["list_id"])?, "list_id").map(ListId::new)
}

const PRIVACY_NAMES: [&str; 3] = ["public", "followers_only", "private"];

/// A privacy setting's name in this protocol.
#[must_use]
pub fn privacy_name(privacy: Privacy) -> &'static str {
    match privacy {
        Privacy::Public => "public",
        Privacy::FollowersOnly => "followers_only",
        Privacy::Private => "private",
    }
}

fn privacy(args: &Map<String, Value>) -> Result<Option<Privacy>, String> {
    match super::text(args, "privacy")? {
        None => Ok(None),
        Some(name) => Privacy::ALL
            .into_iter()
            .find(|p| privacy_name(*p) == name)
            .map(Some)
            .ok_or_else(|| {
                format!(
                    "`privacy` must be one of {}, not `{name}`.",
                    PRIVACY_NAMES.join(", ")
                )
            }),
    }
}

/// `create_list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewListArgs {
    pub name: String,
    pub description: String,
    pub ranked: bool,
    /// `None`: the account's default.
    pub privacy: Option<Privacy>,
}

impl NewListArgs {
    /// # Errors
    ///
    /// Returns a message for the model if an argument is wrong.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &["name", "description", "ranked", "privacy"])?;
        Ok(Self {
            name: super::text(args, "name")?.ok_or("`name` is required.")?,
            description: super::text(args, "description")?.unwrap_or_default(),
            ranked: flag(args, "ranked")?.unwrap_or(false),
            privacy: privacy(args)?,
        })
    }
}

/// `update_list`: what to change; the rest stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListEditArgs {
    pub list: ListId,
    pub name: Option<String>,
    /// Blank clears it.
    pub description: Option<String>,
    pub ranked: Option<bool>,
    pub privacy: Option<Privacy>,
}

impl ListEditArgs {
    /// # Errors
    ///
    /// Returns a message for the model if an argument is wrong, or none
    /// changes anything.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(
            args,
            &["list_id", "name", "description", "ranked", "privacy"],
        )?;
        if matches!(args.get("name"), Some(Value::String(s)) if s.trim().is_empty()) {
            return Err("`name` can't be blank.".into());
        }
        let edit = Self {
            list: ListId::new(required_id(args, "list_id")?),
            name: super::text(args, "name")?,
            description: raw_text(args, "description")?.map(|d| d.trim().to_owned()),
            ranked: flag(args, "ranked")?,
            privacy: privacy(args)?,
        };
        if edit.name.is_none()
            && edit.description.is_none()
            && edit.ranked.is_none()
            && edit.privacy.is_none()
        {
            return Err(
                "Give at least one of `name`, `description`, `ranked` or `privacy`.".into(),
            );
        }
        Ok(edit)
    }
}

/// `set_owned`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnedArgs {
    pub book: BookId,
    pub owned: bool,
}

impl OwnedArgs {
    /// # Errors
    ///
    /// Returns a message for the model if an argument is wrong.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &["book_id", "owned"])?;
        Ok(Self {
            book: BookId::new(required_id(args, "book_id")?),
            owned: flag(args, "owned")?.ok_or("`owned` is required: true or false.")?,
        })
    }
}

const METRIC_NAMES: [&str; 3] = ["books", "pages", "hours"];

/// A goal's metric in this protocol.
#[must_use]
pub fn metric_name(metric: &GoalMetric) -> &str {
    match metric {
        GoalMetric::Books => "books",
        GoalMetric::Pages => "pages",
        GoalMetric::Hours => "hours",
        GoalMetric::Other(name) => name,
    }
}

fn target(args: &Map<String, Value>) -> Result<u32, String> {
    let target = super::integer(args, "target")?.ok_or("`target` is required.")?;
    u32::try_from(target)
        .ok()
        .filter(|t| (1..=9_999_999).contains(t))
        .ok_or_else(|| "`target` must be a whole number above 0.".into())
}

/// `create_goal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewGoalArgs {
    pub metric: GoalMetric,
    pub target: u32,
    /// `None`: Jan 1 of `end`'s year (of the year before, for an end on
    /// Jan 1), else of this year.
    pub start: Option<Date>,
    /// `None`: Dec 31 of `start`'s year, else of this year.
    pub end: Option<Date>,
}

impl NewGoalArgs {
    /// # Errors
    ///
    /// Returns a message for the model if an argument is wrong.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &["metric", "target", "start", "end"])?;
        let metric = match super::text(args, "metric")?.as_deref() {
            None | Some("books") => GoalMetric::Books,
            Some("pages") => GoalMetric::Pages,
            Some("hours") => GoalMetric::Hours,
            Some(other) => {
                return Err(format!(
                    "`metric` must be one of {}, not `{other}`.",
                    METRIC_NAMES.join(", ")
                ));
            }
        };
        let day = |name| match date_field(args, name)? {
            Field::Set(day) => Ok(Some(day)),
            _ => Ok::<_, String>(None),
        };
        let (start, end) = (day("start")?, day("end")?);
        if let (Some(start), Some(end)) = (start, end)
            && end <= start
        {
            return Err("`end` must be after `start`.".into());
        }
        Ok(Self {
            metric,
            target: target(args)?,
            start,
            end,
        })
    }
}

/// `update_goal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GoalTargetArgs {
    pub goal: GoalId,
    pub target: u32,
}

impl GoalTargetArgs {
    /// # Errors
    ///
    /// Returns a message for the model if an argument is wrong.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &["goal_id", "target"])?;
        Ok(Self {
            goal: GoalId::new(required_id(args, "goal_id")?),
            target: target(args)?,
        })
    }
}

/// The `goal_id` of a tool that takes only that.
///
/// # Errors
///
/// Returns a message for the model if it is missing or wrong.
pub fn goal_only(args: &Map<String, Value>) -> Result<GoalId, String> {
    required_id(fields(args, &["goal_id"])?, "goal_id").map(GoalId::new)
}

/// The reader's own vibes, in this protocol.
const VIBE_NAMES: [&str; 2] = ["for_you", "top_picks"];

/// A system vibe's name in this protocol.
#[must_use]
pub fn vibe_name(kind: VibeKind) -> &'static str {
    match kind {
        VibeKind::TopPicks => "top_picks",
        _ => "for_you",
    }
}

/// `never_recommend`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NeverRecommendArgs {
    pub book: BookId,
    /// Recommendations or Top picks.
    pub vibe: VibeKind,
}

impl NeverRecommendArgs {
    /// # Errors
    ///
    /// Returns a message for the model if an argument is wrong.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &["book_id", "vibe"])?;
        let vibe = match super::text(args, "vibe")?.as_deref() {
            None | Some("for_you") => VibeKind::Recommendations,
            Some("top_picks") => VibeKind::TopPicks,
            Some(other) => {
                return Err(format!(
                    "`vibe` must be one of {}, not `{other}`.",
                    VIBE_NAMES.join(", ")
                ));
            }
        };
        Ok(Self {
            book: BookId::new(required_id(args, "book_id")?),
            vibe,
        })
    }
}

// ----- schemas -----

fn id_schema() -> Value {
    json!({ "type": "integer", "minimum": 1 })
}

fn changed() -> Value {
    json!({
        "type": "boolean",
        "description": "False when it already was as asked: nothing was sent.",
    })
}

/// One of the reader's lists.
fn list_schema() -> Value {
    object(
        json!({
            "list_id": integer(),
            "name": string(),
            "description": string(),
            "ranked": boolean(),
            "privacy": json!({ "type": "string", "enum": PRIVACY_NAMES }),
            "books_count": integer(),
            "owned_list": json!({ "type": "boolean", "description": "Hardcover's Owned list." }),
        }),
        &["list_id", "name", "ranked", "books_count"],
    )
}

fn goal_schema() -> Value {
    object(
        json!({
            "goal_id": integer(),
            "metric": json!({ "type": "string", "description": "books, pages or hours." }),
            "target": integer(),
            "progress": json!({ "type": "number", "description": "So far, in the metric's unit." }),
            "start": string(),
            "end": string(),
            "description": string(),
        }),
        &["goal_id", "metric", "target", "progress", "start", "end"],
    )
}

fn list_output(with_book: bool) -> Value {
    let mut properties = json!({ "list": list_schema(), "changed": changed() });
    let mut required = vec!["list", "changed"];
    if with_book {
        properties["book_id"] = integer();
        properties["on_list"] = boolean();
        required.extend(["book_id", "on_list"]);
    }
    object(properties, &required)
}

fn goal_output() -> Value {
    object(
        json!({ "goal": goal_schema(), "changed": changed() }),
        &["goal", "changed"],
    )
}

fn follow_output() -> Value {
    object(
        json!({
            "series_id": integer(),
            "name": string(),
            "followed": boolean(),
            "changed": changed(),
        }),
        &["series_id", "followed", "changed"],
    )
}

fn deleted_output(id: &str) -> Value {
    object(
        json!({ id: integer(), "deleted": boolean() }),
        &[id, "deleted"],
    )
}

pub(super) fn tools() -> Vec<Tool> {
    let follow_input = input(json!({ "series_id": id_schema() }), &["series_id"]);
    let list_book_input = input(
        json!({ "list_id": id_schema(), "book_id": id_schema() }),
        &["list_id", "book_id"],
    );
    vec![
        Tool {
            name: "follow_series",
            title: "Follow a series",
            description: "Follows a series on Hardcover, so Hardcover Desktop's Series page \
                tracks it and Home suggests its next book and shows its coming releases.",
            input_schema: follow_input.clone(),
            output_schema: follow_output(),
            annotations: write(false, true),
            scopes: &[READ_SOCIAL, WRITE_SOCIAL],
            timeout: WRITE_TIMEOUT,
            validate: |a| series_only(a).map(|_| ()),
        },
        Tool {
            name: "unfollow_series",
            title: "Unfollow a series",
            description: "Stops following a series: it leaves the Series page and Home. The \
                books stay in the library.",
            input_schema: follow_input,
            output_schema: follow_output(),
            annotations: write(false, true),
            scopes: &[READ_SOCIAL, WRITE_SOCIAL],
            timeout: WRITE_TIMEOUT,
            validate: |a| series_only(a).map(|_| ()),
        },
        Tool {
            name: "add_to_list",
            title: "Add a book to a list",
            description: "Puts a book on one of the reader's lists (a `list_id` from lists). \
                For the Owned list, use set_owned.",
            input_schema: list_book_input.clone(),
            output_schema: list_output(true),
            annotations: write(false, true),
            scopes: &[READ_LISTS, WRITE_LISTS, READ_CATALOG],
            timeout: WRITE_TIMEOUT,
            validate: |a| ListBookArgs::parse(a).map(|_| ()),
        },
        Tool {
            name: "remove_from_list",
            title: "Take a book off a list",
            description: "Takes a book off one of the reader's lists (every edition of it \
                there). The reader can undo it from the app's notification; when that couldn't \
                put it back as it was (several editions there, or its place on a ranked list \
                not known), they are asked in Hardcover Desktop's window first, and if they \
                decline, nothing changes and the call fails saying so. For the Owned list, use \
                set_owned.",
            input_schema: list_book_input,
            output_schema: list_output(true),
            annotations: write(true, true),
            scopes: &[READ_LISTS, WRITE_LISTS, READ_CATALOG],
            timeout: WRITE_TIMEOUT,
            validate: |a| ListBookArgs::parse(a).map(|_| ()),
        },
        Tool {
            name: "create_list",
            title: "Create a list",
            description: "Creates a list of the reader's. `ranked` lists keep their books in \
                order; `privacy` is public, followers_only or private (left out: the \
                account's default).",
            input_schema: input(
                json!({
                    "name": string(),
                    "description": string(),
                    "ranked": boolean(),
                    "privacy": json!({ "type": "string", "enum": PRIVACY_NAMES }),
                }),
                &["name"],
            ),
            output_schema: list_output(false),
            annotations: write(false, false),
            scopes: &[READ_LISTS, WRITE_LISTS],
            timeout: WRITE_TIMEOUT,
            validate: |a| NewListArgs::parse(a).map(|_| ()),
        },
        Tool {
            name: "update_list",
            title: "Change a list",
            description: "Changes a list's name, description (empty clears it), ranking or \
                privacy; what is left out stays. The Owned list can't be changed.",
            input_schema: input(
                json!({
                    "list_id": id_schema(),
                    "name": string(),
                    "description": string(),
                    "ranked": boolean(),
                    "privacy": json!({ "type": "string", "enum": PRIVACY_NAMES }),
                }),
                &["list_id"],
            ),
            output_schema: list_output(false),
            annotations: write(false, true),
            scopes: &[READ_LISTS, WRITE_LISTS],
            timeout: WRITE_TIMEOUT,
            validate: |a| ListEditArgs::parse(a).map(|_| ()),
        },
        Tool {
            name: "set_owned",
            title: "Mark a book owned",
            description: "Puts a book in the library on the reader's Owned list (`owned`: true, \
                as the entry's edition, which needs one) or takes every edition of it off \
                (false). Hardcover shows adding one in the reader's activity, so the reader is \
                asked in Hardcover Desktop's window first, as they are when taking off more \
                than the entry's own edition; if they decline, nothing changes and the call \
                fails saying so. Taking off the entry's own edition alone can be undone from \
                the app's notification.",
            input_schema: input(
                json!({ "book_id": id_schema(), "owned": boolean() }),
                &["book_id", "owned"],
            ),
            output_schema: object(
                json!({ "book_id": integer(), "owned": boolean(), "changed": changed() }),
                &["book_id", "owned", "changed"],
            ),
            annotations: write(true, true),
            // Adding needs write:library, taking off write:lists: checked by
            // direction.
            scopes: &[READ_LIBRARY, READ_LISTS],
            timeout: CONFIRM_TIMEOUT,
            validate: |a| OwnedArgs::parse(a).map(|_| ()),
        },
        Tool {
            name: "create_goal",
            title: "Create a reading goal",
            description: "Creates a reading goal: `target` books (or pages, or hours, by \
                `metric`) between `start` and `end`, which default to this calendar year, or \
                to the calendar year of the one given (an `end` on Jan 1 alone ends the year \
                before it, as Hardcover dates its year goals Jan 1 to Jan 1). `end` must be after \
                `start`. Hardcover counts progress itself as the reader reads.",
            input_schema: input(
                json!({
                    "metric": json!({ "type": "string", "enum": METRIC_NAMES, "default": "books" }),
                    "target": json!({ "type": "integer", "minimum": 1 }),
                    "start": json!({ "type": "string", "description": "A day, YYYY-MM-DD." }),
                    "end": json!({ "type": "string", "description": "A day, YYYY-MM-DD." }),
                }),
                &["target"],
            ),
            output_schema: goal_output(),
            annotations: write(false, false),
            scopes: &[READ_GOALS, WRITE_GOALS],
            timeout: WRITE_TIMEOUT,
            validate: |a| NewGoalArgs::parse(a).map(|_| ()),
        },
        Tool {
            name: "update_goal",
            title: "Change a reading goal's target",
            description: "Sets a reading goal's target, in its own metric.",
            input_schema: input(
                json!({
                    "goal_id": id_schema(),
                    "target": json!({ "type": "integer", "minimum": 1 }),
                }),
                &["goal_id", "target"],
            ),
            output_schema: goal_output(),
            annotations: write(false, true),
            scopes: &[READ_GOALS, WRITE_GOALS],
            timeout: WRITE_TIMEOUT,
            validate: |a| GoalTargetArgs::parse(a).map(|_| ()),
        },
        Tool {
            name: "delete_list",
            title: "Delete a list",
            description: asks!(
                "Deletes one of the reader's lists from Hardcover. Its books stay in the \
                 library. The Owned list can't be deleted.",
            ),
            input_schema: input(json!({ "list_id": id_schema() }), &["list_id"]),
            output_schema: deleted_output("list_id"),
            annotations: write(true, true),
            scopes: &[READ_LISTS, WRITE_LISTS],
            timeout: CONFIRM_TIMEOUT,
            validate: |a| list_only(a).map(|_| ()),
        },
        Tool {
            name: "delete_goal",
            title: "Delete a reading goal",
            description: asks!(
                "Deletes a reading goal from Hardcover. The books and reading dates stay.",
            ),
            input_schema: input(json!({ "goal_id": id_schema() }), &["goal_id"]),
            output_schema: deleted_output("goal_id"),
            annotations: write(true, true),
            scopes: &[READ_GOALS, WRITE_GOALS],
            timeout: CONFIRM_TIMEOUT,
            validate: |a| goal_only(a).map(|_| ()),
        },
        Tool {
            name: "never_recommend",
            title: "Never recommend a book",
            description: asks!(
                "Tells Hardcover never to recommend a book again, from the reader's For you \
                 (`vibe`: for_you, the default) or Top picks (top_picks) recommendations. It \
                 can't be undone from Hardcover Desktop.",
            ),
            input_schema: input(
                json!({
                    "book_id": id_schema(),
                    "vibe": json!({ "type": "string", "enum": VIBE_NAMES, "default": "for_you" }),
                }),
                &["book_id"],
            ),
            output_schema: object(
                json!({
                    "book_id": integer(),
                    "vibe": json!({ "type": "string", "enum": VIBE_NAMES }),
                    "excluded": boolean(),
                }),
                &["book_id", "vibe", "excluded"],
            ),
            annotations: write(true, true),
            scopes: &[READ_VIBES, WRITE_VIBES, READ_CATALOG],
            timeout: CONFIRM_TIMEOUT,
            validate: |a| NeverRecommendArgs::parse(a).map(|_| ()),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        let Value::Object(map) = value else {
            unreachable!()
        };
        map
    }

    #[test]
    fn a_list_edit_needs_a_change() {
        assert!(ListEditArgs::parse(&args(json!({ "list_id": 1 }))).is_err());
        let edit = ListEditArgs::parse(&args(json!({ "list_id": 1, "description": "" }))).unwrap();
        assert_eq!(edit.description.as_deref(), Some(""));
        assert!(ListEditArgs::parse(&args(json!({ "list_id": 1, "name": " " }))).is_err());
    }

    #[test]
    fn a_goal_defaults_to_books_and_checks_its_dates() {
        let goal = NewGoalArgs::parse(&args(json!({ "target": 24 }))).unwrap();
        assert_eq!(goal.metric, GoalMetric::Books);
        assert!(NewGoalArgs::parse(&args(json!({ "target": 0 }))).is_err());
        assert!(
            NewGoalArgs::parse(&args(
                json!({ "target": 2, "start": "2026-05-01", "end": "2026-01-01" })
            ))
            .is_err()
        );
    }
}
