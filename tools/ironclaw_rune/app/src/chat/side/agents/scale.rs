//! The Agents tab's time axis: where a moment falls across a track.
//!
//! A family's agents rarely fill their history evenly: a burst of work,
//! an hour of nothing, another burst the next day. Drawn on one straight
//! axis the bursts shrink to slivers. So the axis is cut into bursts
//! (agents whose runs overlap or nearly touch) and the idle stretches
//! between them fold to a small fixed gap, as a broken axis on a chart:
//! inside a burst, width is time; across a gap, it is not.

/// A gap this long at least always folds.
const FOLD_AFTER_MS: i64 = 120_000;
/// The width a folded gap keeps.
pub(super) const GAP_W: f32 = 12.;
/// The narrowest a burst draws.
const BURST_MIN_W: f32 = 16.;

/// One burst: its time range and where it sits on the track.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Burst {
    pub start: i64,
    pub end: i64,
    pub x: f32,
    pub w: f32,
}

/// The axis for a set of runs over a track `width` wide.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Scale {
    pub bursts: Vec<Burst>,
}

impl Scale {
    /// `runs` are (start, end) in Unix milliseconds, in any order.
    pub(super) fn new(runs: &[(i64, i64)], width: f32) -> Self {
        let mut runs: Vec<(i64, i64)> = runs
            .iter()
            .filter(|(start, _)| *start > 0)
            .map(|(start, end)| (*start, (*end).max(*start)))
            .collect();
        if runs.is_empty() || width <= 0. {
            return Self::default();
        }
        runs.sort();
        // Time anyone worked, overlaps counted once: a gap folds when it is
        // long beside it.
        let mut worked = 0;
        let mut edge = i64::MIN;
        for (start, end) in &runs {
            worked += (*end - (*start).max(edge)).max(0);
            edge = edge.max(*end);
        }
        let fold = FOLD_AFTER_MS.max(worked / 4);
        let mut ranges: Vec<(i64, i64)> = Vec::new();
        for (start, end) in runs {
            match ranges.last_mut() {
                Some(last) if start - last.1 <= fold => last.1 = last.1.max(end),
                _ => ranges.push((start, end)),
            }
        }
        let gaps = GAP_W * (ranges.len() - 1) as f32;
        let room = (width - gaps).max(BURST_MIN_W);
        let total: i64 = ranges.iter().map(|(s, e)| (e - s).max(1)).sum();
        let mut widths: Vec<f32> = ranges
            .iter()
            .map(|(s, e)| (room * (e - s).max(1) as f32 / total as f32).max(BURST_MIN_W))
            .collect();
        // The minimum widths may have pushed the sum past the room.
        let sum: f32 = widths.iter().sum();
        if sum > room {
            for w in &mut widths {
                *w *= room / sum;
            }
        }
        let mut x = 0.;
        let bursts = ranges
            .into_iter()
            .zip(widths)
            .map(|((start, end), w)| {
                let burst = Burst { start, end, x, w };
                x += w + GAP_W;
                burst
            })
            .collect();
        Self { bursts }
    }

    /// Where `at` falls. A moment inside a folded gap sits at the gap's
    /// near edge; one outside the axis at its end.
    pub(super) fn x(&self, at: i64) -> f32 {
        let Some(first) = self.bursts.first() else {
            return 0.;
        };
        if at <= first.start {
            return first.x;
        }
        for (ix, burst) in self.bursts.iter().enumerate() {
            if at <= burst.end {
                let span = (burst.end - burst.start).max(1) as f32;
                return burst.x + burst.w * (at - burst.start).max(0) as f32 / span;
            }
            match self.bursts.get(ix + 1) {
                Some(next) if at < next.start => return burst.x + burst.w,
                Some(_) => {}
                None => return burst.x + burst.w,
            }
        }
        first.x
    }

    /// A run's bar: its left edge and width, never thinner than `min`.
    pub(super) fn bar(&self, start: i64, end: i64, min: f32) -> (f32, f32) {
        let (from, to) = (self.x(start), self.x(end.max(start)));
        let w = (to - from).max(min);
        // A bar that would run past the axis backs up into it.
        let right = self.bursts.last().map_or(w, |b| b.x + b.w);
        ((from).min((right - w).max(0.)), w)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000;

    #[test]
    fn one_burst_is_plain_time() {
        let scale = Scale::new(&[(10 * MIN, 20 * MIN), (12 * MIN, 30 * MIN)], 200.);
        assert_eq!(scale.bursts.len(), 1);
        assert_eq!(scale.x(10 * MIN), 0.);
        assert_eq!(scale.x(30 * MIN), 200.);
        assert_eq!(scale.x(20 * MIN), 100.);
        // Outside the axis clamps to its ends.
        assert_eq!(scale.x(0), 0.);
        assert_eq!(scale.x(99 * MIN), 200.);
    }

    #[test]
    fn a_long_idle_stretch_folds_to_a_gap() {
        let day = 24 * 60 * MIN;
        let scale = Scale::new(&[(MIN, 11 * MIN), (day, day + 10 * MIN)], 212.);
        assert_eq!(scale.bursts.len(), 2, "yesterday's burst and today's");
        let (a, b) = (scale.bursts[0], scale.bursts[1]);
        assert_eq!((a.x, a.w), (0., 100.), "equal work, equal width");
        assert_eq!((b.x, b.w), (100. + GAP_W, 100.));
        // A moment in the folded night sits at the first burst's end.
        assert_eq!(scale.x(day / 2), 100.);
    }

    #[test]
    fn a_short_pause_between_runs_stays_time() {
        let scale = Scale::new(&[(0 + MIN, 5 * MIN), (6 * MIN, 10 * MIN)], 180.);
        assert_eq!(scale.bursts.len(), 1, "a minute's pause is not a break");
    }

    #[test]
    fn a_sliver_of_a_run_still_draws() {
        let scale = Scale::new(&[(MIN, 61 * MIN)], 240.);
        let (x, w) = scale.bar(60 * MIN + 59_000, 60 * MIN + 59_500, 3.);
        assert_eq!(w, 3.);
        assert!(x + w <= 240., "and stays on the axis: {x}");
    }

    #[test]
    fn no_runs_no_axis() {
        assert_eq!(Scale::new(&[], 200.), Scale::default());
        assert_eq!(Scale::default().x(5), 0.);
    }
}
