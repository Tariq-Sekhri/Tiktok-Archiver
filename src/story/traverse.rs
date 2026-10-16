//! Bounded Story viewer traversal. The browser adapter implements
//! [`StoryViewer`]; this module owns ordering, identity checks and every stop
//! condition so they can be tested without TikTok.
use super::media::{media_identity, DomMedia};
use anyhow::Result;
use std::{collections::HashSet, time::Duration};

#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ViewerSnapshot {
    pub in_viewer: bool,
    pub story_id: Option<String>,
    pub creator: Option<String>,
    /// Zero-based position among this creator's Stories, when the progress bar shows it.
    pub card_index: Option<u32>,
    pub segment_count: Option<u32>,
    pub has_previous: bool,
    pub has_next: bool,
    pub media: Vec<DomMedia>,
}

impl ViewerSnapshot {
    fn media_key(&self) -> Vec<String> {
        self.media.iter().filter(|m| !m.duplicate).map(|m| media_identity(&m.src)).collect()
    }

    fn same_card(&self, other: &Self) -> bool {
        self.story_id == other.story_id && self.media_key() == other.media_key()
    }

    fn belongs_to(&self, creator: &str) -> bool {
        self.creator.as_deref().is_none_or(|c| c.eq_ignore_ascii_case(creator))
    }
}

pub trait StoryViewer {
    fn snapshot(&mut self) -> Result<ViewerSnapshot>;
    /// Returns false when no previous control was available.
    fn previous(&mut self) -> Result<bool>;
    /// Returns false when no next control was available.
    fn next(&mut self) -> Result<bool>;
    fn wait(&mut self, duration: Duration);
    fn elapsed(&self) -> Duration;
}

#[derive(Debug, Clone)]
pub struct Limits {
    pub max_backward: u32,
    pub max_forward: u32,
    /// Consecutive polls without a usable identity or without movement.
    pub max_no_progress: u32,
    pub deadline: Duration,
    /// How long to wait for the next card's identity and media to settle.
    pub change_wait: Duration,
    pub poll: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_backward: 30,
            max_forward: 60,
            max_no_progress: 3,
            deadline: Duration::from_secs(240),
            change_wait: Duration::from_secs(8),
            poll: Duration::from_millis(400),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TraversalOutcome {
    /// Reached the final Story; absence of older records is meaningful.
    Complete,
    /// Some Stories may have been missed; discoveries are kept.
    Partial(String),
    /// The session was refused; not the creator's fault.
    Blocked(String),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraversalReport {
    pub outcome: TraversalOutcome,
    pub visited: Vec<String>,
}

/// Returned by the per-Story callback to abort the traversal.
pub enum StopTraversal {
    Blocked(String),
}

enum Change {
    Settled(ViewerSnapshot),
    Closed,
    Unchanged,
}

/// Wait until the card shows a different Story ID and two consecutive reads
/// agree on identity and media, so a half-rendered transition is never used.
fn wait_for_change(viewer: &mut impl StoryViewer, from: &ViewerSnapshot, limits: &Limits) -> Result<Change> {
    let mut waited = Duration::ZERO;
    let mut candidate: Option<ViewerSnapshot> = None;
    while waited < limits.change_wait {
        viewer.wait(limits.poll);
        waited += limits.poll;
        let snapshot = viewer.snapshot()?;
        if !snapshot.in_viewer {
            return Ok(Change::Closed);
        }
        if snapshot.story_id.is_none() || snapshot.story_id == from.story_id {
            candidate = None;
            continue;
        }
        if candidate.as_ref().is_some_and(|c| c.same_card(&snapshot)) {
            return Ok(Change::Settled(snapshot));
        }
        candidate = Some(snapshot);
    }
    // A change that appeared once and never re-confirmed is still a change.
    Ok(candidate.map_or(Change::Unchanged, Change::Settled))
}

/// Move to the creator's first Story. Returns the snapshot to start from and
/// whether the rewind is known to have reached the start.
fn rewind(viewer: &mut impl StoryViewer, creator: &str, mut current: ViewerSnapshot, limits: &Limits) -> Result<(ViewerSnapshot, bool)> {
    for _ in 0..limits.max_backward {
        let at_start = match current.card_index {
            Some(index) => index == 0,
            None => !current.has_previous,
        };
        if at_start || viewer.elapsed() >= limits.deadline {
            return Ok((current, at_start));
        }
        if !viewer.previous()? {
            let unknown = current.card_index.is_none();
            return Ok((current, unknown));
        }
        match wait_for_change(viewer, &current, limits)? {
            Change::Settled(previous) if previous.belongs_to(creator) => current = previous,
            Change::Settled(_) => {
                // Stepped into another creator's Stories: come back and stop.
                viewer.next()?;
                if let Change::Settled(back) = wait_for_change(viewer, &current, limits)? {
                    current = back;
                }
                return Ok((current, true));
            }
            Change::Closed => return Ok((current, false)),
            Change::Unchanged => {
                let unknown = current.card_index.is_none();
                return Ok((current, unknown));
            }
        }
    }
    Ok((current, false))
}

pub fn traverse(
    viewer: &mut impl StoryViewer,
    creator: &str,
    limits: &Limits,
    mut process: impl FnMut(&ViewerSnapshot) -> std::result::Result<(), StopTraversal>,
) -> TraversalReport {
    let mut visited: Vec<String> = Vec::new();
    let result = (|| -> Result<TraversalOutcome> {
        let mut current = viewer.snapshot()?;
        let mut no_progress = 0;
        while current.story_id.is_none() && current.in_viewer {
            no_progress += 1;
            if no_progress > limits.max_no_progress {
                return Ok(TraversalOutcome::Failed("Story viewer opened but no Story ID could be read".into()));
            }
            viewer.wait(limits.poll);
            current = viewer.snapshot()?;
        }
        if !current.in_viewer {
            return Ok(TraversalOutcome::Failed("Story viewer closed before the first Story was read".into()));
        }
        if !current.belongs_to(creator) {
            return Ok(TraversalOutcome::Failed(format!(
                "Story viewer opened @{} instead of @{creator}",
                current.creator.as_deref().unwrap_or("?")
            )));
        }
        let (start, rewound) = rewind(viewer, creator, current, limits)?;
        current = start;
        let mut seen: HashSet<String> = HashSet::new();
        let mut forward = 0;
        let mut max_segments: Option<u32> = current.segment_count;
        let incomplete = |reason: &str| {
            if rewound {
                TraversalOutcome::Partial(reason.to_string())
            } else {
                TraversalOutcome::Partial(format!("{reason}; earlier Stories may have been skipped"))
            }
        };
        // The progress bar is a supporting bound: fewer Stories read than it
        // shows means some were skipped, so absence elsewhere proves nothing.
        let finish = |rewound: bool, read: usize, segments: Option<u32>, reason: &str| match segments {
            _ if !rewound => incomplete(reason),
            Some(count) if (read as u32) < count => {
                TraversalOutcome::Partial(format!("{reason}, but read {read} of {count} Stories"))
            }
            _ => TraversalOutcome::Complete,
        };
        loop {
            let Some(id) = current.story_id.clone() else {
                return Ok(incomplete("lost the current Story ID"));
            };
            if !seen.insert(id.clone()) {
                return Ok(finish(rewound, seen.len(), max_segments, "viewer looped"));
            }
            visited.push(id);
            max_segments = max_segments.max(current.segment_count);
            if let Err(StopTraversal::Blocked(reason)) = process(&current) {
                return Ok(TraversalOutcome::Blocked(reason));
            }
            if let (Some(index), Some(count)) = (current.card_index, current.segment_count) {
                if index + 1 >= count {
                    return Ok(finish(rewound, seen.len(), max_segments, "reached the last Story"));
                }
            }
            if viewer.elapsed() >= limits.deadline {
                return Ok(incomplete("Story check deadline reached"));
            }
            forward += 1;
            if forward > limits.max_forward {
                return Ok(incomplete("navigation limit reached"));
            }
            // Auto-advance may already have moved on while this Story was processed.
            let now = viewer.snapshot()?;
            let advanced = now.in_viewer && now.story_id.is_some() && now.story_id != current.story_id;
            let change = if advanced {
                if now.card_index.zip(current.card_index).is_some_and(|(a, b)| a > b + 1) {
                    return Ok(incomplete("viewer auto-advanced past a Story"));
                }
                Change::Settled(now)
            } else {
                let mut change = Change::Unchanged;
                for _ in 0..limits.max_no_progress.max(1) {
                    if !viewer.next()? {
                        break;
                    }
                    change = wait_for_change(viewer, &current, limits)?;
                    if !matches!(change, Change::Unchanged) {
                        break;
                    }
                }
                change
            };
            match change {
                Change::Settled(next) if !next.belongs_to(creator) => {
                    // TikTok moves on to the next creator after the final Story.
                    return Ok(finish(rewound, seen.len(), max_segments, "reached the last Story"));
                }
                Change::Settled(next) => current = next,
                Change::Closed => {
                    return Ok(finish(rewound, seen.len(), max_segments, "viewer closed after the last Story"));
                }
                Change::Unchanged if !current.has_next => {
                    return Ok(finish(rewound, seen.len(), max_segments, "no next Story"));
                }
                Change::Unchanged => return Ok(incomplete("next Story did not load")),
            }
        }
    })();
    TraversalReport {
        outcome: result.unwrap_or_else(|error| TraversalOutcome::Failed(format!("{error:#}"))),
        visited,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Scripted viewer over a list of Story cards for one or more creators.
    struct FakeViewer {
        cards: Vec<(String, String)>,
        position: usize,
        closed: bool,
        stuck: bool,
        clock: Duration,
        close_after_last: bool,
    }

    impl FakeViewer {
        fn new(creator: &str, ids: &[&str], start: usize) -> Self {
            Self {
                cards: ids.iter().map(|id| (creator.to_string(), id.to_string())).collect(),
                position: start,
                closed: false,
                stuck: false,
                clock: Duration::ZERO,
                close_after_last: true,
            }
        }
        fn creator_cards(&self) -> Vec<usize> {
            let creator = &self.cards[self.position].0;
            (0..self.cards.len()).filter(|i| &self.cards[*i].0 == creator).collect()
        }
    }

    impl StoryViewer for FakeViewer {
        fn snapshot(&mut self) -> Result<ViewerSnapshot> {
            if self.closed {
                return Ok(ViewerSnapshot::default());
            }
            let (creator, id) = self.cards[self.position].clone();
            let mine = self.creator_cards();
            let index = mine.iter().position(|i| *i == self.position).unwrap() as u32;
            Ok(ViewerSnapshot {
                in_viewer: true,
                story_id: Some(id.clone()),
                creator: Some(creator),
                card_index: Some(index),
                segment_count: Some(mine.len() as u32),
                has_previous: self.position > 0,
                has_next: self.position + 1 < self.cards.len(),
                media: vec![DomMedia { kind: "img".into(), src: format!("https://cdn/{id}.jpg"), width: None, height: None, duplicate: false }],
            })
        }
        fn previous(&mut self) -> Result<bool> {
            if self.position == 0 {
                return Ok(false);
            }
            if !self.stuck {
                self.position -= 1;
            }
            Ok(true)
        }
        fn next(&mut self) -> Result<bool> {
            if self.stuck {
                return Ok(true);
            }
            if self.position + 1 >= self.cards.len() {
                self.closed = self.close_after_last;
                return Ok(self.close_after_last);
            }
            self.position += 1;
            Ok(true)
        }
        fn wait(&mut self, duration: Duration) {
            self.clock += duration;
        }
        fn elapsed(&self) -> Duration {
            self.clock
        }
    }

    fn run(viewer: &mut FakeViewer, creator: &str) -> TraversalReport {
        traverse(viewer, creator, &Limits::default(), |_| Ok(()))
    }

    #[test]
    fn three_photo_stories_produce_exactly_three_visits() {
        let mut viewer = FakeViewer::new("example_creator", &["1", "2", "3"], 0);
        let report = run(&mut viewer, "example_creator");
        assert_eq!(report.outcome, TraversalOutcome::Complete);
        assert_eq!(report.visited, ["1", "2", "3"]);
    }

    #[test]
    fn opening_in_the_middle_returns_to_the_first_story() {
        let mut viewer = FakeViewer::new("c", &["1", "2", "3", "4"], 2);
        let report = run(&mut viewer, "c");
        assert_eq!(report.visited, ["1", "2", "3", "4"]);
        assert_eq!(report.outcome, TraversalOutcome::Complete);
    }

    #[test]
    fn single_video_story_without_next_arrow_completes() {
        let mut viewer = FakeViewer::new("another_creator", &["7000000000000000102"], 0);
        viewer.close_after_last = false;
        let report = run(&mut viewer, "another_creator");
        assert_eq!(report.outcome, TraversalOutcome::Complete);
        assert_eq!(report.visited.len(), 1);
    }

    #[test]
    fn stalled_navigation_terminates_as_partial_and_keeps_discoveries() {
        let mut viewer = FakeViewer::new("c", &["1", "2", "3"], 0);
        viewer.cards.push(("c".into(), "4".into()));
        viewer.stuck = true;
        let report = run(&mut viewer, "c");
        assert!(matches!(report.outcome, TraversalOutcome::Partial(_)), "{:?}", report.outcome);
        assert_eq!(report.visited, ["1"]);
    }

    #[test]
    fn crossing_into_the_next_creator_ends_the_traversal() {
        let mut viewer = FakeViewer::new("a", &["1", "2"], 0);
        viewer.cards.push(("b".into(), "9".into()));
        let report = run(&mut viewer, "a");
        assert_eq!(report.outcome, TraversalOutcome::Complete);
        assert_eq!(report.visited, ["1", "2"]);
    }

    #[test]
    fn rewinding_never_crosses_into_the_previous_creator() {
        let mut viewer = FakeViewer::new("z", &["8"], 0);
        viewer.cards.extend([("a".to_string(), "1".to_string()), ("a".into(), "2".into())]);
        viewer.position = 2;
        let report = run(&mut viewer, "a");
        assert_eq!(report.visited, ["1", "2"]);
    }

    #[test]
    fn repeated_ids_stop_the_loop() {
        struct Looping(u32, Duration);
        impl StoryViewer for Looping {
            fn snapshot(&mut self) -> Result<ViewerSnapshot> {
                let id = (self.0 % 2).to_string();
                Ok(ViewerSnapshot { in_viewer: true, story_id: Some(id.clone()), has_next: true, media: vec![DomMedia { kind: "img".into(), src: format!("https://cdn/{id}"), width: None, height: None, duplicate: false }], ..Default::default() })
            }
            fn previous(&mut self) -> Result<bool> { Ok(false) }
            fn next(&mut self) -> Result<bool> { self.0 += 1; Ok(true) }
            fn wait(&mut self, d: Duration) { self.1 += d; }
            fn elapsed(&self) -> Duration { self.1 }
        }
        let report = traverse(&mut Looping(0, Duration::ZERO), "c", &Limits::default(), |_| Ok(()));
        assert_eq!(report.visited, ["0", "1"]);
        assert_eq!(report.outcome, TraversalOutcome::Complete);
    }

    #[test]
    fn viewer_without_identity_is_a_failure_not_an_empty_success() {
        struct Blank(Duration);
        impl StoryViewer for Blank {
            fn snapshot(&mut self) -> Result<ViewerSnapshot> { Ok(ViewerSnapshot { in_viewer: true, ..Default::default() }) }
            fn previous(&mut self) -> Result<bool> { Ok(false) }
            fn next(&mut self) -> Result<bool> { Ok(false) }
            fn wait(&mut self, d: Duration) { self.0 += d; }
            fn elapsed(&self) -> Duration { self.0 }
        }
        let report = traverse(&mut Blank(Duration::ZERO), "c", &Limits::default(), |_| Ok(()));
        assert!(matches!(report.outcome, TraversalOutcome::Failed(_)));
    }

    #[test]
    fn a_blocked_session_stops_immediately() {
        let mut viewer = FakeViewer::new("c", &["1", "2"], 0);
        let report = traverse(&mut viewer, "c", &Limits::default(), |_| Err(StopTraversal::Blocked("logged out".into())));
        assert_eq!(report.outcome, TraversalOutcome::Blocked("logged out".into()));
        assert_eq!(report.visited, ["1"]);
    }

    #[test]
    fn closing_before_every_progress_segment_was_read_is_partial() {
        struct ClosesEarly(bool, Duration);
        impl StoryViewer for ClosesEarly {
            fn snapshot(&mut self) -> Result<ViewerSnapshot> {
                if self.0 {
                    return Ok(ViewerSnapshot::default());
                }
                Ok(ViewerSnapshot { in_viewer: true, story_id: Some("1".into()), segment_count: Some(3), has_next: true, ..Default::default() })
            }
            fn previous(&mut self) -> Result<bool> { Ok(false) }
            fn next(&mut self) -> Result<bool> { self.0 = true; Ok(true) }
            fn wait(&mut self, d: Duration) { self.1 += d; }
            fn elapsed(&self) -> Duration { self.1 }
        }
        let report = traverse(&mut ClosesEarly(false, Duration::ZERO), "c", &Limits::default(), |_| Ok(()));
        assert!(matches!(report.outcome, TraversalOutcome::Partial(ref r) if r.contains("1 of 3")), "{:?}", report.outcome);
    }

    #[test]
    fn deadline_bounds_long_traversals() {
        let ids: Vec<String> = (0..50).map(|i| i.to_string()).collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut viewer = FakeViewer::new("c", &refs, 0);
        let limits = Limits { deadline: Duration::from_secs(5), ..Limits::default() };
        let report = traverse(&mut viewer, "c", &limits, |_| Ok(()));
        assert!(matches!(report.outcome, TraversalOutcome::Partial(_)));
        assert!(!report.visited.is_empty() && report.visited.len() < 50);
    }
}
