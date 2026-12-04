//! The content of one row in a collection (`hardcover-design`, Rows → List
//! row and Catalogue row), inside the `ListItem` that `ui::ListRow` styles.
//! Shared by the shelves, search, Discover, list pages and the series and
//! author pages.
//!
//! - an sm cover (an author's avatar, a series' icon, in the same 32 wide
//!   slot, so the text keeps its spine);
//! - the title in `body-strong` and the author or facts in `body` muted,
//!   both one line and truncated;
//! - the trailing lane: on a shelf, 48 wide and kept when empty, with
//!   tabular caption figures (progress over a 2 px meter, the reader's own
//!   rating with its gold star, a release year); in a catalogue, the
//!   `StatusChip` (its icon alone in a narrow list, [`BookRow::compact`]).
//!   The figures turn from `fg-muted` to `fg` on the selected row.
//! - on an assistant's page, why the book is there under the author, a
//!   muted caption of at most two lines ([`BookRow::reason`]); every row of
//!   such a list keeps the room its longest reason needs ([`reason_lines`]:
//!   one line when each fits on one), so the rows are one height.

use gpui_kit::component::{Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, FontFallbacks, IntoElement, ParentElement as _, Pixels, RenderOnce,
    SharedString, Styled as _, TextRun, Window, canvas, div, font, px,
};
use hardcover_core::{BookSummary, LibraryEntry, ReadingStatus};
use std::cell::Cell;
use std::fmt::Write as _;
use std::rc::Rc;

use crate::bidi::WrappingText;
use crate::chip::{StatusChip, StatusIconChip};
use crate::cover::{Cover, CoverSize};
use crate::design::{TypeRole, TypeRoles as _, colors};
use crate::format::{authors_text, progress_summary, rating_text};
use crate::ui::{Avatar, Lane, Meter, SkeletonRow};

/// What the trailing lane shows.
#[derive(Clone)]
pub enum Trailing {
    /// Nothing in a shelf row's lane, which it keeps.
    Empty,
    /// Reading progress: "66%" over a 2 px meter, or "p. 12" alone when the
    /// book's length is unknown. `id` keys the meter.
    Progress {
        id: u64,
        text: SharedString,
        percent: Option<f32>,
    },
    /// The reader's own rating, with the gold star.
    Rating(SharedString),
    /// A year: when a Want to read book came out.
    Year(i32),
    /// A catalogue book's library status.
    Status(ReadingStatus),
    /// No lane: a catalogue book not in the library, an author, a series.
    None,
}

/// What leads the row.
#[derive(Clone, Copy)]
enum Lead {
    Book,
    /// A person: their photo or initials, in a circle.
    Person,
    /// A series: its icon in the cover's slot.
    Series,
}

#[derive(IntoElement)]
pub struct BookRow {
    title: SharedString,
    secondary: SharedString,
    image_url: Option<String>,
    lead: Lead,
    trailing: Trailing,
    selected: bool,
    compact: bool,
    /// Why the book is here, and the lines the row keeps for it.
    reason: Option<SharedString>,
    reason_lines: usize,
    /// Told the reason's width as the row is laid out.
    reason_width: Option<Rc<Cell<Option<Pixels>>>>,
}

/// Lines a [`BookRow::reason`] takes at most.
pub const REASON_LINES: usize = 2;

impl BookRow {
    /// A row on a library shelf.
    pub fn for_entry(entry: &LibraryEntry) -> Self {
        let trailing = match entry.status {
            ReadingStatus::CurrentlyReading | ReadingStatus::Paused => {
                let progress = progress_summary(entry);
                progress
                    .short_text()
                    .map_or(Trailing::Empty, |text| Trailing::Progress {
                        id: entry.user_book_id.get().cast_unsigned(),
                        text: text.into(),
                        percent: progress.percent,
                    })
            }
            ReadingStatus::Read => entry
                .rating
                .map_or(Trailing::Empty, |r| Trailing::Rating(rating_text(r).into())),
            ReadingStatus::WantToRead => entry
                .book
                .release_year
                .map_or(Trailing::Empty, Trailing::Year),
            ReadingStatus::DidNotFinish | ReadingStatus::Ignored => Trailing::Empty,
        };
        Self {
            title: entry.book.title.clone().into(),
            secondary: authors_text(&entry.book.authors).into(),
            image_url: entry.cover().map(|c| c.url.clone()),
            lead: Lead::Book,
            trailing,
            selected: false,
            compact: false,
            reason: None,
            reason_lines: 0,
            reason_width: None,
        }
    }

    /// A search result, with its library status when the book is shelved.
    pub fn for_search_result(book: &BookSummary, status: Option<ReadingStatus>) -> Self {
        let mut secondary = authors_text(&book.authors);
        if let Some(year) = book.release_year {
            write!(secondary, " · {year}").expect("writing to a String");
        }
        Self::for_catalog(book, secondary, status)
    }

    /// A book on a catalogue page (Discover, a series, an author, a list):
    /// `details` is its secondary line, with its library status when shelved.
    pub fn for_catalog(
        book: &BookSummary,
        details: impl Into<SharedString>,
        status: Option<ReadingStatus>,
    ) -> Self {
        Self {
            title: book.title.clone().into(),
            secondary: details.into(),
            image_url: book.cover.as_ref().map(|c| c.url.clone()),
            lead: Lead::Book,
            trailing: status.map_or(Trailing::None, Trailing::Status),
            selected: false,
            compact: false,
            reason: None,
            reason_lines: 0,
            reason_width: None,
        }
    }

    /// An author in search results: their photo, else their initials.
    pub fn for_author(
        name: impl Into<SharedString>,
        details: impl Into<SharedString>,
        photo_url: Option<String>,
    ) -> Self {
        Self {
            title: name.into(),
            secondary: details.into(),
            image_url: photo_url,
            lead: Lead::Person,
            trailing: Trailing::None,
            selected: false,
            compact: false,
            reason: None,
            reason_lines: 0,
            reason_width: None,
        }
    }

    /// A series in search results.
    pub fn for_series(name: impl Into<SharedString>, details: impl Into<SharedString>) -> Self {
        Self {
            title: name.into(),
            secondary: details.into(),
            image_url: None,
            lead: Lead::Series,
            trailing: Trailing::None,
            selected: false,
            compact: false,
            reason: None,
            reason_lines: 0,
            reason_width: None,
        }
    }

    /// Whether the row is the selected one: its figures turn to ink.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Why the book is in the list (an assistant's page): a muted caption
    /// under the author, cut to `lines` lines (at most [`REASON_LINES`]).
    /// The row keeps those lines even without a reason, so every row of
    /// the list is the same height (the kit's list measures one row for
    /// all): the list gives each row the lines its longest reason needs
    /// ([`reason_lines`]).
    pub fn reason(mut self, reason: Option<SharedString>, lines: usize) -> Self {
        let lines = lines.min(REASON_LINES);
        self.reason_lines = if reason.is_some() {
            lines.max(1)
        } else {
            lines
        };
        self.reason = reason;
        self
    }

    /// Records the reason's width in `width` as the row is laid out, and
    /// draws again on the next frame when it changed, so [`reason_lines`]
    /// follows the list's width.
    pub fn measure_reason(mut self, width: Rc<Cell<Option<Pixels>>>) -> Self {
        self.reason_width = Some(width);
        self
    }

    /// In a narrow list the `StatusChip` shrinks to its icon, so the title
    /// keeps its room ("As the window narrows": collapse secondary labels).
    pub fn compact(mut self, compact: bool) -> Self {
        self.compact = compact;
        self
    }
}

impl RenderOnce for BookRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = colors(cx);
        let figures = if self.selected {
            colors.fg
        } else {
            colors.fg_muted
        };
        let lead: AnyElement = match self.lead {
            Lead::Book => Cover::new(CoverSize::Sm, self.title.clone())
                .thumbnail(self.image_url)
                .into_any_element(),
            Lead::Person => Avatar::new(self.title.clone())
                .image(self.image_url)
                .into_any_element(),
            Lead::Series => div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .w(CoverSize::Sm.width())
                .h(CoverSize::Sm.height())
                .child(Icon::new(IconName::GalleryVerticalEnd).text_color(colors.fg_muted))
                .into_any_element(),
        };
        let figure = || div().caption(cx).tabular().text_color(figures);
        let lane: Option<AnyElement> = match self.trailing {
            Trailing::None => None,
            Trailing::Empty => Some(Lane::trailing().into_any_element()),
            Trailing::Progress { id, text, percent } => Some(
                Lane::trailing()
                    .stacked()
                    .child(figure().child(text))
                    .children(percent.map(|percent| {
                        Meter::new(("row-progress", id), percent, "Reading progress")
                            .thin()
                            .w_full()
                    }))
                    .into_any_element(),
            ),
            Trailing::Rating(text) => Some(
                Lane::trailing()
                    .child(
                        h_flex()
                            .gap_1()
                            // Gold: the reader's own rating, as on the book page.
                            .child(crate::star::icon().xsmall().text_color(colors.gold))
                            .child(figure().child(text)),
                    )
                    .into_any_element(),
            ),
            Trailing::Year(year) => Some(
                Lane::trailing()
                    .child(figure().child(year.to_string()))
                    .into_any_element(),
            ),
            Trailing::Status(status) if self.compact => {
                Some(Lane::fit().child(StatusIconChip(status)).into_any_element())
            }
            Trailing::Status(status) => {
                Some(Lane::fit().child(StatusChip(status)).into_any_element())
            }
        };
        let lines = self.reason_lines;
        #[expect(clippy::cast_precision_loss, reason = "two lines at most")]
        let reason_height = TypeRole::Caption.line_height() * lines as f32;
        let reason = (lines > 0).then(|| {
            let measure = self.reason_width.map(|cell| {
                canvas(
                    move |bounds, window, _| {
                        let width = bounds.size.width;
                        if cell.get() != Some(width) {
                            cell.set(Some(width));
                            crate::ui::refresh_after_draw(window);
                        }
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .inset_0()
            });
            div()
                .relative()
                .caption(cx)
                .h(reason_height)
                .overflow_hidden()
                .children(measure)
                .children(
                    self.reason
                        .map(|reason| WrappingText::new(reason).line_clamp(lines)),
                )
        });
        // A row with a reason is taller than its cover: the cover stays at
        // the top, beside the title.
        let row = if lines > 0 {
            h_flex().items_start()
        } else {
            h_flex()
        };
        row.w_full()
            .gap_3()
            .child(lead)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().body_strong().truncate().child(self.title))
                    .child(
                        div()
                            .body()
                            .text_color(colors.fg_muted)
                            .truncate()
                            .child(self.secondary),
                    )
                    .children(reason),
            )
            .children(lane)
    }
}

/// The lines a list's rows keep for their reasons: none when no book has
/// one, one when each fits on a line `width` wide, else [`REASON_LINES`]
/// (also while the width isn't known yet: a row is never cut short).
pub fn reason_lines<'a>(
    reasons: impl IntoIterator<Item = &'a SharedString>,
    width: Option<Pixels>,
    window: &Window,
) -> usize {
    let mut reasons = reasons.into_iter().peekable();
    if reasons.peek().is_none() {
        return 0;
    }
    let Some(width) = width else {
        return REASON_LINES;
    };
    // A pixel to spare for rounding.
    let room = width - px(1.);
    if reasons.all(|reason| caption_width(reason, window) <= room) {
        1
    } else {
        REASON_LINES
    }
}

/// How wide `text` is set on one line in the caption role, Persian and
/// Arabic in Vazirmatn as `WrappingText` sets them.
fn caption_width(text: &SharedString, window: &Window) -> Pixels {
    let rem = window.rem_size();
    let (size_px, _) = TypeRole::Caption.scale();
    let mut font = font(TypeRole::Caption.family().name());
    font.weight = TypeRole::Caption.weight();
    font.fallbacks = Some(FontFallbacks::from_fonts(vec![
        crate::fonts::VAZIRMATN.to_owned(),
    ]));
    let run = TextRun {
        len: text.len(),
        font,
        color: gpui_kit::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(text.clone(), rem * (size_px / 16.), &[run], None)
        .width
}

/// A collection's rows while it loads: skeleton rows at the list's 8 inset,
/// 2 apart, in place of the kit's spinner.
pub fn loading_rows() -> impl IntoElement {
    v_flex()
        .w_full()
        .p_2()
        .gap_0p5()
        .children((0..6).map(|_| SkeletonRow::new()))
}

#[cfg(test)]
mod tests {
    use gpui_kit::{SharedString, TestAppContext, px};

    use super::{REASON_LINES, reason_lines};

    #[gpui_kit::test]
    fn a_list_keeps_the_lines_its_longest_reason_needs(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let short: SharedString = "Funny survival on Mars.".into();
        let long: SharedString = "Long, dense and rewarding when you want a challenge for a \
            whole month or more of reading time."
            .into();
        cx.update(|window, _| {
            let none: [&SharedString; 0] = [];
            assert_eq!(reason_lines(none, Some(px(400.)), window), 0, "no reasons");
            assert_eq!(
                reason_lines([&short], None, window),
                REASON_LINES,
                "until the width is known"
            );
            let one_line = super::caption_width(&long, window) + px(2.);
            assert_eq!(reason_lines([&short, &long], Some(one_line), window), 1);
            let narrow = super::caption_width(&long, window) - px(2.);
            assert!(narrow > super::caption_width(&short, window));
            assert_eq!(
                reason_lines([&short, &long], Some(narrow), window),
                REASON_LINES,
                "the long one wraps"
            );
            assert_eq!(reason_lines([&short], Some(narrow), window), 1);
        });
    }
}
