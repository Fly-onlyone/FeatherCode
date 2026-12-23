//! Which line of one text is beside a line of another one.

use std::ops::Range;

/// Lines between the changes are paired one by one, and the lines of a change are spread over the
/// lines that are in their place.
pub struct ScrollMap {
    corners: Vec<(f64, f64)>,
}

impl ScrollMap {
    /// `changes` are in the order of the texts.
    pub fn new(changes: impl IntoIterator<Item = (Range<usize>, Range<usize>)>) -> Self {
        let mut corners = vec![(0., 0.)];
        for (from, to) in changes {
            corners.push((from.start as f64, to.start as f64));
            corners.push((from.end as f64, to.end as f64));
        }
        Self { corners }
    }

    pub fn map(&self, line: f64) -> f64 {
        let mut previous = (0., 0.);
        for &corner in &self.corners {
            if line <= corner.0 {
                let length = corner.0 - previous.0;
                return if length > 0. {
                    previous.1 + (line - previous.0) * (corner.1 - previous.1) / length
                } else {
                    previous.1
                };
            }
            previous = corner;
        }
        previous.1 + line - previous.0
    }
}

#[cfg(test)]
mod tests {
    use super::ScrollMap;

    #[test]
    fn lines_outside_changes_stay_in_pairs() {
        // Two lines became four at line 10, and three lines at 20 were deleted.
        let map = ScrollMap::new([(10..12, 10..14), (20..23, 22..22)]);
        for (line, expected) in [
            (0., 0.),
            (5.5, 5.5),
            (10., 10.),
            (11., 12.),
            (12., 14.),
            (15., 17.),
            (20., 22.),
            (21.5, 22.),
            (23., 22.),
            (30., 29.),
        ] {
            assert_eq!(map.map(line), expected, "{line}");
        }
    }

    #[test]
    fn an_added_change_starts_at_its_first_line() {
        let map = ScrollMap::new([(0..0, 0..5), (3..3, 8..10)]);
        assert_eq!(map.map(0.), 0.);
        assert_eq!(map.map(1.), 6.);
        assert_eq!(map.map(3.), 8.);
        assert_eq!(map.map(4.), 11.);
    }
}
