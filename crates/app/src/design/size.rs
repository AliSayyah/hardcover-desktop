//! The named sizes (`hardcover-design`, Tokens → Frames and sizes), in rems
//! at the system's 16 px rem. Use a GPUI helper where one exists for the
//! step (`h_8`, `w_96`) and these where the size has a name of its own.
//! Cover sizes are [`crate::cover::CoverSize`].

use gpui_kit::{Pixels, Rems, px, rems};

/// A control: button, input, select, nav row, menu item (32; `h_8`).
pub const CONTROL: Rems = rems(2.);
/// A small control, inside a row, panel or rail (24; `h_6`).
pub const CONTROL_SMALL: Rems = rems(1.5);
/// A chip (20; `h_5`).
pub const CHIP: Rems = rems(1.25);
/// A tall row: the brand, the sidebar goal (40; `h_10`).
pub const ROW_TALL: Rems = rems(2.5);
/// The object bar over a book or page: its tools, Back (56).
pub const OBJECT_BAR: Rems = rems(3.5);

/// The sidebar (240).
pub const SIDEBAR: Rems = rems(15.);
/// From a nav row's leading edge to its label: the 8 padding, the 16 icon
/// and the 8 gap (the sidebar's label spine).
pub const NAV_LABEL_INSET: Rems = rems(2.);
/// The shelf list, by default; it is resizable (384; `w_96`).
pub const LIST: Rems = rems(24.);
/// The narrowest the shelf or search list gets (272): its header's filter
/// at [`FILTER_MIN`] beside a small select, 8 apart, inside the 16 inset.
/// With [`PANE_MIN`] and the sidebar it fills the 800 px minimum window.
pub const LIST_MIN: Rems = rems(17.);
/// The widest the shelf or search list gets (640).
pub const LIST_MAX: Rems = rems(40.);
/// The narrowest the book pane beside a list gets (288): Details' key
/// column beside a small select.
pub const PANE_MIN: Rems = rems(18.);
/// The least a filter field keeps when its row narrows (104): the sort
/// beside it gives way first, down to [`SELECT_SMALL`].
pub const FILTER_MIN: Rems = rems(6.5);
/// The rail on Home and the full book page (272).
pub const RAIL: Rems = rems(17.);
/// The key column of a property list (96; `w_24`).
pub const KEY: Rems = rems(6.);
/// The key column of a property list in a rail (72).
pub const KEY_IN_RAIL: Rems = rems(4.5);
/// A select (168).
pub const SELECT: Rems = rems(10.5);
/// A small select (128; `w_32`).
pub const SELECT_SMALL: Rems = rems(8.);
/// A field for a number: a page, a time, a percentage (128).
pub const FIELD_NUMBER: Rems = rems(8.);
/// The widest a date field gets (224).
pub const FIELD_DATE_MAX: Rems = rems(14.);
/// The app's icon in About (64).
pub const APP_ICON: Rems = rems(4.);
/// Below this width (360) a book list's status chips show only their icon:
/// the widest ("Currently reading") would leave a title too little room.
pub const LIST_COMPACT_BELOW: Rems = rems(22.5);
/// A list row's trailing lane, kept even when empty (48; `w_12`).
pub const TRAILING_LANE: Rems = rems(3.);
/// An upcoming row's action lane, kept either way (136).
pub const ACTION_LANE: Rems = rems(8.5);
/// A series row's next-step lane, kept on every row so the lanes line up
/// (240).
pub const NEXT_LANE: Rems = rems(15.);
/// Between a series row's body and its next-step lane (24).
pub const NEXT_LANE_GAP: Rems = rems(1.5);
/// Between the books of a series strip (8).
pub const STRIP_GAP: Rems = rems(0.5);
/// Between the lines of a series strip opened in full (16).
pub const STRIP_LINE_GAP: Rems = rems(1.);
/// Between a strip book's cover and the ring that marks the series' next
/// book; every cover keeps the room, ringed or not (2).
pub const STRIP_RING_INSET: Rems = rems(0.125);
/// The ring round the series' next book in a strip (2, `accent`). Like a
/// focus ring, it stays 1:1 with the device's pixels.
pub const STRIP_RING: Pixels = px(2.);

/// A meter with words beside it (6).
pub const METER: Rems = rems(0.375);
/// A meter inside a row (2).
pub const METER_THIN: Rems = rems(0.125);
/// The widest a meter gets (400).
pub const METER_MAX: Rems = rems(25.);
/// A meter in a row (160).
pub const METER_IN_ROW: Rems = rems(10.);
/// The goal meter's pace tick: 2 wide, 3 proud of the meter on each side.
pub const PACE_TICK_WIDTH: Pixels = px(2.);
pub const PACE_TICK_OVERHANG: Pixels = px(3.);

/// A page's inset (32; `p_8`).
pub const PAGE_INSET: Rems = rems(2.);
/// The narrowest a page's main column gets beside its rail (400): a lead
/// book's xl cover with its title and buttons, or a row's cover, text and
/// actions. Narrower, the rail folds under it.
pub const MAIN_MIN: Rems = rems(25.);
/// The narrowest a book header's info column gets beside the cover (192).
pub const HEADER_INFO_MIN: Rems = rems(12.);
/// The widest Back's label gets in the object bar (320).
pub const BACK_LABEL_MAX: Rems = rems(20.);
/// The book pane's inset (24; `px_6`).
pub const PANE_INSET: Rems = rems(1.5);
/// A catalogue page's list beside the book pane (704): the [`PROSE`]
/// measure and the page's inset on both sides, so a series' or an author's
/// description keeps its measure while the pane takes the rest.
pub const PAGE_BESIDE_PANE: Rems = rems(PROSE.0 + 2. * PAGE_INSET.0);
/// The narrowest book pane beside a catalogue page's list (392): its header
/// keeps the xl cover beside the info column at [`HEADER_INFO_MIN`], 24
/// apart, inside the pane's inset (24 + 128 + 24 + 192 + 24). Narrower, the
/// header would wrap under the cover, so the page keeps opening the full
/// book page instead.
pub const PANE_BESIDE_PAGE_MIN: Rems = rems(2. * PANE_INSET.0 + 8. + 1.5 + HEADER_INFO_MIN.0);
/// The least room a page keeps for its list under a header that scrolls
/// (224): three rows and the list's foot.
pub const PAGE_LIST_MIN: Rems = rems(14.);

/// A chart on a page (192).
pub const CHART: Rems = rems(12.);
/// A short chart on a page, such as a rating spread (160).
pub const CHART_SHORT: Rems = rems(10.);
/// The widest a chart's bar gets (48): a chart fills its column, and past
/// this its bars stay bars, with more paper between them.
pub const CHART_BAR_MAX: Rems = rems(3.);
/// The least room a year gets in Stats' Finished per year (64): a wider
/// chart shows more years, when the library has them.
pub const CHART_YEAR_MIN: Rems = rems(4.);
/// Bar rows at their widest (600): a name, a meter of at most
/// [`METER_MAX`], the count and the share (`ui::BarRows`: Stats' genres,
/// moods and formats).
pub const BAR_ROWS: Rems = rems(37.5);
/// A bar row's name, before its meter (152).
pub const BAR_NAME: Rems = rems(9.5);
/// A bar row's share, after its count (40): "100%".
pub const SHARE_LANE: Rems = rems(2.5);
/// Two lists of a Stats section (genres and moods) sit side by side when
/// each gets this (320), 32 apart; narrower, one under the other.
pub const STATS_PAIR_MIN: Rems = SIDE_MIN;
/// A headline figure's column at its narrowest (160): Stats' figures, four
/// to a row at the page's width and two in a narrow window.
pub const FIGURE: Rems = rems(10.);

// ----- Wide windows: rows and panels fill the width; reading text keeps its measure -----

/// The narrowest a content column gets beside another (448): two of them
/// and the [`RAIL`] need a 1536 window, so the 1200 default keeps two
/// columns. [`MAIN_MIN`] is too tight here: the lead book's buttons overrun
/// it, and an upcoming row's title has little room beside its date and lane.
pub const WIDE_COLUMN_MIN: Rems = rems(28.);
/// The narrowest a column of Stats' sections gets beside another (544):
/// Stats splits into two columns only when both get this, which a 1200
/// window (896 of content) never does. Each column fills its half.
pub const CHART_COLUMN_MIN: Rems = rems(34.);

/// The widest prose and readers' words get (640).
pub const PROSE: Rems = rems(40.);
/// The narrowest the side column beside a book's text gets (320): its tags
/// and a row of three lg similar covers. The book's blocks split into the
/// text at [`PROSE`] and this side column, 32 apart, only when the main
/// column holds both (992: the full page in a 1600 window); narrower, they
/// stay in one column.
pub const SIDE_MIN: Rems = rems(20.);
/// The widest an empty state's sentence gets (288; `w_72`).
pub const EMPTY_TEXT: Rems = rems(18.);

/// A menu's reason row (288): why its items are disabled ("… no
/// permission …"), wrapped at this width. The kit's menu labels don't wrap.
pub const MENU_REASON: Rems = rems(18.);

/// A short number field: a reading goal's target (112).
pub const NUMBER_FIELD: Rems = rems(7.);
/// The tallest a list inside a dialog gets: the edition picker's (384).
pub const DIALOG_LIST_MAX: Rems = rems(24.);
/// The tallest the goal dialog's finished books get (184): five full rows with
/// `xs` covers (5 × 30 + 4 × 8 = 182), leaving row six cleanly below the fold.
pub const DIALOG_PEEK_LIST_MAX: Rems = rems(11.5);
/// The tallest the release notes get in the update dialog (288).
pub const DIALOG_NOTES_MAX: Rems = rems(18.);

/// A dialog that confirms (24 rem).
pub const DIALOG_CONFIRM: Rems = rems(24.);
/// A dialog with a form (30 rem).
pub const DIALOG_FORM: Rems = rems(30.);
/// The kit dialog's own side padding (16 px, not scaled with the rem): a
/// body that scrolls itself to its edges (Settings) puts it back inside, so
/// its content lines up with the dialog's title at every interface scale.
pub const DIALOG_KIT_INSET: Pixels = px(16.);
/// A theme tile's miniature of the app (84 high; Settings).
pub const THEME_ART: Rems = rems(5.25);

/// The Votes popover's width (`hardcover-design`, Frames and sizes).
pub const VOTES_POPOVER: Rems = rems(22.5);
/// A mood's name in the Votes popover, before its meter.
pub const VOTES_NAME: Rems = rems(6.);
/// A mood's votes in the Votes popover, after its meter.
pub const VOTES_COUNT: Rems = rems(3.);
/// Room the Votes popover leaves the window when it is too short for it,
/// so it scrolls inside.
pub const POPOVER_MARGIN: Rems = rems(4.);

/// The 1 px hairline.
pub const HAIRLINE: Pixels = px(1.);
/// The focus ring drawn outside a focused row, text or component of the
/// app's own (2; `ring`). The kit's controls draw theirs at 3: its width is
/// private to the kit (Kit limits).
pub const FOCUS_RING: Pixels = px(2.);
/// The ring the kit's own controls draw (3), wider than [`FOCUS_RING`].
pub const KIT_FOCUS_RING: Pixels = px(3.);
/// The 1 px accent edge of a focused control or row.
pub const FOCUS_EDGE: Pixels = px(1.);

/// An avatar beside a review or in the sidebar (32; `size_8`).
pub const AVATAR: Rems = rems(2.);
/// A person's avatar where a book has its cover (an author's page; 128).
pub const AVATAR_LARGE: Rems = rems(8.);
