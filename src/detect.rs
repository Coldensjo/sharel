//! Finds rectangular regions in a screenshot by looking at the pixels alone.
//!
//! User interfaces are built from boxes: windows, panels, buttons, images.
//! Each box shows up as four straight lines where the color changes. This
//! module precomputes where colors change ([`EdgeMap`]) and then, for a point
//! under the cursor, searches for rectangles around that point whose four
//! sides all lie on such lines.
//!
//! It works on any desktop, needs no accessibility or window-manager access,
//! and finds regions inside windows (toolbars, images, cards) as well.

use std::cmp::Reverse;

use crate::bitmap::{Bitmap, Rect};

/// Summed per-channel difference at which two neighboring pixels count as
/// different. Low enough for the faint separators of dark themes, high enough
/// to ignore gradients and noise.
const COLOR_THRESHOLD: i32 = 18;

/// A candidate side must show a run of changed pixels this far to either side
/// of the cursor's row or column.
const PROBE_REACH: i32 = 6;
/// How many of the `2 * PROBE_REACH + 1` probed pixels must have changed.
const PROBE_NEEDED: u32 = 11;

/// Candidate sides considered in each direction, nearest first.
const MAX_CANDIDATES: usize = 24;

/// Smallest region worth offering, in pixels per side.
const MIN_SIDE: i32 = 10;

/// Rounded corners leave the ends of a side without an edge. Up to this many
/// pixels (and never more than a fifth of the side) are ignored at each end.
const CORNER_ALLOWANCE: i32 = 12;

/// Pixels of a side, corners aside, that may lack a color change: a small
/// interruption such as a label set into a border. Kept small and absolute so
/// a line that merely ends near a box is not mistaken for one of its sides.
const SIDE_GAP_BASE: u32 = 2;
const SIDE_GAP_MAX: u32 = 12;

/// Each region offered must be at least this much larger than the one before
/// it. Grids of lines form many almost-identical rectangles; this keeps the
/// steps from one region to the next meaningful.
const MIN_GROWTH: f64 = 1.2;

/// Sides within this many pixels of each other belong to the same line (the
/// outside and inside of a border).
const DUPLICATE_SLACK: i32 = 3;

/// Where colors change in an image, stored as running totals so "how much of
/// this line segment is an edge?" is two lookups.
pub struct EdgeMap {
    width: i32,
    height: i32,
    /// `(height + 1) x (width + 1)`. Entry `[y][x]` counts the pixels in
    /// columns `0..x` whose color differs from the pixel directly above, i.e.
    /// the horizontal boundary between rows `y - 1` and `y`. Rows `0` and
    /// `height` (the image border) count as boundaries everywhere.
    horizontal: Vec<u16>,
    /// `(height + 1) x (width + 1)`. Entry `[y][x]` counts the pixels in rows
    /// `0..y` whose color differs from the pixel directly to the left, i.e.
    /// the vertical boundary between columns `x - 1` and `x`. Columns `0` and
    /// `width` count as boundaries everywhere.
    vertical: Vec<u16>,
}

impl EdgeMap {
    /// Scans the whole image once. Cost is a few nanoseconds per pixel.
    pub fn build(image: &Bitmap) -> EdgeMap {
        // Totals are u16; a side longer than that cannot occur on real screens,
        // but clamp so oversized test images degrade instead of overflowing.
        let width = image.width.min(u16::MAX as u32) as usize;
        let height = image.height.min(u16::MAX as u32) as usize;
        let stride = width + 1;
        let mut horizontal = vec![0u16; stride * (height + 1)];
        let mut vertical = vec![0u16; stride * (height + 1)];
        let pixels = &image.data;
        let image_stride = image.width as usize * 4;

        let differs = |a: &[u8], b: &[u8]| -> bool {
            let delta = (a[0] as i32 - b[0] as i32).abs()
                + (a[1] as i32 - b[1] as i32).abs()
                + (a[2] as i32 - b[2] as i32).abs();
            delta >= COLOR_THRESHOLD
        };

        // Horizontal boundaries: running total along each row.
        for y in 0..=height {
            let out = &mut horizontal[y * stride..(y + 1) * stride];
            if y == 0 || y == height {
                for (x, total) in out.iter_mut().enumerate() {
                    *total = x as u16;
                }
                continue;
            }
            let above = &pixels[(y - 1) * image_stride..];
            let here = &pixels[y * image_stride..];
            let mut total = 0u16;
            for x in 0..width {
                out[x] = total;
                total += differs(&above[x * 4..x * 4 + 3], &here[x * 4..x * 4 + 3]) as u16;
            }
            out[width] = total;
        }

        // Vertical boundaries: running total down each column.
        for y in 0..height {
            let row = &pixels[y * image_stride..];
            let (done, rest) = vertical.split_at_mut((y + 1) * stride);
            let previous = &done[y * stride..];
            let next = &mut rest[..stride];
            next[0] = previous[0] + 1;
            next[width] = previous[width] + 1;
            for x in 1..width {
                let changed = differs(&row[(x - 1) * 4..(x - 1) * 4 + 3], &row[x * 4..x * 4 + 3]);
                next[x] = previous[x] + changed as u16;
            }
        }

        EdgeMap {
            width: width as i32,
            height: height as i32,
            horizontal,
            vertical,
        }
    }

    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width, self.height)
    }

    /// Changed pixels on the boundary above row `y`, within columns `x0..x1`.
    fn horizontal_count(&self, y: i32, x0: i32, x1: i32) -> u32 {
        let row = y as usize * (self.width as usize + 1);
        (self.horizontal[row + x1 as usize] - self.horizontal[row + x0 as usize]) as u32
    }

    /// Changed pixels on the boundary left of column `x`, within rows `y0..y1`.
    fn vertical_count(&self, x: i32, y0: i32, y1: i32) -> u32 {
        let stride = self.width as usize + 1;
        (self.vertical[y1 as usize * stride + x as usize]
            - self.vertical[y0 as usize * stride + x as usize]) as u32
    }

    /// Whether the boundary above row `y` is an edge around column `x`.
    fn is_horizontal_edge_near(&self, y: i32, x: i32) -> bool {
        let (x0, x1) = probe_span(x, self.width);
        self.horizontal_count(y, x0, x1) >= PROBE_NEEDED.min((x1 - x0) as u32)
    }

    /// Whether the boundary left of column `x` is an edge around row `y`.
    fn is_vertical_edge_near(&self, x: i32, y: i32) -> bool {
        let (y0, y1) = probe_span(y, self.height);
        self.vertical_count(x, y0, y1) >= PROBE_NEEDED.min((y1 - y0) as u32)
    }

    /// Rectangles around `(x, y)` whose four sides lie on color changes,
    /// smallest first, each containing the one before. Only regions inside `limit` are returned; pass the
    /// window under the cursor to keep results from spilling across windows.
    /// `limit` itself is not reported unless its sides are visible edges.
    pub fn regions_at(&self, x: i32, y: i32, limit: Rect) -> Vec<Rect> {
        let limit = limit.intersect(&self.bounds());
        if !limit.contains(x, y) {
            return Vec::new();
        }

        // Candidate sides, nearest to the cursor first. A boundary index `i`
        // sits between pixel `i - 1` and pixel `i`.
        let mut tops = Vec::new();
        for top in (limit.y..=y).rev() {
            if self.is_horizontal_edge_near(top, x) {
                tops.push(top);
                if tops.len() == MAX_CANDIDATES {
                    break;
                }
            }
        }
        let mut bottoms = Vec::new();
        for bottom in y + 1..=limit.bottom() {
            if self.is_horizontal_edge_near(bottom, x) {
                bottoms.push(bottom);
                if bottoms.len() == MAX_CANDIDATES {
                    break;
                }
            }
        }
        let mut lefts = Vec::new();
        for left in (limit.x..=x).rev() {
            if self.is_vertical_edge_near(left, y) {
                lefts.push(left);
                if lefts.len() == MAX_CANDIDATES {
                    break;
                }
            }
        }
        let mut rights = Vec::new();
        for right in x + 1..=limit.right() {
            if self.is_vertical_edge_near(right, y) {
                rights.push(right);
                if rights.len() == MAX_CANDIDATES {
                    break;
                }
            }
        }

        if tops.is_empty() || bottoms.is_empty() || lefts.is_empty() || rights.is_empty() {
            return Vec::new();
        }

        // Every side that could be part of a rectangle, checked once: the
        // number of pixels it lacks, or `NOT_A_SIDE`. Rectangles are then
        // assembled from these tables without touching the image again.
        let mut top_sides = vec![NOT_A_SIDE; tops.len() * SLOTS * SLOTS];
        let mut bottom_sides = vec![NOT_A_SIDE; bottoms.len() * SLOTS * SLOTS];
        for (l, &left) in lefts.iter().enumerate() {
            for (r, &right) in rights.iter().enumerate() {
                if right - left < MIN_SIDE {
                    continue;
                }
                for (t, &top) in tops.iter().enumerate() {
                    top_sides[slot(t, l, r)] = gaps(self.horizontal_side(top, left, right));
                }
                for (b, &bottom) in bottoms.iter().enumerate() {
                    bottom_sides[slot(b, l, r)] = gaps(self.horizontal_side(bottom, left, right));
                }
            }
        }
        let mut left_sides = vec![NOT_A_SIDE; lefts.len() * SLOTS * SLOTS];
        let mut right_sides = vec![NOT_A_SIDE; rights.len() * SLOTS * SLOTS];
        for (t, &top) in tops.iter().enumerate() {
            for (b, &bottom) in bottoms.iter().enumerate() {
                if bottom - top < MIN_SIDE {
                    continue;
                }
                for (l, &left) in lefts.iter().enumerate() {
                    left_sides[slot(l, t, b)] = gaps(self.vertical_side(left, top, bottom));
                }
                for (r, &right) in rights.iter().enumerate() {
                    right_sides[slot(r, t, b)] = gaps(self.vertical_side(right, top, bottom));
                }
            }
        }

        // A box with a border is found several times: along the outside of
        // the border, the inside, and every mix of the two. Sides that close
        // together count as one, and of the rectangles sharing all four only
        // the cleanest is kept (fewest gaps in the outline; the larger one on
        // a tie, which keeps the border in the picture).
        let (top_groups, bottom_groups) = (groups(&tops), groups(&bottoms));
        let (left_groups, right_groups) = (groups(&lefts), groups(&rights));
        let mut found = Vec::new();
        for left_group in &left_groups {
            for right_group in &right_groups {
                for top_group in &top_groups {
                    for bottom_group in &bottom_groups {
                        let mut best: Option<(u32, Rect)> = None;
                        for l in left_group.clone() {
                            for r in right_group.clone() {
                                for t in top_group.clone() {
                                    let top = top_sides[slot(t, l, r)];
                                    if top == NOT_A_SIDE {
                                        continue;
                                    }
                                    for b in bottom_group.clone() {
                                        let sides = [
                                            top,
                                            bottom_sides[slot(b, l, r)],
                                            left_sides[slot(l, t, b)],
                                            right_sides[slot(r, t, b)],
                                        ];
                                        if sides.contains(&NOT_A_SIDE) {
                                            continue;
                                        }
                                        let missing = sides.iter().map(|&side| side as u32).sum();
                                        let rect = Rect::new(
                                            lefts[l],
                                            tops[t],
                                            rights[r] - lefts[l],
                                            bottoms[b] - tops[t],
                                        );
                                        let better = best.is_none_or(|(least, kept)| {
                                            (missing, Reverse(order(&rect)))
                                                < (least, Reverse(order(&kept)))
                                        });
                                        if better {
                                            best = Some((missing, rect));
                                        }
                                    }
                                }
                            }
                        }
                        found.extend(best.map(|(_, rect)| rect));
                    }
                }
            }
        }

        nesting_chain(found)
    }

    /// If the boundary above row `y` is an edge along `x0..x1`, returns how
    /// many of its pixels are *not* on a color change.
    fn horizontal_side(&self, y: i32, x0: i32, x1: i32) -> Option<u32> {
        let corner = corner_allowance(x1 - x0);
        let (inner0, inner1) = (x0 + corner, x1 - corner);
        let covered = self.horizontal_count(y, inner0, inner1);
        side_is_covered(covered, inner1 - inner0)
            .then(|| (x1 - x0) as u32 - self.horizontal_count(y, x0, x1))
    }

    /// If the boundary left of column `x` is an edge along `y0..y1`, returns
    /// how many of its pixels are *not* on a color change.
    fn vertical_side(&self, x: i32, y0: i32, y1: i32) -> Option<u32> {
        let corner = corner_allowance(y1 - y0);
        let (inner0, inner1) = (y0 + corner, y1 - corner);
        let covered = self.vertical_count(x, inner0, inner1);
        side_is_covered(covered, inner1 - inner0)
            .then(|| (y1 - y0) as u32 - self.vertical_count(x, y0, y1))
    }
}

/// The span of `2 * PROBE_REACH + 1` positions centered on `center`, shifted
/// to stay inside `0..limit`.
fn probe_span(center: i32, limit: i32) -> (i32, i32) {
    let length = (2 * PROBE_REACH + 1).min(limit);
    let start = (center - PROBE_REACH).clamp(0, limit - length);
    (start, start + length)
}

fn corner_allowance(side: i32) -> i32 {
    (side / 5).min(CORNER_ALLOWANCE)
}

fn side_is_covered(covered: u32, length: i32) -> bool {
    let length = length as u32;
    let allowed_gap = (SIDE_GAP_BASE + length / 50).min(SIDE_GAP_MAX);
    covered + allowed_gap >= length
}

/// Reduces overlapping candidates to a chain, smallest first, in which every
/// region contains the previous one and is noticeably larger.
fn nesting_chain(rects: Vec<Rect>) -> Vec<Rect> {
    // A dense grid yields hundreds of thousands of candidates, too many to
    // sort on every mouse move. Instead they are dealt into classes of
    // similar area, eight per doubling. Within a class no region is
    // `MIN_GROWTH` larger than another, so each class adds at most one link
    // and needs looking through only once.
    const CLASSES: usize = 64 * 8;
    const _: () = assert!(MIN_GROWTH > 9.0 / 8.0);
    fn class(rect: &Rect) -> usize {
        let area = rect.area().max(8) as u64;
        let doubling = 63 - area.leading_zeros();
        let eighth = (area >> (doubling - 3)) & 7;
        (doubling as usize) * 8 + eighth as usize
    }

    let mut ends = [0usize; CLASSES + 1];
    for rect in &rects {
        ends[class(rect) + 1] += 1;
    }
    for class in 0..CLASSES {
        ends[class + 1] += ends[class];
    }
    let mut starts = ends;
    let mut by_class = rects.clone();
    for rect in &rects {
        let start = &mut starts[class(rect)];
        by_class[*start] = *rect;
        *start += 1;
    }

    let mut chain: Vec<Rect> = Vec::new();
    for class in 0..CLASSES {
        let members = &by_class[ends[class]..ends[class + 1]];
        let next = match chain.last() {
            None => members.iter().min_by_key(|rect| order(rect)),
            Some(last) => {
                let least = last.area() as f64 * MIN_GROWTH;
                members
                    .iter()
                    .filter(|rect| rect.contains_rect(last) && rect.area() as f64 >= least)
                    .min_by_key(|rect| order(rect))
            }
        };
        chain.extend(next.copied());
    }
    chain
}

/// Slots per candidate list in the side tables.
const SLOTS: usize = MAX_CANDIDATES;

/// Marks a side that is not an edge in the side tables.
const NOT_A_SIDE: u16 = u16::MAX;

fn slot(a: usize, b: usize, c: usize) -> usize {
    (a * SLOTS + b) * SLOTS + c
}

fn gaps(side: Option<u32>) -> u16 {
    match side {
        Some(missing) => missing.min(NOT_A_SIDE as u32 - 1) as u16,
        None => NOT_A_SIDE,
    }
}

/// Splits candidate sides (in order of distance) into runs lying within
/// `DUPLICATE_SLACK` of their neighbor: the two edges of one border line.
fn groups(sides: &[i32]) -> Vec<std::ops::Range<usize>> {
    let mut groups = Vec::new();
    let mut start = 0;
    for index in 1..=sides.len() {
        if index == sides.len() || (sides[index] - sides[index - 1]).abs() > DUPLICATE_SLACK {
            groups.push(start..index);
            start = index;
        }
    }
    groups
}

/// Sort key that puts smaller regions first.
fn order(rect: &Rect) -> (i64, i32, i32) {
    (rect.area(), rect.x, rect.y)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BACKGROUND: [u8; 3] = [240, 240, 240];
    const PANEL: [u8; 3] = [255, 255, 255];
    const ACCENT: [u8; 3] = [30, 120, 200];
    const BORDER: [u8; 3] = [150, 150, 150];

    fn canvas() -> Bitmap {
        Bitmap::filled(400, 300, BACKGROUND)
    }

    fn regions(image: &Bitmap, x: i32, y: i32) -> Vec<Rect> {
        let map = EdgeMap::build(image);
        map.regions_at(x, y, map.bounds())
    }

    #[test]
    fn finds_a_filled_box() {
        let mut image = canvas();
        let panel = Rect::new(50, 40, 200, 120);
        image.fill_rect(panel, PANEL);
        let found = regions(&image, 100, 80);
        assert_eq!(found.first(), Some(&panel));
        // The whole image is always the outermost region.
        assert_eq!(found.last(), Some(&image.bounds()));
    }

    #[test]
    fn nested_boxes_come_smallest_first() {
        let mut image = canvas();
        let panel = Rect::new(50, 40, 300, 200);
        let button = Rect::new(80, 70, 90, 30);
        image.fill_rect(panel, PANEL);
        image.fill_rect(button, ACCENT);
        let found = regions(&image, 100, 80);
        assert_eq!(found, vec![button, panel, image.bounds()]);
    }

    #[test]
    fn point_outside_inner_box_only_sees_outer() {
        let mut image = canvas();
        let panel = Rect::new(50, 40, 300, 200);
        let button = Rect::new(80, 70, 90, 30);
        image.fill_rect(panel, PANEL);
        image.fill_rect(button, ACCENT);
        let found = regions(&image, 300, 200);
        assert_eq!(found, vec![panel, image.bounds()]);
    }

    #[test]
    fn bordered_box_reports_its_outer_edge_once() {
        let mut image = canvas();
        let outer = Rect::new(60, 50, 180, 100);
        image.fill_rect(outer, BORDER);
        image.fill_rect(Rect::new(61, 51, 178, 98), PANEL);
        let found = regions(&image, 120, 90);
        assert_eq!(found, vec![outer, image.bounds()]);
    }

    #[test]
    fn rounded_corners_still_match() {
        let mut image = canvas();
        let card = Rect::new(60, 50, 200, 120);
        image.fill_rect(card, PANEL);
        // Knock a 6px triangle out of every corner.
        for i in 0..6 {
            for j in 0..6 - i {
                image.set_rgb(card.x + j, card.y + i, BACKGROUND);
                image.set_rgb(card.right() - 1 - j, card.y + i, BACKGROUND);
                image.set_rgb(card.x + j, card.bottom() - 1 - i, BACKGROUND);
                image.set_rgb(card.right() - 1 - j, card.bottom() - 1 - i, BACKGROUND);
            }
        }
        let found = regions(&image, 150, 100);
        assert_eq!(found.first(), Some(&card));
    }

    #[test]
    fn side_by_side_panes_split_at_the_divider() {
        let mut image = canvas();
        let left = Rect::new(20, 20, 150, 260);
        let right = Rect::new(171, 20, 209, 260);
        image.fill_rect(left, PANEL);
        image.fill_rect(right, PANEL);
        assert_eq!(regions(&image, 60, 100).first(), Some(&left));
        assert_eq!(regions(&image, 300, 100).first(), Some(&right));
    }

    #[test]
    fn faint_separators_are_seen() {
        // A dark theme's panel is only a few levels away from its backdrop.
        let mut image = Bitmap::filled(300, 200, [35, 38, 41]);
        let panel = Rect::new(40, 30, 180, 120);
        image.fill_rect(panel, [42, 46, 50]);
        assert_eq!(regions(&image, 100, 80).first(), Some(&panel));
    }

    #[test]
    fn noise_does_not_invent_regions() {
        let mut image = canvas();
        // A deterministic scatter of single dark pixels, like text or grain.
        let mut seed = 0x2545_f491u32;
        for _ in 0..4000 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let x = (seed % 400) as i32;
            let y = ((seed >> 12) % 300) as i32;
            image.set_rgb(x, y, [20, 20, 20]);
        }
        let found = regions(&image, 200, 150);
        assert_eq!(found, vec![image.bounds()]);
    }

    #[test]
    fn limit_keeps_results_inside_the_window() {
        let mut image = canvas();
        let panel = Rect::new(50, 40, 300, 200);
        let button = Rect::new(80, 70, 90, 30);
        image.fill_rect(panel, PANEL);
        image.fill_rect(button, ACCENT);
        let map = EdgeMap::build(&image);
        // The panel extends past this limit, so only the button qualifies.
        let window = Rect::new(60, 50, 200, 150);
        let found = map.regions_at(100, 80, window);
        assert_eq!(found, vec![button]);
    }

    #[test]
    fn point_outside_limit_yields_nothing() {
        let image = canvas();
        let map = EdgeMap::build(&image);
        assert!(map.regions_at(10, 10, Rect::new(50, 50, 20, 20)).is_empty());
    }

    #[test]
    fn works_at_the_image_border() {
        let mut image = canvas();
        let bar = Rect::new(0, 0, 400, 30);
        image.fill_rect(bar, PANEL);
        let found = regions(&image, 0, 0);
        assert_eq!(found.first(), Some(&bar));
        let found = regions(&image, 399, 299);
        assert_eq!(found.first(), Some(&Rect::new(0, 30, 400, 270)));
    }

    #[test]
    fn a_line_ending_near_a_box_is_not_its_side() {
        // Two stacked panels of different widths share a left edge. The
        // narrow one must not be stretched to the wide one's right edge.
        let mut image = canvas();
        let wide = Rect::new(20, 20, 360, 100);
        let narrow = Rect::new(20, 121, 300, 150);
        image.fill_rect(wide, PANEL);
        image.fill_rect(narrow, PANEL);
        let found = regions(&image, 100, 200);
        assert_eq!(found, vec![narrow, image.bounds()]);
    }

    #[test]
    fn grid_cells_step_up_in_meaningful_sizes() {
        // A 3x3 grid of cells separated by 1px lines.
        let mut image = canvas();
        for row in 0..3 {
            for column in 0..3 {
                image.fill_rect(Rect::new(40 + column * 101, 30 + row * 61, 100, 60), PANEL);
            }
        }
        let found = regions(&image, 190, 120);
        assert_eq!(found.first(), Some(&Rect::new(141, 91, 100, 60)));
        for pair in found.windows(2) {
            assert!(pair[1].contains_rect(&pair[0]));
            assert!(pair[1].area() as f64 >= pair[0].area() as f64 * 1.2);
        }
        assert_eq!(found.last(), Some(&image.bounds()));
    }

    #[test]
    fn the_chain_matches_a_plain_sorted_pass() {
        // What `nesting_chain` computes, written the obvious way.
        fn reference(mut rects: Vec<Rect>) -> Vec<Rect> {
            rects.sort_by_key(order);
            let mut chain: Vec<Rect> = Vec::new();
            for rect in rects {
                let follows = chain.last().is_none_or(|last| {
                    rect.contains_rect(last)
                        && rect.area() as f64 >= last.area() as f64 * MIN_GROWTH
                });
                if follows {
                    chain.push(rect);
                }
            }
            chain
        }

        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut random = |below: i32| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as i32
        };
        for round in 0..200 {
            // Rectangles around one point, as the search produces them.
            let count = 1 + random(if round % 4 == 0 { 400 } else { 12 });
            let rects: Vec<Rect> = (0..count)
                .map(|_| {
                    let (left, top) = (500 - random(60) * 7, 400 - random(60) * 5);
                    let (right, bottom) = (510 + random(60) * 7, 410 + random(60) * 5);
                    Rect::new(left, top, right - left, bottom - top)
                })
                .collect();
            assert_eq!(
                nesting_chain(rects.clone()),
                reference(rects),
                "round {round}"
            );
        }
        assert_eq!(nesting_chain(Vec::new()), Vec::new());
    }

    #[test]
    fn dense_grids_are_searched_quickly() {
        // Spreadsheets and tables: every pair of lines in each direction
        // forms a rectangle, hundreds of thousands in reach of the cursor.
        // The picker runs this search on every mouse move.
        let lined = {
            let mut image = Bitmap::filled(1200, 900, BORDER);
            for row in 0..45 {
                for column in 0..60 {
                    image.fill_rect(Rect::new(column * 20, row * 20, 19, 19), PANEL);
                }
            }
            image
        };
        let checkered = {
            let mut image = Bitmap::filled(1200, 900, PANEL);
            for row in 0..45 {
                for column in 0..60 {
                    if (row + column) % 2 == 0 {
                        image.fill_rect(Rect::new(column * 20, row * 20, 20, 20), ACCENT);
                    }
                }
            }
            image
        };
        for (image, cell) in [
            (lined, Rect::new(600, 440, 19, 19)),
            (checkered, Rect::new(600, 440, 20, 20)),
        ] {
            let map = EdgeMap::build(&image);
            let start = std::time::Instant::now();
            let found = map.regions_at(610, 450, map.bounds());
            let took = start.elapsed();
            assert_eq!(found.first(), Some(&cell));
            assert!(found.len() > 5, "{found:?}");
            // Generous for a slow machine; the search this replaced took
            // minutes here.
            assert!(took.as_millis() < 500, "took {took:?}");
        }
    }

    #[test]
    fn tiny_images_do_not_panic() {
        let image = Bitmap::filled(3, 2, BACKGROUND);
        let map = EdgeMap::build(&image);
        let _ = map.regions_at(1, 1, map.bounds());
    }
}
