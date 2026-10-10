// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-4.0

//! Keeps the edges of rounded corners, as computing them takes several square roots and divisions
//! per line. Enabled with the `embedded-caches` feature.

use super::{ArcEdge, Shifted};
use alloc::vec::Vec;
use core::cell::RefCell;

const MAX_TABLES: usize = 4;
const MAX_RADIUS: usize = 64;

/// An [`ArcEdge`] of a corner of up to [`MAX_RADIUS`] pixels, in half the space.
#[derive(Clone, Copy, Default)]
struct PackedEdge {
    center: i16,
    normal_x: i16,
    first: u16,
    end: u16,
}

impl From<ArcEdge> for PackedEdge {
    fn from(edge: ArcEdge) -> Self {
        Self {
            center: edge.center as i16,
            normal_x: edge.normal_x as i16,
            first: edge.first as u16,
            end: edge.end as u16,
        }
    }
}

impl From<PackedEdge> for ArcEdge {
    fn from(edge: PackedEdge) -> Self {
        Self {
            center: edge.center as i32,
            normal_x: edge.normal_x as i32,
            first: edge.first as u32,
            end: edge.end as u32,
        }
    }
}

/// The corners that have the same edges on the same lines.
#[derive(Clone, Copy, Default)]
struct Table {
    /// 0 for an unused table.
    radius: i16,
    border: Shifted,
    /// One bit for each line whose edges are set.
    initialized: u64,
}

#[derive(Default)]
struct Cache {
    tables: [Table; MAX_TABLES],
    /// The outer and inner edge of each line, for each table.
    /// It's empty before the first use.
    edges: Vec<[PackedEdge; 2]>,
    /// The table to replace next.
    next: usize,
}

i_slint_core::thread_local! {
    static CACHE: RefCell<Cache> = RefCell::default()
}

/// Returns the same as `compute`, which must depend only on the other parameters.
pub(super) fn corner_edges(
    radius: i16,
    line: i16,
    border: Shifted,
    compute: impl Fn() -> (ArcEdge, ArcEdge),
) -> (ArcEdge, ArcEdge) {
    if !(1..=MAX_RADIUS as i16).contains(&radius) || !(0..radius).contains(&line) {
        return compute();
    }
    CACHE.with(|cache| {
        let Cache { tables, edges, next } = &mut *cache.borrow_mut();
        if edges.is_empty() {
            if edges.try_reserve_exact(MAX_TABLES * MAX_RADIUS).is_err() {
                return compute();
            }
            edges.resize(MAX_TABLES * MAX_RADIUS, Default::default());
        }
        let index = tables
            .iter()
            .position(|table| table.radius == radius && table.border == border)
            .unwrap_or_else(|| {
                let index = *next;
                *next = (index + 1) % MAX_TABLES;
                tables[index] = Table { radius, border, initialized: 0 };
                index
            });
        let bit = 1 << line;
        let entry = &mut edges[index * MAX_RADIUS + line as usize];
        if tables[index].initialized & bit == 0 {
            let (outer, inner) = compute();
            *entry = [outer.into(), inner.into()];
            tables[index].initialized |= bit;
        }
        let [outer, inner] = *entry;
        (outer.into(), inner.into())
    })
}

/// Cached edges are the ones that were computed, also after tables were replaced.
#[test]
fn cached_edges_match() {
    let as_tuple = |edge: ArcEdge| (edge.center, edge.normal_x, edge.first, edge.end);
    for _ in 0..2 {
        for radius in [1, 2, 12, 23, 63, 64, 65] {
            for border in [0, 1, 5, 64, 100] {
                let border = Shifted::new(border);
                for _ in 0..2 {
                    for line in 0..radius {
                        let compute = || super::compute_corner_edges(radius, line, border);
                        let (outer, inner) = corner_edges(radius, line, border, compute);
                        let (expected_outer, expected_inner) = compute();
                        assert_eq!(as_tuple(outer), as_tuple(expected_outer), "{radius} {line}");
                        assert_eq!(as_tuple(inner), as_tuple(expected_inner), "{radius} {line}");
                    }
                }
            }
        }
    }
}
