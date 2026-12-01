//! Connect actual visible parents as each topologically ordered page arrives.
//! Per-lane intervals let virtual rows paint long edges without storing an edge per crossed row.
use gpui_kit::{component::ActiveTheme, *};
use std::collections::{BTreeSet, HashMap};

pub(in crate::ui) const WIDTH: f32 = 80.;

#[derive(Default)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(in crate::ui) struct Graph {
    waiting: HashMap<String, Vec<usize>>,
    nodes: Vec<Node>,
    lanes: Vec<Lane>,
    // Last occupied row and lane index, ordered for finding a free interval.
    ends: BTreeSet<(usize, usize)>,
}

#[derive(Default)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
struct Lane {
    last: usize,
    intervals: Vec<(usize, usize)>,
}

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
struct Node {
    lane: usize,
    incoming: bool,
    outgoing: Vec<usize>,
}

impl Graph {
    pub fn append(&mut self, id: &str, parents: &[String]) {
        let row = self.nodes.len();
        let children = self.waiting.remove(id).unwrap_or_default();
        let start = children.first().copied().unwrap_or(row);
        let preferred = children.first().map_or(0, |i| self.nodes[*i].lane);
        let lane = if self
            .lanes
            .get(preferred)
            .is_some_and(|lane| lane.last <= start)
        {
            preferred
        } else if let Some((_, free)) = self.ends.range(..=(start, usize::MAX)).next_back() {
            *free
        } else {
            self.lanes.push(Lane::default());
            self.lanes.len() - 1
        };
        let track = &mut self.lanes[lane];
        self.ends.remove(&(track.last, lane));
        track.last = row;
        self.ends.insert((row, lane));
        if !children.is_empty() {
            track.intervals.push((start, row));
            for child in children {
                self.nodes[child].outgoing.push(lane);
            }
        }
        self.nodes.push(Node {
            lane,
            incoming: start != row,
            outgoing: Vec::new(),
        });
        for parent in parents {
            self.waiting.entry(parent.clone()).or_default().push(row);
        }
    }

    pub fn element(&self, row: usize, cx: &App) -> impl IntoElement {
        let node = &self.nodes[row];
        let (lane, incoming, outgoing) = (node.lane, node.incoming, node.outgoing.clone());
        let through: Vec<usize> = self
            .lanes
            .iter()
            .enumerate()
            .filter_map(|(i, lane)| {
                let edge = lane
                    .intervals
                    .partition_point(|(start, _)| *start < row)
                    .checked_sub(1)?;
                (lane.intervals[edge].1 > row).then_some(i)
            })
            .collect();
        let spacing = 9f32.min((WIDTH - 16.) / self.lanes.len().saturating_sub(1).max(1) as f32);
        let colors = if cx.theme().is_dark() {
            [0x8fb4ff, 0x63d2c2, 0xc7a8f4]
        } else {
            [0x245ac7, 0x00746b, 0x684398]
        };
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let at = |i: usize, y: f32| {
                    bounds.origin + point(px(8. + spacing * i as f32), bounds.size.height * y)
                };
                let mut line = |a: usize, y0, b: usize, y1, color: usize| {
                    let mut path = PathBuilder::stroke(px(1.6));
                    path.move_to(at(a, y0));
                    path.line_to(at(b, y1));
                    if let Ok(path) = path.build() {
                        window.paint_path(path, rgb(colors[color % colors.len()]));
                    }
                };
                for i in through {
                    line(i, 0., i, 1., i);
                }
                if incoming {
                    line(lane, 0., lane, 0.5, lane);
                }
                for i in outgoing {
                    line(lane, 0.5, i, 1., i);
                }
                let dot = Bounds::new(
                    at(lane, 0.5) - point(px(3.3), px(3.3)),
                    size(px(6.6), px(6.6)),
                );
                window.paint_quad(fill(dot, rgb(colors[lane % 3])).corner_radii(px(3.3)));
            },
        )
        .w(px(WIDTH))
        .h_full()
        .flex_shrink_0()
    }
}

#[cfg(test)]
mod tests {
    use super::Graph;

    #[test]
    fn merge_parents_get_separate_lanes_and_rejoin_across_pages() {
        let mut graph = Graph::default();
        graph.append("m", &["a".into(), "b".into()]);
        graph.append("a", &["root".into()]);
        graph.append("b", &["root".into()]);
        assert_ne!(graph.nodes[1].lane, graph.nodes[2].lane);
        assert_eq!(
            graph.nodes[0].outgoing,
            [graph.nodes[1].lane, graph.nodes[2].lane]
        );
        graph.append("root", &[]);
        assert_eq!(graph.nodes[1].outgoing, [graph.nodes[3].lane]);
        assert_eq!(graph.nodes[2].outgoing, [graph.nodes[3].lane]);
    }

    #[test]
    fn a_filtered_gap_never_connects_unrelated_rows_or_hides_a_late_parent() {
        let mut graph = Graph::default();
        graph.append("child", &["parent".into()]);
        for i in 0..20 {
            graph.append(&format!("filtered-{i}"), &[format!("missing-{i}")]);
        }
        assert!(graph.nodes.iter().all(|node| node.outgoing.is_empty()));
        graph.append("parent", &[]);
        assert_eq!(graph.nodes[0].outgoing, [graph.nodes[21].lane]);
        assert_ne!(graph.nodes[21].lane, graph.nodes[1].lane);
    }
}
