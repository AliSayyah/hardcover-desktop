//! When each cover was last drawn, at each size: what orders the download
//! and decode queues (the cover drawn most recently goes first), and what
//! picks the loaded covers to release once there are more than a budget.
//!
//! Views stamp a cover each time they draw it (`cover_pipeline::draw`).
//! A view that sits still doesn't draw again, so an old stamp doesn't mean
//! a cover is off screen: covers are released by rank, past a budget far
//! above a screenful, never by age.

use std::collections::HashMap;

/// A cover asset key: its URL plus the exact physical pixel box it was
/// decoded for, so GPUI's un-mipmapped sampler blits 1:1 on every monitor
/// scale.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CoverKey {
    pub url: String,
    pub width: u32,
    pub height: u32,
}

impl CoverKey {
    pub(crate) fn new(url: impl Into<String>, width: u32, height: u32) -> Self {
        Self {
            url: url.into(),
            width,
            height,
        }
    }

    pub(crate) fn file(url: impl Into<String>) -> Self {
        Self::new(url, 0, 0)
    }
}

/// A size class a cover is loaded in, one GPUI asset type each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// xs and sm covers, md avatars.
    Thumbnail,
    /// md and lg covers, the xl avatar.
    Medium,
    /// The book pane's / page's / Home lead's detail cover, released by the
    /// view itself.
    Detail,
    /// The file, undecoded: an SVG avatar.
    File,
}

impl Kind {
    const ALL: [Self; 4] = [Self::Thumbnail, Self::Medium, Self::Detail, Self::File];

    fn index(self) -> usize {
        self as usize
    }
}

/// How many covers of a kind may stay loaded once they are no longer drawn,
/// and how far past that before any is released.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Budget {
    pub keep: usize,
    pub slack: usize,
}

/// 600 thumbnails and 150 medium covers: many screenfuls, bounded in memory
/// and on the GPU even across monitor scale changes.
pub(crate) const THUMBNAIL_BUDGET: Budget = Budget {
    keep: 600,
    slack: 32,
};
pub(crate) const MEDIUM_BUDGET: Budget = Budget {
    keep: 150,
    slack: 16,
};

/// See the module doc.
#[derive(Debug)]
pub(crate) struct Usage {
    /// Per [`Kind`] (by [`Kind::index`]), when each [`CoverKey`] was last
    /// drawn.
    drawn: [HashMap<CoverKey, u64>; 4],
    /// Latest draw timestamp for each URL across all kinds (O(1) priority
    /// lookup for download/decode queues).
    url_priority: HashMap<String, u64>,
    /// Increases with every stamp.
    clock: u64,
    thumbnails: Budget,
    medium: Budget,
}

impl Default for Usage {
    fn default() -> Self {
        Self::new(THUMBNAIL_BUDGET, MEDIUM_BUDGET)
    }
}

impl Usage {
    pub(crate) fn new(thumbnails: Budget, medium: Budget) -> Self {
        Self {
            drawn: std::array::from_fn(|_| HashMap::new()),
            url_priority: HashMap::new(),
            clock: 0,
            thumbnails,
            medium,
        }
    }

    fn budget(&self, kind: Kind) -> Option<Budget> {
        match kind {
            Kind::Thumbnail => Some(self.thumbnails),
            Kind::Medium => Some(self.medium),
            Kind::Detail | Kind::File => None,
        }
    }

    /// Records that `key` was drawn at `kind` just now. True when that takes
    /// the kind past its budget, so some should be released.
    pub(crate) fn stamp(&mut self, key: CoverKey, kind: Kind) -> bool {
        self.clock += 1;
        let clock = self.clock;
        if let Some(p) = self.url_priority.get_mut(&key.url) {
            *p = clock;
        } else {
            self.url_priority.insert(key.url.clone(), clock);
        }
        let map = &mut self.drawn[kind.index()];
        let new = map.insert(key, clock).is_none();
        let count = map.len();
        new && self.budget(kind).is_some_and(|b| count > b.keep + b.slack)
    }

    /// How much `url` is wanted: when it was last drawn at any size, 0 if
    /// never. Higher goes first.
    pub(crate) fn priority(&self, url: &str) -> u64 {
        self.url_priority.get(url).copied().unwrap_or(0)
    }

    /// Recomputes `url`'s latest timestamp across all remaining drawn keys.
    fn refresh_url_priority(&mut self, url: &str) {
        let latest = self
            .drawn
            .iter()
            .flat_map(|map| map.iter())
            .filter(|(k, _)| k.url == url)
            .map(|(_, &stamp)| stamp)
            .max();
        match latest {
            Some(stamp) => {
                self.url_priority.insert(url.to_owned(), stamp);
            }
            None => {
                self.url_priority.remove(url);
            }
        }
    }

    /// Forgets every loaded size of `url` at `kind` and returns the removed
    /// keys so the caller can drop their GPUI assets and textures.
    pub(crate) fn forget_url(&mut self, url: &str, kind: Kind) -> Vec<CoverKey> {
        let map = &mut self.drawn[kind.index()];
        let keys: Vec<CoverKey> = map.keys().filter(|k| k.url == url).cloned().collect();
        if keys.is_empty() {
            return keys;
        }
        for key in &keys {
            map.remove(key);
        }
        self.refresh_url_priority(url);
        keys
    }

    /// Forgets every loaded size of `url` at every kind, returning them with
    /// their kinds.
    pub(crate) fn forget_all(&mut self, url: &str) -> Vec<(Kind, CoverKey)> {
        let mut removed = Vec::new();
        for kind in Kind::ALL {
            let map = &mut self.drawn[kind.index()];
            let keys: Vec<CoverKey> = map.keys().filter(|k| k.url == url).cloned().collect();
            for key in keys {
                map.remove(&key);
                removed.push((kind, key));
            }
        }
        self.url_priority.remove(url);
        removed
    }

    /// Past `kind`'s budget, the keys drawn least recently at it, down to the
    /// budget's `keep`, forgotten here: the caller releases them.
    pub(crate) fn evict(&mut self, kind: Kind) -> Vec<CoverKey> {
        let Some(budget) = self.budget(kind) else {
            return Vec::new();
        };
        let count = self.drawn[kind.index()].len();
        if count <= budget.keep {
            return Vec::new();
        }
        let mut drawn: Vec<(u64, CoverKey)> = self.drawn[kind.index()]
            .iter()
            .map(|(key, &stamp)| (stamp, key.clone()))
            .collect();
        drawn.sort_unstable_by_key(|(stamp, _)| *stamp);
        let evicted: Vec<CoverKey> = drawn
            .into_iter()
            .take(count - budget.keep)
            .map(|(_, key)| key)
            .collect();
        for key in &evicted {
            self.drawn[kind.index()].remove(key);
        }
        for key in &evicted {
            self.refresh_url_priority(&key.url);
        }
        evicted
    }

    #[cfg(test)]
    pub(crate) fn count(&self, kind: Kind) -> usize {
        self.drawn[kind.index()].len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small() -> Usage {
        Usage::new(Budget { keep: 3, slack: 1 }, Budget { keep: 1, slack: 0 })
    }

    fn key(url: &str) -> CoverKey {
        CoverKey::new(url, 60, 90)
    }

    #[test]
    fn past_the_budget_the_covers_drawn_longest_ago_are_released() {
        let mut usage = small();
        for url in ["a", "b", "c", "d"] {
            assert!(!usage.stamp(key(url), Kind::Thumbnail), "within the slack");
        }
        // Drawn again: no longer the oldest.
        assert!(!usage.stamp(key("a"), Kind::Thumbnail));
        assert!(usage.stamp(key("e"), Kind::Thumbnail), "past keep + slack");
        assert_eq!(usage.evict(Kind::Thumbnail), [key("b"), key("c")]);
        assert_eq!(usage.count(Kind::Thumbnail), 3);
        assert_eq!(usage.priority("b"), 0);
        assert!(usage.evict(Kind::Thumbnail).is_empty());
    }

    #[test]
    fn kinds_have_their_own_budgets_and_detail_covers_none() {
        let mut usage = small();
        usage.stamp(CoverKey::new("a", 120, 180), Kind::Medium);
        usage.stamp(key("a"), Kind::Thumbnail);
        assert!(usage.stamp(CoverKey::new("b", 120, 180), Kind::Medium));
        assert_eq!(usage.evict(Kind::Medium), [CoverKey::new("a", 120, 180)]);
        // Still loaded as a thumbnail.
        assert!(usage.priority("a") > 0);
        for i in 0..10 {
            assert!(!usage.stamp(CoverKey::new(i.to_string(), 240, 360), Kind::Detail));
        }
        assert!(usage.evict(Kind::Detail).is_empty());
    }

    #[test]
    fn the_cover_drawn_last_goes_first() {
        let mut usage = small();
        usage.stamp(key("a"), Kind::Thumbnail);
        usage.stamp(CoverKey::new("b", 240, 360), Kind::Detail);
        assert!(usage.priority("b") > usage.priority("a"));
        usage.stamp(key("a"), Kind::Thumbnail);
        assert!(usage.priority("a") > usage.priority("b"));
        assert_eq!(usage.priority("never"), 0);
        assert!(!usage.forget_all("a").is_empty());
        assert_eq!(usage.priority("a"), 0);
        assert_eq!(usage.count(Kind::Thumbnail), 0);
    }
}
