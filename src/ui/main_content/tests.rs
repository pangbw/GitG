use super::*;
use crate::git::types::{EdgeKind, GraphEdge};

#[test]
fn lane_positions_follow_spacing_and_clamp() {
    assert_eq!(lane_x(0), 10.0);
    assert_eq!(lane_x(1), 28.0);
    assert_eq!(lane_x(2), 46.0);
    assert_eq!(lane_x(7), 136.0);
    assert_eq!(lane_x(8), 136.0);
    assert_eq!(lane_x(usize::MAX), 136.0);
}

#[test]
fn graph_column_width_expands_only_for_extra_lanes() {
    assert_eq!(graph_column_width(&[]), 46.0);
    let row = GraphRow {
        hash: "a".repeat(40),
        subject: "subject".to_string(),
        author: "Test".to_string(),
        time: 0,
        parents: Vec::new(),
        refs: Vec::new(),
        lane: 0,
        edges: vec![GraphEdge {
            from_lane: 0,
            to_lane: 1,
            kind: EdgeKind::BranchOut,
        }],
    };
    assert_eq!(graph_column_width(std::slice::from_ref(&row)), 46.0);
    let wider = GraphRow {
        lane: 2,
        edges: vec![GraphEdge {
            from_lane: 2,
            to_lane: 2,
            kind: EdgeKind::Straight,
        }],
        ..row
    };
    assert!(graph_column_width(&[wider]) > 46.0);
}
