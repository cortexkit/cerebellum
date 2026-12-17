use std::{cmp::Ordering, collections::HashSet};

use super::{OutlinePass, Pass, PictureTextFacts, RawLineGeometry, RawQuad, RawRect};

const MAX_LINES: usize = 128;
const MAX_OUTLINES: usize = 128;
const MAX_WORDS: usize = 64;
const MAX_RAW_LABEL_BYTES: usize = 512;

/// Validated text observations in display order, with duplicate rows removed.
pub struct PictureTextRows {
    rows: Vec<PictureTextRow>,
    omitted: bool,
}

/// Text read from a picture, not an element or an action target.
pub struct PictureTextRow {
    bounds: RoundedBounds,
    label: String,
    inside_rectangle: bool,
}

impl PictureTextRows {
    /// Validate raw facts in the released JPEG's own width and height.
    pub fn from_facts(facts: PictureTextFacts, width: u32, height: u32) -> Self {
        let Pass::Completed(text) = facts.text else {
            return Self {
                rows: Vec::new(),
                omitted: false,
            };
        };
        let Some(word_rotation) = WordRotation::from_degrees(text.text_angle_deg) else {
            return Self {
                rows: Vec::new(),
                omitted: true,
            };
        };

        let image = ImageSize {
            width: f64::from(width),
            height: f64::from(height),
        };
        let outlines: Vec<_> = match facts.outlines {
            OutlinePass::Completed(quads) => quads
                .into_iter()
                .take(MAX_OUTLINES)
                .filter_map(|quad| {
                    let (corners, _) = near_axis_quad(quad, image)?;
                    Outline::from_corners(corners)
                })
                .collect(),
            OutlinePass::Failed | OutlinePass::NotRun => Vec::new(),
        };
        let mut omitted = text.offered_over_cap
            || text.oversized_labels_skipped > 0
            || text.lines.len() > MAX_LINES;
        let mut rows = Vec::new();
        for line in text.lines.into_iter().take(MAX_LINES) {
            if line.label.len() > MAX_RAW_LABEL_BYTES {
                omitted = true;
                continue;
            }
            if line.label.trim().is_empty() {
                continue;
            }
            let bounds = match line.geometry {
                RawLineGeometry::MacQuad(quad) => near_axis_quad(quad, image).map(|(_, rect)| rect),
                RawLineGeometry::WindowsWords(words) => word_union(&words, image, word_rotation),
            };
            let Some(bounds) = bounds else {
                omitted = true;
                continue;
            };
            let inside_rectangle = uniquely_enclosed(bounds, &outlines);
            rows.push(PictureTextRow {
                bounds: bounds.round_out(),
                label: line.label,
                inside_rectangle,
            });
        }
        rows.sort_unstable_by(|a, b| {
            (a.bounds, !a.inside_rectangle, a.label.as_bytes()).cmp(&(
                b.bounds,
                !b.inside_rectangle,
                b.label.as_bytes(),
            ))
        });
        // Enclosed rows sort first, but different labels of that kind can
        // separate a row from its plain duplicate. Borrow labels for the keys.
        let keep: Vec<_> = {
            let mut seen = HashSet::new();
            rows.iter()
                .map(|row| seen.insert((row.bounds, row.label.as_str())))
                .collect()
        };
        let rows = rows
            .into_iter()
            .zip(keep)
            .filter_map(|(row, keep)| keep.then_some(row))
            .collect();
        Self { rows, omitted }
    }

    pub fn rows(&self) -> &[PictureTextRow] {
        &self.rows
    }

    pub fn omitted(&self) -> bool {
        self.omitted
    }
}

impl PictureTextRow {
    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn inside_rectangle(&self) -> bool {
        self.inside_rectangle
    }

    /// Outward-rounded, half-open `(top, left, bottom, right)` in JPEG pixels.
    #[cfg(any(test, feature = "test-support"))]
    pub fn bounds(&self) -> (u32, u32, u32, u32) {
        let RoundedBounds {
            top,
            left,
            bottom,
            right,
        } = self.bounds;
        (top, left, bottom, right)
    }
}

type Point = (f64, f64);
type Corners = [Point; 4];

#[derive(Clone, Copy)]
struct ImageSize {
    width: f64,
    height: f64,
}

impl ImageSize {
    fn contains(self, (x, y): Point) -> bool {
        (0.0..=self.width).contains(&x) && (0.0..=self.height).contains(&y)
    }
}

#[derive(Clone, Copy)]
struct PixelBox {
    top: f64,
    left: f64,
    bottom: f64,
    right: f64,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct RoundedBounds {
    top: u32,
    left: u32,
    bottom: u32,
    right: u32,
}

impl PixelBox {
    fn corners(self) -> Corners {
        [
            (self.left, self.top),
            (self.right, self.top),
            (self.right, self.bottom),
            (self.left, self.bottom),
        ]
    }

    fn nonempty(self) -> bool {
        self.left < self.right && self.top < self.bottom
    }

    fn union(self, other: Self) -> Self {
        Self {
            top: self.top.min(other.top),
            left: self.left.min(other.left),
            bottom: self.bottom.max(other.bottom),
            right: self.right.max(other.right),
        }
    }

    fn round_out(self) -> RoundedBounds {
        RoundedBounds {
            top: self.top.floor() as u32,
            left: self.left.floor() as u32,
            bottom: self.bottom.ceil() as u32,
            right: self.right.ceil() as u32,
        }
    }
}

fn near_axis_quad(quad: RawQuad, image: ImageSize) -> Option<(Corners, PixelBox)> {
    let normalized = [
        quad.top_left,
        quad.top_right,
        quad.bottom_right,
        quad.bottom_left,
    ];
    // Test the raw range before the y flip, which could round a point just
    // outside the image onto its edge.
    let unit = 0.0..=1.0;
    if !normalized
        .iter()
        .all(|(x, y)| unit.contains(x) && unit.contains(y))
    {
        return None;
    }
    let corners = normalized.map(|(x, y)| (x * image.width, (1.0 - y) * image.height));
    let envelope = corners
        .map(|(x, y)| PixelBox {
            top: y,
            left: x,
            bottom: y,
            right: x,
        })
        .into_iter()
        .reduce(PixelBox::union)?;
    let near_axis = corners
        .into_iter()
        .zip(envelope.corners())
        .all(|((x, y), (ex, ey))| (x - ex).abs() <= 1.0 && (y - ey).abs() <= 1.0);
    (envelope.nonempty() && near_axis).then_some((corners, envelope))
}

#[derive(Clone, Copy)]
enum WordRotation {
    Identity,
    ClockwiseQuarter,
    Half,
    CounterclockwiseQuarter,
    Oblique { sin: f64, cos: f64 },
}

impl WordRotation {
    fn from_degrees(angle: Option<f64>) -> Option<Self> {
        let angle = angle.unwrap_or(0.0);
        if !angle.is_finite() {
            return None;
        }
        let angle = angle % 360.0;
        let angle = if angle > 180.0 {
            angle - 360.0
        } else if angle < -180.0 {
            angle + 360.0
        } else {
            angle
        };
        Some(match angle {
            0.0 => Self::Identity,
            90.0 => Self::ClockwiseQuarter,
            180.0 | -180.0 => Self::Half,
            -90.0 => Self::CounterclockwiseQuarter,
            angle => {
                let (sin, cos) = angle.to_radians().sin_cos();
                Self::Oblique { sin, cos }
            }
        })
    }

    fn apply(self, (x, y): Point, image: ImageSize) -> Point {
        // Windows reports the clockwise rotation needed to overlay its words on
        // the image. In y-down JPEG coordinates, a positive angle turns right toward down.
        let cx = image.width / 2.0;
        let cy = image.height / 2.0;
        match self {
            Self::Identity => (x, y),
            // Exact axis swaps and reflections avoid trigonometric drift at image edges.
            Self::ClockwiseQuarter => ((cx + cy) - y, (cy - cx) + x),
            Self::Half => (image.width - x, image.height - y),
            Self::CounterclockwiseQuarter => ((cx - cy) + y, (cy + cx) - x),
            Self::Oblique { sin, cos } => {
                let dx = x - cx;
                let dy = y - cy;
                (cx + (dx * cos - dy * sin), cy + (dx * sin + dy * cos))
            }
        }
    }
}

fn word_bounds(word: &RawRect, image: ImageSize, rotation: WordRotation) -> Option<PixelBox> {
    let right = word.x + word.width;
    let bottom = word.y + word.height;
    if !word.width.is_finite()
        || !word.height.is_finite()
        || word.width <= 0.0
        || word.height <= 0.0
        || !image.contains((word.x, word.y))
        || !image.contains((right, bottom))
    {
        return None;
    }
    let bounds = PixelBox {
        top: word.y,
        left: word.x,
        bottom,
        right,
    };
    if matches!(rotation, WordRotation::Identity) {
        return Some(bounds);
    }
    if !bounds.nonempty() {
        return None;
    }
    let corners = bounds.corners().map(|point| rotation.apply(point, image));
    if !corners.into_iter().all(|point| image.contains(point)) {
        return None;
    }
    // Floating point can collapse a very small word even after raw validation.
    let [a, b, c, d] = corners;
    if ![
        cross(a, b, c),
        cross(b, c, d),
        cross(c, d, a),
        cross(d, a, b),
    ]
    .into_iter()
    .all(|turn| turn > 0.0)
    {
        return None;
    }
    corners
        .map(|(x, y)| PixelBox {
            top: y,
            left: x,
            bottom: y,
            right: x,
        })
        .into_iter()
        .reduce(PixelBox::union)
}

fn word_union(words: &[RawRect], image: ImageSize, rotation: WordRotation) -> Option<PixelBox> {
    let [first, rest @ ..] = words else {
        return None;
    };
    if words.len() > MAX_WORDS {
        return None;
    }
    let bounds = rest
        .iter()
        .try_fold(word_bounds(first, image, rotation)?, |a, b| {
            Some(a.union(word_bounds(b, image, rotation)?))
        })?;
    bounds.nonempty().then_some(bounds)
}

struct Outline {
    corners: Corners,
    area: f64,
    forward: bool,
}

fn edges(corners: &Corners) -> impl Iterator<Item = (Point, Point)> + '_ {
    let &[a, b, c, d] = corners;
    [(a, b), (b, c), (c, d), (d, a)].into_iter()
}

fn cross(a: Point, b: Point, p: Point) -> f64 {
    (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0)
}

impl Outline {
    fn from_corners(corners: Corners) -> Option<Self> {
        if edges(&corners).any(|(a, b)| (b.0 - a.0).hypot(b.1 - a.1) < 8.0) {
            return None;
        }
        let [a, b, c, d] = corners;
        let turns = [
            cross(a, b, c),
            cross(b, c, d),
            cross(c, d, a),
            cross(d, a, b),
        ];
        // All four cross products must be strictly positive or all strictly
        // negative. This rejects crossed edges, inward corners and flat turns.
        let forward = turns.iter().all(|&turn| turn > 0.0);
        if !forward && !turns.iter().all(|&turn| turn < 0.0) {
            return None;
        }
        Some(Self {
            corners,
            area: (cross(a, b, c) + cross(a, c, d)).abs() / 2.0,
            forward,
        })
    }

    fn contains_box(&self, bounds: PixelBox) -> bool {
        let points = bounds.corners();
        edges(&self.corners).all(|(a, b)| {
            points.iter().all(|&p| {
                let side = cross(a, b, p);
                if self.forward {
                    side >= 0.0
                } else {
                    side <= 0.0
                }
            })
        })
    }
}

fn uniquely_enclosed(bounds: PixelBox, outlines: &[Outline]) -> bool {
    let mut smallest = f64::INFINITY;
    let mut unique = false;
    for outline in outlines
        .iter()
        .filter(|outline| outline.contains_box(bounds))
    {
        match outline.area.total_cmp(&smallest) {
            Ordering::Less => {
                smallest = outline.area;
                unique = true;
            }
            Ordering::Equal => unique = false,
            Ordering::Greater => {}
        }
    }
    unique
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::picture_text::{RawLine, TextPass};

    const W: u32 = 128;
    const H: u32 = 64;

    fn rect(left: f64, top: f64, right: f64, bottom: f64) -> PixelBox {
        PixelBox {
            top,
            left,
            bottom,
            right,
        }
    }

    fn quad([tl, tr, br, bl]: Corners) -> RawQuad {
        let norm = |(x, y): Point| (x / f64::from(W), 1.0 - y / f64::from(H));
        RawQuad {
            top_left: norm(tl),
            top_right: norm(tr),
            bottom_right: norm(br),
            bottom_left: norm(bl),
        }
    }

    fn mac(label: &str, corners: Corners) -> RawLine {
        RawLine {
            label: label.to_owned(),
            geometry: RawLineGeometry::MacQuad(quad(corners)),
        }
    }

    fn words(label: &str, words: Vec<RawRect>) -> RawLine {
        RawLine {
            label: label.to_owned(),
            geometry: RawLineGeometry::WindowsWords(words),
        }
    }

    fn word(x: f64, y: f64, width: f64, height: f64) -> RawRect {
        RawRect {
            x,
            y,
            width,
            height,
        }
    }

    fn facts(lines: Vec<RawLine>, outlines: OutlinePass, angle: Option<f64>) -> PictureTextFacts {
        PictureTextFacts {
            text: Pass::Completed(TextPass {
                lines,
                offered_over_cap: false,
                oversized_labels_skipped: 0,
                text_angle_deg: angle,
            }),
            outlines,
        }
    }

    fn rows(lines: Vec<RawLine>, outlines: Vec<RawQuad>) -> PictureTextRows {
        PictureTextRows::from_facts(facts(lines, OutlinePass::Completed(outlines), None), W, H)
    }

    #[test]
    fn rotated_polygon_contains_box_corners_not_the_entire_envelope() {
        let [a, b, c, d] = [(20.0, 10.0), (30.0, 20.0), (20.0, 30.0), (10.0, 20.0)];
        for corners in [[a, b, c, d], [a, d, c, b]] {
            let outline = Outline::from_corners(corners).unwrap();
            assert!(outline.contains_box(rect(15.0, 15.0, 25.0, 25.0)));
            assert!(!outline.contains_box(rect(11.0, 11.0, 13.0, 13.0)));
        }
    }

    #[test]
    fn crossing_named_corners_are_not_reordered_into_an_outline() {
        let [a, b, c, d] = rect(10.0, 10.0, 26.0, 26.0).corners();
        assert!(Outline::from_corners([a, c, b, d]).is_none());
        for (corners, enclosed) in [([a, c, b, d], false), ([a, b, c, d], true)] {
            let rows = rows(
                vec![mac("Read", rect(12.0, 12.0, 18.0, 16.0).corners())],
                vec![quad(corners)],
            );
            assert_eq!(rows.rows().len(), 1);
            assert_eq!(rows.rows()[0].inside_rectangle(), enclosed);
            assert!(!rows.omitted());
        }
    }

    #[test]
    fn image_edges_are_valid_but_a_point_just_outside_is_not() {
        let full = rect(0.0, 0.0, 128.0, 64.0).corners();
        let edge_rows = rows(
            vec![
                mac("Mac", full),
                words("Windows", vec![word(0.0, 0.0, 128.0, 64.0)]),
            ],
            vec![quad(full)],
        );
        assert!(!edge_rows.omitted());
        assert_eq!(edge_rows.rows().len(), 2);
        for row in edge_rows.rows() {
            assert_eq!(row.bounds(), (0, 0, 64, 128));
            assert!(row.inside_rectangle());
        }

        let mut outside = quad(full);
        outside.bottom_left.1 = -f64::EPSILON / 4.0;
        let outside_rows = rows(
            vec![
                RawLine {
                    label: "Outside".to_owned(),
                    geometry: RawLineGeometry::MacQuad(outside),
                },
                words("Past right", vec![word(0.0, 0.0, 128.001, 64.0)]),
                words("Past left", vec![word(-0.001, 0.0, 1.0, 1.0)]),
            ],
            vec![],
        );
        assert!(outside_rows.rows().is_empty());
        assert!(outside_rows.omitted());
    }

    fn slanted_left_outline() -> RawQuad {
        quad([(10.75, 10.0), (30.0, 10.0), (30.0, 42.0), (10.0, 42.0)])
    }

    #[test]
    fn sliver_outside_the_outline_is_plain_even_at_the_same_rounded_box() {
        for (left, enclosed) in [(10.5, false), (10.625, true)] {
            let rows = rows(
                vec![mac("Read", rect(left, 18.0, 16.0, 22.0).corners())],
                vec![slanted_left_outline()],
            );
            assert_eq!(rows.rows().len(), 1);
            assert_eq!(rows.rows()[0].bounds(), (18, 10, 22, 16));
            assert_eq!(rows.rows()[0].inside_rectangle(), enclosed);
            assert!(!rows.omitted());
        }
    }

    #[test]
    fn rotated_or_short_outline_loses_enclosure_without_an_omission() {
        let outline_cases = [
            (
                [(20.0, 10.0), (30.0, 20.0), (20.0, 30.0), (10.0, 20.0)],
                false,
            ),
            (rect(16.0, 12.0, 23.99, 32.0).corners(), false),
            (rect(16.0, 12.0, 24.0, 32.0).corners(), true),
        ];
        for (corners, enclosed) in outline_cases {
            let rows = rows(
                vec![mac("Read", rect(18.0, 18.0, 22.0, 22.0).corners())],
                vec![quad(corners)],
            );
            assert_eq!(rows.rows().len(), 1);
            assert_eq!(rows.rows()[0].inside_rectangle(), enclosed);
            assert!(!rows.omitted());
        }
    }

    #[test]
    fn degenerate_and_concave_polygons_are_not_outlines() {
        for corners in [
            [(10.0, 10.0), (20.0, 10.0), (30.0, 10.0), (10.0, 26.0)],
            [(10.0, 10.0), (30.0, 10.0), (16.0, 16.0), (10.0, 26.0)],
        ] {
            assert!(Outline::from_corners(corners).is_none());
        }
    }

    #[test]
    fn only_a_tie_for_the_smallest_area_removes_enclosure() {
        let big1 = rect(8.0, 8.0, 40.0, 40.0).corners();
        let big2 = rect(10.0, 10.0, 42.0, 42.0).corners();
        let small = rect(14.0, 14.0, 24.0, 26.0).corners();
        let mut less_area_same_envelope = big1;
        less_area_same_envelope[0] = (9.0, 9.0);
        for (quads, enclosed) in [
            (vec![big1, big2], false),
            (vec![big1, big2, small], true),
            (vec![small, big2, big1], true),
            (vec![big1, less_area_same_envelope], true),
        ] {
            let rows = rows(
                vec![mac("Read", rect(16.0, 16.0, 20.0, 20.0).corners())],
                quads.into_iter().map(quad).collect(),
            );
            assert_eq!(rows.rows().len(), 1);
            assert_eq!(rows.rows()[0].inside_rectangle(), enclosed);
            assert!(!rows.omitted());
        }
    }

    #[test]
    fn enclosed_duplicate_wins_even_with_another_label_between_variants() {
        let enclosed = rect(10.625, 18.0, 16.0, 22.0).corners();
        let plain = rect(10.5, 18.0, 16.0, 22.0).corners();
        let rows = rows(
            vec![mac("A", plain), mac("B", enclosed), mac("A", enclosed)],
            vec![slanted_left_outline()],
        );
        let actual: Vec<_> = rows
            .rows()
            .iter()
            .map(|r| (r.bounds(), r.label(), r.inside_rectangle()))
            .collect();
        assert_eq!(
            actual,
            [((18, 10, 22, 16), "A", true), ((18, 10, 22, 16), "B", true)]
        );
        assert!(!rows.omitted());
    }

    #[test]
    fn sort_uses_all_rounded_edges_then_label_and_keeps_distinct_positions() {
        let rows = rows(
            vec![
                words("Later top", vec![word(0.0, 9.0, 2.0, 2.0)]),
                words("Later bottom", vec![word(8.0, 8.0, 1.0, 3.0)]),
                words("Later right", vec![word(8.0, 8.0, 3.0, 2.0)]),
                words("ä", vec![word(8.0, 8.0, 2.0, 2.0)]),
                words("z", vec![word(8.0, 8.0, 2.0, 2.0)]),
                words("z", vec![word(5.0, 8.0, 2.0, 2.0)]),
            ],
            vec![],
        );
        let actual: Vec<_> = rows
            .rows()
            .iter()
            .map(|r| (r.bounds(), r.label()))
            .collect();
        assert_eq!(
            actual,
            [
                ((8, 5, 10, 7), "z"),
                ((8, 8, 10, 10), "z"),
                ((8, 8, 10, 10), "ä"),
                ((8, 8, 10, 11), "Later right"),
                ((8, 8, 11, 9), "Later bottom"),
                ((9, 0, 11, 2), "Later top"),
            ]
        );
        assert!(!rows.omitted());
    }

    #[test]
    fn windows_3_3_degree_label_overlays_at_two_released_image_sizes() {
        // The same off-center rectangle moves differently around each image center.
        for (width, height, angle, expected) in [
            (128, 64, 3.3, (17, 20, 28, 57)),
            (128, 64, -3.3, (20, 19, 31, 56)),
            (256, 128, 3.3, (13, 22, 24, 59)),
            (256, 128, -3.3, (24, 17, 35, 55)),
            (256, 128, 363.3, (13, 22, 24, 59)),
            (256, 128, -363.3, (24, 17, 35, 55)),
        ] {
            let rows = PictureTextRows::from_facts(
                facts(
                    vec![words("Save copy", vec![word(20.0, 20.0, 36.0, 8.0)])],
                    OutlinePass::NotRun,
                    Some(angle),
                ),
                width,
                height,
            );
            let actual: Vec<_> = rows.rows().iter().map(PictureTextRow::bounds).collect();
            assert_eq!(actual, [expected], "{width}x{height}, {angle} degrees");
            assert!(!rows.omitted());
        }
    }

    #[test]
    fn windows_rotation_unions_corrected_words_not_the_raw_line_envelope() {
        for angle in [30.0, -330.0] {
            let rows = PictureTextRows::from_facts(
                facts(
                    vec![words(
                        "Save copy",
                        vec![word(20.0, 48.0, 14.0, 7.0), word(68.0, 57.0, 22.0, 12.0)],
                    )],
                    OutlinePass::NotRun,
                    Some(angle),
                ),
                200,
                100,
            );
            assert_eq!(rows.rows().len(), 1);
            // Rotating the empty corners of the line envelope would give (8, 21, 62, 93).
            assert_eq!(rows.rows()[0].bounds(), (8, 28, 62, 88));
            assert!(!rows.omitted());
        }
    }

    #[test]
    fn windows_rotation_omits_only_rows_with_bad_raw_or_corrected_words() {
        let rows = PictureTextRows::from_facts(
            facts(
                vec![
                    words("Save copy", vec![word(20.0, 20.0, 36.0, 8.0)]),
                    words(
                        "Partly outside after rotation",
                        vec![word(48.0, 11.0, 6.0, 8.0), word(0.0, 1.0, 6.0, 8.0)],
                    ),
                    // This word would fit after rotation, but its source is out of bounds.
                    words("Raw outside", vec![word(-0.5, 16.0, 6.0, 6.0)]),
                    words("Infinite width", vec![word(20.0, 20.0, f64::INFINITY, 8.0)]),
                    words("NaN origin", vec![word(f64::NAN, 20.0, 10.0, 8.0)]),
                    words(
                        "Collapsed after rotation",
                        vec![word(2.0, 20.0, f64::EPSILON * 2.0, 4.0)],
                    ),
                    mac("Mac", rect(12.0, 8.0, 24.0, 16.0).corners()),
                ],
                OutlinePass::Completed(vec![quad(rect(8.0, 4.0, 28.0, 20.0).corners())]),
                Some(3.3),
            ),
            W,
            H,
        );
        let actual: Vec<_> = rows
            .rows()
            .iter()
            .map(|r| (r.label(), r.bounds(), r.inside_rectangle()))
            .collect();
        assert_eq!(
            actual,
            [
                ("Mac", (8, 12, 16, 24), true),
                ("Save copy", (17, 20, 28, 57), false),
            ]
        );
        assert!(rows.omitted());
    }

    #[test]
    fn nonfinite_windows_angles_omit_the_entire_pass() {
        for angle in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let rows = PictureTextRows::from_facts(
                facts(
                    vec![
                        words("A", vec![word(10.0, 8.0, 4.0, 4.0)]),
                        words("B", vec![word(20.0, 8.0, 4.0, 4.0)]),
                    ],
                    OutlinePass::NotRun,
                    Some(angle),
                ),
                W,
                H,
            );
            assert!(rows.rows().is_empty(), "{angle}");
            assert!(rows.omitted(), "{angle}");
        }
    }

    #[test]
    fn windows_none_zero_and_full_turns_keep_exact_bounds() {
        for angle in [
            None,
            Some(0.0),
            Some(-0.0),
            Some(360.0),
            Some(-360.0),
            Some(360.0 * 2.0_f64.powi(1000)),
        ] {
            let rows = PictureTextRows::from_facts(
                facts(
                    vec![words(
                        "Save copy",
                        vec![word(0.0, 0.0, 20.25, 16.0), word(32.75, 4.0, 31.25, 9.0)],
                    )],
                    OutlinePass::NotRun,
                    angle,
                ),
                W,
                H,
            );
            assert_eq!(rows.rows().len(), 1, "{angle:?}");
            assert_eq!(rows.rows()[0].bounds(), (0, 0, 16, 64), "{angle:?}");
            assert!(!rows.omitted(), "{angle:?}");
        }
    }

    #[test]
    fn windows_cardinal_rotations_keep_exact_edges() {
        for (angle, expected) in [
            (90.0, (0, 86, 20, 96)),
            (-90.0, (44, 32, 64, 42)),
            (180.0, (54, 76, 64, 96)),
            (-180.0, (54, 76, 64, 96)),
            (-270.0, (0, 86, 20, 96)),
            (270.0, (44, 32, 64, 42)),
            (450.0, (0, 86, 20, 96)),
        ] {
            let rows = PictureTextRows::from_facts(
                facts(
                    vec![words("Edge", vec![word(32.0, 0.0, 20.0, 10.0)])],
                    OutlinePass::NotRun,
                    Some(angle),
                ),
                W,
                H,
            );
            assert_eq!(rows.rows().len(), 1, "{angle} degrees");
            assert_eq!(rows.rows()[0].bounds(), expected, "{angle} degrees");
            assert!(!rows.omitted(), "{angle} degrees");
        }
    }

    #[test]
    fn windows_words_are_unioned_before_rounding_and_invalid_words_omit_the_line() {
        let good = || {
            words(
                "Union",
                vec![word(12.125, 6.875, 3.0, 8.25), word(2.875, 8.0, 3.0, 2.0)],
            )
        };
        let valid = rows(
            vec![
                good(),
                words(
                    "64 words",
                    (0..64).map(|_| word(2.0, 2.0, 1.0, 1.0)).collect(),
                ),
            ],
            vec![],
        );
        assert_eq!(valid.rows().len(), 2);
        assert_eq!(valid.rows()[1].bounds(), (6, 2, 16, 16));
        assert!(!valid.omitted());

        for invalid in [
            words("Empty", vec![]),
            words(
                "65 words",
                (0..65).map(|_| word(2.0, 2.0, 1.0, 1.0)).collect(),
            ),
            words(
                "Zero width",
                vec![word(2.0, 2.0, 1.0, 1.0), word(3.0, 3.0, 0.0, 1.0)],
            ),
            words(
                "Inverted",
                vec![word(2.0, 2.0, 1.0, 1.0), word(3.0, 3.0, 1.0, -1.0)],
            ),
            words(
                "Non-finite",
                vec![word(2.0, 2.0, 1.0, 1.0), word(3.0, 3.0, f64::NAN, 1.0)],
            ),
        ] {
            let rows = rows(vec![good(), invalid], vec![]);
            assert_eq!(rows.rows().len(), 1);
            assert_eq!(rows.rows()[0].label(), "Union");
            assert_eq!(rows.rows()[0].bounds(), (6, 2, 16, 16));
            assert!(rows.omitted());
        }
    }

    #[test]
    fn mac_quad_offsets_are_checked_per_axis_with_an_inclusive_one_pixel_limit() {
        let [_, b, c, d] = rect(12.0, 8.0, 28.0, 24.0).corners();
        let valid = rows(vec![mac("Read", [(13.0, 9.0), b, c, d])], vec![]);
        assert_eq!(valid.rows().len(), 1);
        assert_eq!(valid.rows()[0].bounds(), (8, 12, 24, 28));
        assert!(!valid.omitted());

        let invalid = rows(vec![mac("Read", [(13.01, 8.0), b, c, d])], vec![]);
        assert!(invalid.rows().is_empty());
        assert!(invalid.omitted());
    }

    #[test]
    fn non_finite_and_empty_mac_text_boxes_are_omissions() {
        for corners in [
            rect(12.0, 8.0, 12.0, 24.0).corners(),
            [(f64::NAN, 8.0), (28.0, 8.0), (28.0, 24.0), (12.0, 24.0)],
        ] {
            let rows = rows(vec![mac("Read", corners)], vec![]);
            assert!(rows.rows().is_empty());
            assert!(rows.omitted());
        }
    }

    #[test]
    fn raw_label_limit_precedes_the_whitespace_check() {
        let at_limit = "é".repeat(256);
        for (label, omitted) in [(" \t\n".to_owned(), false), (" ".repeat(513), true)] {
            let rows = rows(
                vec![
                    words(&label, vec![]),
                    words(&at_limit, vec![word(2.0, 2.0, 2.0, 2.0)]),
                ],
                vec![],
            );
            assert_eq!(rows.rows().len(), 1);
            assert_eq!(rows.rows()[0].label(), at_limit);
            assert_eq!(rows.omitted(), omitted);
        }
    }

    #[test]
    fn text_pass_limits_are_omissions_but_outline_pass_failure_is_not() {
        for (over_cap, oversized, omitted) in [(false, 0, false), (true, 0, true), (false, 1, true)]
        {
            let facts = PictureTextFacts {
                text: Pass::Completed(TextPass {
                    lines: vec![words("Read", vec![word(2.0, 2.0, 2.0, 2.0)])],
                    offered_over_cap: over_cap,
                    oversized_labels_skipped: oversized,
                    text_angle_deg: None,
                }),
                outlines: OutlinePass::Failed,
            };
            let rows = PictureTextRows::from_facts(facts, W, H);
            assert_eq!(rows.rows().len(), 1);
            assert!(!rows.rows()[0].inside_rectangle());
            assert_eq!(rows.omitted(), omitted);
        }
    }
}
