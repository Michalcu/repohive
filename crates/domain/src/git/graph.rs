//! Lane layout of a commit graph, drawn row by row.

/// The widest graph drawn; lanes further right are left out.
pub const MAX_LANES: usize = 8;

/// Vertical anchor of a segment end within a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Anchor {
    Top,
    Middle,
    Bottom,
}

/// A straight line within one row, between lane columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Segment {
    pub from: (usize, Anchor),
    pub to: (usize, Anchor),
    /// The lane whose color the line takes.
    pub lane: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GraphRow {
    pub column: usize,
    pub segments: Vec<Segment>,
    /// Number of lane columns the row uses (at most `MAX_LANES`).
    pub width: usize,
}

/// Lays out commits given newest first in topological order, each with its
/// parents.
pub fn layout<'a>(commits: impl IntoIterator<Item = (&'a str, &'a [String])>) -> Vec<GraphRow> {
    let mut lanes: Vec<Option<String>> = Vec::new();
    let mut rows = Vec::new();
    for (hash, parents) in commits {
        let column = match lanes.iter().position(|lane| lane.as_deref() == Some(hash)) {
            Some(column) => column,
            None => free_slot(&mut lanes),
        };
        let mut segments = Vec::new();

        for (index, lane) in lanes.iter().enumerate() {
            match lane.as_deref() {
                Some(expected) if expected == hash => segments.push(Segment {
                    from: (index, Anchor::Top),
                    to: (column, Anchor::Middle),
                    lane: index,
                }),
                Some(_) => segments.push(Segment {
                    from: (index, Anchor::Top),
                    to: (index, Anchor::Middle),
                    lane: index,
                }),
                None => {}
            }
        }

        for lane in lanes.iter_mut() {
            if lane.as_deref() == Some(hash) {
                *lane = None;
            }
        }
        let mut branch_targets = Vec::new();
        // Lanes that move left into the node's column below it.
        let mut moved: Vec<usize> = Vec::new();
        if let Some(first) = parents.first() {
            match lanes
                .iter()
                .position(|lane| lane.as_deref() == Some(first.as_str()))
            {
                // The first parent is expected further left: join that lane.
                Some(existing) if existing < column => branch_targets.push(existing),
                // Expected further right: pull that lane into this column.
                Some(existing) => {
                    lanes[existing] = None;
                    lanes[column] = Some(first.clone());
                    branch_targets.push(column);
                    moved.push(existing);
                }
                None => {
                    lanes[column] = Some(first.clone());
                    branch_targets.push(column);
                }
            }
        }
        for parent in parents.iter().skip(1) {
            let target = match lanes
                .iter()
                .position(|lane| lane.as_deref() == Some(parent.as_str()))
            {
                Some(existing) => existing,
                None => {
                    let slot = free_slot(&mut lanes);
                    lanes[slot] = Some(parent.clone());
                    slot
                }
            };
            branch_targets.push(target);
        }

        for (index, lane) in lanes.iter().enumerate() {
            if lane.is_none() {
                continue;
            }
            if branch_targets.contains(&index) {
                segments.push(Segment {
                    from: (column, Anchor::Middle),
                    to: (index, Anchor::Bottom),
                    lane: index,
                });
            } else {
                segments.push(Segment {
                    from: (index, Anchor::Middle),
                    to: (index, Anchor::Bottom),
                    lane: index,
                });
            }
        }
        for from in moved {
            segments.push(Segment {
                from: (from, Anchor::Middle),
                to: (column, Anchor::Bottom),
                lane: column,
            });
        }
        while lanes.last().is_some_and(Option::is_none) {
            lanes.pop();
        }

        segments.retain(|segment| segment.from.0 < MAX_LANES && segment.to.0 < MAX_LANES);
        let used = segments
            .iter()
            .map(|segment| segment.from.0.max(segment.to.0) + 1)
            .chain(std::iter::once(column.min(MAX_LANES - 1) + 1))
            .max()
            .unwrap_or(1);
        rows.push(GraphRow {
            column: column.min(MAX_LANES - 1),
            segments,
            width: used.min(MAX_LANES),
        });
    }
    rows
}

fn free_slot(lanes: &mut Vec<Option<String>>) -> usize {
    match lanes.iter().position(Option::is_none) {
        Some(slot) => slot,
        None => {
            lanes.push(None);
            lanes.len() - 1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(commits: &[(&str, &[&str])]) -> Vec<GraphRow> {
        let owned: Vec<(String, Vec<String>)> = commits
            .iter()
            .map(|(hash, parents)| {
                (
                    hash.to_string(),
                    parents.iter().map(|p| p.to_string()).collect(),
                )
            })
            .collect();
        layout(
            owned
                .iter()
                .map(|(hash, parents)| (hash.as_str(), parents.as_slice())),
        )
    }

    #[test]
    fn linear_history_stays_in_one_lane() {
        let rows = run(&[("c", &["b"]), ("b", &["a"]), ("a", &[])]);
        assert!(rows.iter().all(|row| row.column == 0 && row.width == 1));
        assert_eq!(rows[2].segments.len(), 1, "only the incoming line");
    }

    #[test]
    fn merge_opens_and_closes_a_lane() {
        // m merges f into main: m -> (b, f), f -> a, b -> a.
        let rows = run(&[("m", &["b", "f"]), ("f", &["a"]), ("b", &["a"]), ("a", &[])]);
        assert_eq!(rows[0].column, 0);
        assert_eq!(rows[0].width, 2);
        assert_eq!(rows[1].column, 1);
        assert_eq!(rows[2].column, 0);
        assert_eq!(rows[3].column, 0);
        // The side lane joins the main lane below b, before reaching a.
        assert!(rows[2].segments.contains(&Segment {
            from: (1, Anchor::Middle),
            to: (0, Anchor::Bottom),
            lane: 0
        }));
        assert_eq!(rows[3].width, 1);
    }

    #[test]
    fn lanes_beyond_the_limit_are_dropped() {
        let parents: Vec<String> = (0..12).map(|i| format!("p{i}")).collect();
        let refs: Vec<&str> = parents.iter().map(String::as_str).collect();
        let rows = run(&[("octopus", &refs)]);
        assert!(rows[0].width <= MAX_LANES);
        assert!(rows[0].segments.iter().all(|s| s.to.0 < MAX_LANES));
    }
}
