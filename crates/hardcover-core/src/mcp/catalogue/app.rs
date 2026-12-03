//! The app itself: `open_in_app`.

use std::time::Duration;

use serde_json::{Map, Value, json};

use super::parts::{integer, string};
use super::{Annotations, Tool, fields, id, input, object};
use crate::{AuthorId, BookId, ListId, SeriesId};

/// What `open_in_app` shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenTarget {
    Book(BookId),
    Series(SeriesId),
    Author(AuthorId),
    List(ListId),
}

impl OpenTarget {
    const FIELDS: [&'static str; 4] = ["book_id", "series_id", "author_id", "list_id"];

    /// # Errors
    ///
    /// Returns a message for the model unless exactly one id is given.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &Self::FIELDS)?;
        let mut given = Vec::new();
        for name in Self::FIELDS {
            if let Some(value) = id(args, name)? {
                given.push((name, value));
            }
        }
        match given.as_slice() {
            [("book_id", n)] => Ok(Self::Book(BookId::new(*n))),
            [("series_id", n)] => Ok(Self::Series(SeriesId::new(*n))),
            [("author_id", n)] => Ok(Self::Author(AuthorId::new(*n))),
            [("list_id", n)] => Ok(Self::List(ListId::new(*n))),
            _ => Err("Give exactly one of book_id, series_id, author_id or list_id.".into()),
        }
    }
}

fn validate(args: &Map<String, Value>) -> Result<(), String> {
    OpenTarget::parse(args).map(|_| ())
}

pub(super) fn tools() -> Vec<Tool> {
    vec![Tool {
        name: "open_in_app",
        title: "Open in Hardcover Desktop",
        description: "Shows a book, series, author or one of the reader's lists in the \
            Hardcover Desktop window and brings the window forward, so the reader can see \
            what you mean. Give exactly one id. Changes nothing in the library.",
        input_schema: input(
            json!({
                "book_id": json!({ "type": "integer", "minimum": 1 }),
                "series_id": json!({ "type": "integer", "minimum": 1 }),
                "author_id": json!({ "type": "integer", "minimum": 1 }),
                "list_id": json!({ "type": "integer", "minimum": 1 }),
            }),
            &[],
        ),
        output_schema: object(
            json!({
                "opened": json!({ "type": "string", "enum": ["book", "series", "author", "list"] }),
                "id": integer(),
                "title": string(),
            }),
            &["opened", "id"],
        ),
        annotations: Annotations {
            read_only: false,
            destructive: false,
            idempotent: true,
            open_world: false,
        },
        scopes: &[],
        timeout: Duration::from_secs(30),
        validate,
    }]
}
