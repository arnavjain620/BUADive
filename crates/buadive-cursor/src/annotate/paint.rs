//! Shapes, label positions and drawing. Positions are in screen points.
use super::{parse_color, AnnotationItem, Area, MarkShape};
use crate::typography::{draw_text, fit, inter, measure_text};
use anyhow::{anyhow, Result};
use fontdue::Font;
use tiny_skia::{Color, FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Stroke, Transform};

type Point = (f32, f32);
type Rgb = (u8, u8, u8);
/// Finds the display at a point.
pub type Screens = fn(i32, i32) -> Option<Area>;

const STROKE: f32 = 3.;
const HEAD: f32 = 17.;
const TEXT: f32 = 14.;
const LINE: f32 = 19.;
const PAD: Point = (11., 6.);
const LABEL_WIDTH: f32 = 280.;
const LABEL_LINES: usize = 4;
/// Space between a mark and its label.
const GAP: f32 = 9.;
/// Arrows shorter than this are hard to see.
const SHORT: f32 = 64.;
/// How far an arrow goes out to the side when its ends are close to each other.
const BOW: f32 = 26.;
/// Radius of a number on a corner.
const DISC: f32 = 12.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub l: f32,
    pub t: f32,
    pub r: f32,
    pub b: f32,
}

impl Rect {
    fn new(l: f32, t: f32, w: f32, h: f32) -> Self {
        Self { l, t, r: l + w, b: t + h }
    }

    fn grown(self, by: f32) -> Self {
        Self { l: self.l - by, t: self.t - by, r: self.r + by, b: self.b + by }
    }

    fn center(self) -> Point {
        ((self.l + self.r) / 2., (self.t + self.b) / 2.)
    }

    fn holds(self, (x, y): Point) -> bool {
        x > self.l && x < self.r && y > self.t && y < self.b
    }

    /// The area two of them share.
    fn shared(self, o: Self) -> f32 {
        (self.r.min(o.r) - self.l.max(o.l)).max(0.) * (self.b.min(o.b) - self.t.max(o.t)).max(0.)
    }
}

impl From<Area> for Rect {
    fn from((l, t, r, b): Area) -> Self {
        Self { l: l as f32, t: t as f32, r: r as f32, b: b as f32 }
    }
}

/// What the mark is about: the area it surrounds, or where an arrow points.
pub fn target(item: &AnnotationItem) -> Rect {
    match item {
        AnnotationItem::Box { x, y, width, height, .. } | AnnotationItem::Mark { x, y, width, height, .. } =>
            Rect::new(*x as f32, *y as f32, (*width).max(6) as f32, (*height).max(6) as f32),
        AnnotationItem::Circle { cx, cy, rx, ry, .. } => {
            let (rx, ry) = (rx.abs().max(6), ry.unwrap_or(*rx).abs().max(6));
            Rect::from((cx - rx, cy - ry, cx + rx, cy + ry))
        }
        AnnotationItem::Arrow { to_x, to_y, .. } => Rect::from((*to_x, *to_y, *to_x, *to_y)).grown(6.),
        AnnotationItem::Label { x, y, .. } => Rect::new(*x as f32, *y as f32, 1., 1.),
        AnnotationItem::Line { points, .. } => points.iter().fold(None, |all: Option<Rect>, &(x, y)| {
            let (x, y) = (x as f32, y as f32);
            Some(all.map_or(Rect::new(x, y, 1., 1.), |a| Rect { l: a.l.min(x), t: a.t.min(y), r: a.r.max(x), b: a.b.max(y) }))
        }).unwrap_or(Rect::new(0., 0., 1., 1.)),
    }
}

/// What has to stay in place under a mark, and whether it is where an arrow starts.
#[cfg(target_os = "macos")]
pub fn attached(item: &AnnotationItem) -> Vec<(bool, Rect)> {
    let AnnotationItem::Arrow { from_area, to_area, .. } = item else { return vec![(false, target(item))] };
    // A point says little about what it is on.
    let whole = |a: Area| if is_point(a.into()) { Rect::from(a).grown(6.) } else { a.into() };
    let tip = to_area.map_or_else(|| target(item), whole);
    std::iter::once((false, tip)).chain(from_area.map(|a| (true, whole(a)))).collect()
}

fn color(item: &AnnotationItem) -> Rgb {
    match item {
        AnnotationItem::Mark { shape: MarkShape::Marker, color: None, .. } => parse_color(Some("yellow")),
        AnnotationItem::Box { color, .. } | AnnotationItem::Circle { color, .. } | AnnotationItem::Arrow { color, .. }
        | AnnotationItem::Line { color, .. } | AnnotationItem::Label { color, .. } | AnnotationItem::Mark { color, .. } =>
            parse_color(color.as_deref()),
    }
}

/// The number drawn on a corner, and whether the mark has nothing else to say.
fn number(item: &AnnotationItem) -> Option<u32> {
    match item {
        AnnotationItem::Mark { shape: MarkShape::Step(n), .. } => Some(*n),
        AnnotationItem::Box { label: Some(label), .. } => label.strip_prefix('#')?.parse().ok(),
        _ => None,
    }
}

fn label(item: &AnnotationItem) -> Option<&str> {
    let text = match item {
        AnnotationItem::Box { .. } if number(item).is_some() => return None,
        AnnotationItem::Box { label, .. } | AnnotationItem::Circle { label, .. } | AnnotationItem::Arrow { label, .. }
        | AnnotationItem::Mark { label, .. } => label.as_deref()?,
        AnnotationItem::Label { text, .. } => text.as_str(),
        AnnotationItem::Line { .. } => return None,
    };
    Some(text.trim()).filter(|t| !t.is_empty())
}

fn rounded(a: Rect, radius: f32) -> Vec<Point> {
    let r = radius.min((a.r - a.l) / 2.).min((a.b - a.t) / 2.);
    let mut line = vec![];
    for (x, y, from) in [(a.l + r, a.t + r, 180f32), (a.r - r, a.t + r, 270.), (a.r - r, a.b - r, 0.), (a.l + r, a.b - r, 90.)] {
        for step in 0..=6 {
            let angle = (from + step as f32 * 15.).to_radians();
            line.push((x + r * angle.cos(), y + r * angle.sin()));
        }
    }
    line.push(line[0]);
    line
}

fn ellipse(a: Rect) -> Vec<Point> {
    let ((x, y), rx, ry) = (a.center(), (a.r - a.l) / 2., (a.b - a.t) / 2.);
    // It starts at the upper left, like one drawn by hand.
    (0..=72).map(|i| (i as f32 * 5. - 130.).to_radians()).map(|t| (x + rx * t.cos(), y + ry * t.sin())).collect()
}

fn bend(from: Point, to: Point, curve: f32) -> Vec<Point> {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let via = ((from.0 + to.0) / 2. + dy * curve, (from.1 + to.1) / 2. - dx * curve);
    (0..=32).map(|i| {
        let t = i as f32 / 32.;
        let (a, b, c) = ((1. - t) * (1. - t), 2. * t * (1. - t), t * t);
        (a * from.0 + b * via.0 + c * to.0, a * from.1 + b * via.1 + c * to.1)
    }).collect()
}

/// The lines of a mark, in the order they are drawn.
fn strokes(item: &AnnotationItem) -> Vec<Vec<Point>> {
    let a = target(item);
    match item {
        AnnotationItem::Box { .. } => vec![rounded(a, 8.)],
        AnnotationItem::Circle { .. } => vec![ellipse(a)],
        AnnotationItem::Arrow { from_x, from_y, to_x, to_y, curve, .. } =>
            vec![bend((*from_x as f32, *from_y as f32), (*to_x as f32, *to_y as f32), curve.clamp(-1.6, 1.6))],
        AnnotationItem::Line { points, .. } => vec![points.iter().map(|&(x, y)| (x as f32, y as f32)).collect()],
        AnnotationItem::Label { .. } => vec![],
        AnnotationItem::Mark { shape, .. } => match shape {
            MarkShape::Marker => vec![],
            MarkShape::Underline => vec![vec![(a.l, a.b + 1.), (a.r, a.b + 1.)]],
            MarkShape::Strike => vec![vec![(a.l - 3., a.center().1), (a.r + 3., a.center().1)]],
            MarkShape::Cross => vec![vec![(a.l, a.t), (a.r, a.b)], vec![(a.r, a.t), (a.l, a.b)]],
            MarkShape::Check => {
                // To the right of what it approves, so that it covers nothing.
                let (x, y) = (a.r + 6., a.center().1);
                vec![vec![(x, y), (x + 6., y + 7.), (x + 19., y - 9.)]]
            }
            MarkShape::Bracket => vec![vec![(a.l, a.t), (a.l - 9., a.t), (a.l - 9., a.b), (a.l, a.b)]],
            MarkShape::Spotlight | MarkShape::Step(_) => vec![rounded(a, 8.)],
        },
    }
}

fn length(line: &[Point]) -> f32 {
    line.windows(2).map(|p| (p[1].0 - p[0].0).hypot(p[1].1 - p[0].1)).sum()
}

/// The first part of a line.
fn part(line: &[Point], mut left: f32) -> Vec<Point> {
    let mut out: Vec<Point> = line.first().copied().into_iter().collect();
    for p in line.windows(2) {
        let step = (p[1].0 - p[0].0).hypot(p[1].1 - p[0].1);
        if step > left {
            let t = left / step;
            out.push((p[0].0 + (p[1].0 - p[0].0) * t, p[0].1 + (p[1].1 - p[0].1) * t));
            break;
        }
        out.push(p[1]);
        left -= step;
    }
    out
}

/// The nearest point on the edge of an area, `gap` away from it.
fn edge(a: Rect, from: Point, gap: f32) -> Point {
    let a = a.grown(gap);
    let (cx, cy) = a.center();
    let (dx, dy) = (from.0 - cx, from.1 - cy);
    let reach = ((a.r - a.l) / 2. / dx.abs().max(0.01)).min((a.b - a.t) / 2. / dy.abs().max(0.01));
    (cx + dx * reach.min(1.), cy + dy * reach.min(1.))
}

/// Above, below, left and right of a point.
fn around((x, y): Point, (w, h): Point) -> [Rect; 4] {
    [(x - w / 2., y - h - 5.), (x - w / 2., y + 5.), (x - w - 5., y - h / 2.), (x + 5., y - h / 2.)].map(|(l, t)| Rect::new(l, t, w, h))
}

/// A curve looks less like part of the page. It bends upwards.
fn curve(tail: Point, tip: Point) -> f32 {
    if tip.0 >= tail.0 { 0.16 } else { -0.16 }
}

fn is_point(a: Rect) -> bool {
    a.r - a.l < 2. && a.b - a.t < 2.
}

/// Space between an arrow and what it points at.
fn gap(a: Rect) -> f32 {
    if is_point(a) { 0. } else { 5. }
}

/// Where an arrow from one area to another starts and ends, and how far it bends. It goes from edge
/// to edge. Where that leaves too little to see, it starts further in or goes around the side.
pub fn between(from: Area, to: Area, screen: Option<Area>) -> (Point, Point, f32) {
    let (from, to, screen) = (Rect::from(from), Rect::from(to), screen.map(Rect::from));
    let far = |a: Point, b: Point| (b.0 - a.0).hypot(b.1 - a.1);
    let tail = if is_point(from) { from.center() } else { edge(from, to.center(), 5.) };
    let tip = edge(to, tail, gap(to));
    if is_point(from) || is_point(to) || far(tail, tip) >= SHORT { return (tail, tip, curve(tail, tip)); }
    let ((x, y), (to_x, to_y)) = (from.center(), to.center());
    if from.l < to.r && to.l < from.r {
        // One is above the other.
        let right = screen.is_none_or(|s| from.r.max(to.r) + 45. <= s.r);
        let (tail, tip) = if right { ((from.r + 5., y), (to.r + 5., to_y)) } else { ((from.l - 5., y), (to.l - 5., to_y)) };
        let bend = (2. * BOW / far(tail, tip).max(1.)).min(1.6);
        return (tail, tip, if right == (to_y > y) { bend } else { -bend });
    }
    // The far half of a wide row is mostly blank.
    let tip = edge(to, (x, y), gap(to));
    let whole = far((x, y), tip);
    if whole >= SHORT {
        let t = (110. / whole).min(1.);
        let tail = (tip.0 + (x - tip.0) * t, tip.1 + (y - tip.1) * t);
        return (tail, tip, curve(tail, tip));
    }
    let above = screen.is_none_or(|s| from.t.min(to.t) - 45. >= s.t);
    let (tail, tip) = if above { ((x, from.t - 5.), (to_x, to.t - 5.)) } else { ((x, from.b + 5.), (to_x, to.b + 5.)) };
    let bend = (2. * BOW / far(tail, tip).max(1.)).min(1.6);
    (tail, tip, if above == (to_x > x) { bend } else { -bend })
}

pub fn arrow(to: Area, from: Option<Area>, avoid: &[Area], screen: Option<Area>, color: Option<String>, label: Option<String>) -> AnnotationItem {
    let to_area = to;
    let to = Rect::from(to);
    let (tail, tip, curve) = match from {
        Some(from) => between(from, to_area, screen),
        None => {
            // The label goes at the tail, so there has to be space for it next to the arrow.
            let font = inter(true);
            let label = label.as_deref().map(|text| extent(&wrap(text, font), font));
            let screen = screen.map_or(to.grown(400.), |s| Rect::from(s).grown(-36.));
            let mut best = (f32::MAX, (to.l - 90., to.t - 60.));
            for (i, (x, y)) in [(-0.8f32, -0.6f32), (0.8, -0.6), (-0.8, 0.6), (0.8, 0.6), (-1., 0.), (1., 0.), (0., -1.), (0., 1.)].into_iter().enumerate() {
                let start = edge(to, (to.center().0 + x * 4000., to.center().1 + y * 4000.), 0.);
                let tail = (start.0 + x * 105., start.1 + y * 105.);
                let mut cost = i as f32 * 0.1;
                if !screen.holds(tail) { cost += 100.; }
                let tip = edge(to, tail, gap(to));
                let line = bend(tail, tip, curve(tail, tip));
                let blocked = |a: Rect| avoid.iter().filter(|o| a.shared(Rect::from(**o)) > 0.).count() as f32 * 10.;
                cost += line.iter().map(|p| blocked(Rect::new(p.0, p.1, 1., 1.))).fold(0., f32::max);
                if let Some(size) = label {
                    cost += around(tail, size).into_iter().map(|a| {
                        let outside = size.0 * size.1 - a.shared(screen.grown(30.));
                        blocked(a) + if outside > 1. { 40. } else { 0. }
                            + line.iter().filter(|p| a.grown(2.).holds(**p)).count() as f32 * 5. + a.shared(to) / 10.
                    }).fold(f32::MAX, f32::min);
                }
                if cost < best.0 { best = (cost, tail); }
            }
            let tip = edge(to, best.1, gap(to));
            (best.1, tip, curve(best.1, tip))
        }
    };
    AnnotationItem::Arrow {
        from_x: tail.0 as i32, from_y: tail.1 as i32, to_x: tip.0 as i32, to_y: tip.1 as i32,
        color, label, curve, double: false, from_area: from, to_area: Some(to_area),
    }
}

/// A label and where it goes.
#[derive(Debug, Clone)]
pub struct Callout {
    pub of: usize,
    pub at: Rect,
    pub lines: Vec<String>,
}

fn wrap(text: &str, font: Option<&Font>) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let longer = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
            if line.is_empty() || measure_text(&longer, TEXT, font) <= LABEL_WIDTH {
                line = longer;
            } else {
                lines.push(std::mem::replace(&mut line, word.to_owned()));
            }
        }
        if !line.is_empty() { lines.push(line); }
    }
    if lines.len() > LABEL_LINES {
        let rest = lines.split_off(LABEL_LINES - 1).join(" ");
        lines.push(rest);
    }
    // A cut line ends with "…".
    lines.iter().map(|l| fit(l, TEXT, font, LABEL_WIDTH)).collect()
}

/// Width and height of a label.
fn extent(lines: &[String], font: Option<&Font>) -> Point {
    let w = lines.iter().map(|l| measure_text(l, TEXT, font)).fold(0., f32::max).ceil() + PAD.0 * 2.;
    (w, lines.len() as f32 * LINE + PAD.1 * 2.)
}

/// Puts each label next to its mark, where it covers no other mark, label or line, and as little of
/// the page as possible. `busy` tells how much there is to see under a label of an item.
pub fn layout(items: &[&AnnotationItem], font: Option<&Font>, screens: Screens, busy: &dyn Fn(usize, Rect) -> f32) -> Vec<Callout> {
    let targets: Vec<Rect> = items.iter().map(|i| target(i)).collect();
    let dots: Vec<Point> = items.iter().filter(|i| !matches!(i, AnnotationItem::Box { .. }))
        .flat_map(|i| strokes(i)).flat_map(|line| {
            let whole = length(&line);
            (0..=(whole / 12.) as usize).filter_map(move |n| part(&line, n as f32 * 12.).last().copied()).collect::<Vec<_>>()
        }).collect();
    let mut placed: Vec<Callout> = Vec::new();
    for (of, item) in items.iter().enumerate() {
        let Some(text) = label(item) else { continue };
        let lines = wrap(text, font);
        if lines.is_empty() { continue; }
        let (w, h) = extent(&lines, font);
        let a = targets[of];
        let options: Vec<Point> = match item {
            AnnotationItem::Label { x, y, .. } => (0..8).map(|n| (*x as f32, *y as f32 + n as f32 * (h + 6.))).collect(),
            AnnotationItem::Arrow { from_x, from_y, to_x, to_y, from_area, .. } => {
                let (x, y) = (*from_x as f32, *from_y as f32);
                let (dx, dy) = ((*to_x as f32) - x, (*to_y as f32) - y);
                let mut around = around((x, y), (w, h)).map(|a| (a.l, a.t));
                // Behind the tail first.
                around.sort_by_key(|(l, t)| ((l + w / 2. - x) * dx + (t + h / 2. - y) * dy) as i64);
                // What it starts at is not to be hidden, so there the label goes beside the middle, or
                // above or below what it starts at.
                let line = strokes(item).swap_remove(0);
                let middle = line[line.len() / 2];
                let beside = from_area.map(Rect::from).into_iter().flat_map(|from| {
                    let left = middle.0 - w / 2.;
                    self::around(middle, (w, h)).map(|a| (a.l, a.t)).into_iter().chain([(left, from.t - GAP - h), (left, from.b + GAP)])
                });
                beside.chain(around).collect()
            }
            _ => vec![
                (a.l, a.t - GAP - h), (a.l, a.b + GAP), (a.r - w, a.t - GAP - h), (a.r - w, a.b + GAP),
                (a.center().0 - w / 2., a.t - GAP - h), (a.center().0 - w / 2., a.b + GAP),
                (a.r + GAP + 18., a.center().1 - h / 2.), (a.l - GAP - w, a.center().1 - h / 2.),
                (a.l + 10., a.t + 10.),
            ],
        };
        let ends: Vec<Rect> = match item {
            AnnotationItem::Arrow { from_area, to_area, .. } => [*from_area, *to_area].into_iter().flatten().map(Rect::from).collect(),
            _ => vec![],
        };
        let (cx, cy) = a.center();
        let screen = screens(cx as i32, cy as i32).map(|s| Rect::from(s).grown(-6.));
        let best = options.into_iter().map(|(x, y)| {
            let (x, y) = screen.map_or((x, y), |s| (x.min(s.r - w).max(s.l), y.min(s.b - h).max(s.t)));
            let at = Rect::new(x, y, w, h);
            let covers: f32 = targets.iter().enumerate()
                .filter(|(i, _)| !(*i == of && matches!(item, AnnotationItem::Label { .. })))
                .map(|(_, t)| t).chain(&ends).map(|t| at.shared(*t) * 4.).sum();
            let labels: f32 = placed.iter().map(|p| at.grown(4.).shared(p.at) * 6.).sum();
            // A hidden arrow is worse than a few hidden words of the page.
            let lines = dots.iter().filter(|d| at.grown(2.).holds(**d)).count() as f32 * 1200.;
            (covers + labels + lines + busy(of, at), at)
        }).fold(None, |best: Option<(f32, Rect)>, next| if best.is_none_or(|b| next.0 + 1. < b.0) { Some(next) } else { best });
        if let Some((_, at)) = best { placed.push(Callout { of, at, lines }); }
    }
    placed
}

pub fn occupied(items: &[AnnotationItem], screens: Screens) -> Vec<Area> {
    let items: Vec<&AnnotationItem> = items.iter().collect();
    let labels = layout(&items, inter(true), screens, &|_, _| 0.);
    items.iter().map(|i| target(i)).chain(labels.iter().map(|c| c.at))
        .map(|a| (a.l as i32, a.t as i32, a.r.ceil() as i32, a.b.ceil() as i32)).collect()
}

struct Canvas {
    pixmap: Pixmap,
    origin: Point,
    scale: f32,
}

impl Canvas {
    fn at(&self) -> Transform {
        Transform::from_row(self.scale, 0., 0., self.scale, -self.origin.0 * self.scale, -self.origin.1 * self.scale)
    }

    fn fill(&mut self, path: &Path, (r, g, b): Rgb, alpha: u8) {
        let mut paint = Paint { anti_alias: true, ..Paint::default() };
        paint.set_color(Color::from_rgba8(r, g, b, alpha));
        self.pixmap.fill_path(path, &paint, FillRule::EvenOdd, self.at(), None);
    }

    fn stroke(&mut self, line: &[Point], (r, g, b): Rgb, alpha: u8, width: f32) {
        let Some(path) = path(line, false) else { return };
        let mut paint = Paint { anti_alias: true, ..Paint::default() };
        paint.set_color(Color::from_rgba8(r, g, b, alpha));
        let stroke = Stroke { width, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
        self.pixmap.stroke_path(&path, &paint, &stroke, self.at(), None);
    }

    /// A line with a soft dark edge, so that it shows on any background.
    fn ink(&mut self, lines: &[Vec<Point>], rgb: Rgb, width: f32) {
        for (extra, alpha) in [(4., 26), (2., 60)] {
            for line in lines { self.stroke(line, (0, 0, 0), alpha, width + extra); }
        }
        for line in lines { self.stroke(line, rgb, 255, width); }
    }

    fn text(&mut self, font: &Font, text: &str, px: f32, (x, baseline): Point, rgb: Rgb) {
        let place = |v: f32, origin: f32| ((v - origin) * self.scale).round() as i32;
        let (x, y) = (place(x, self.origin.0), place(baseline, self.origin.1));
        draw_text(&mut self.pixmap, font, text, px * self.scale, x, y, rgb);
    }
}

fn path(line: &[Point], close: bool) -> Option<Path> {
    if line.len() < 2 { return None; }
    let mut pb = PathBuilder::new();
    pb.move_to(line[0].0, line[0].1);
    for p in &line[1..] { pb.line_to(p.0, p.1); }
    if close { pb.close(); }
    pb.finish()
}

/// An arrow head whose tip is the end of the line.
fn head(line: &[Point]) -> Option<Vec<Point>> {
    let tip = *line.last()?;
    let size = HEAD.min(length(line) * 0.5);
    // Follow the curve rather than its last tiny piece.
    let back = part(line, length(line) - size).last().copied()?;
    let len = (tip.0 - back.0).hypot(tip.1 - back.1).max(0.01);
    let (ux, uy) = ((tip.0 - back.0) / len, (tip.1 - back.1) / len);
    let (wx, wy) = (-uy * size * 0.52, ux * size * 0.52);
    let base = (tip.0 - ux * size, tip.1 - uy * size);
    let notch = (tip.0 - ux * size * 0.74, tip.1 - uy * size * 0.74);
    Some(vec![tip, (base.0 + wx, base.1 + wy), notch, (base.0 - wx, base.1 - wy)])
}

/// Black or white, whichever is readable on a colour.
fn on((r, g, b): Rgb) -> Rgb {
    if (u32::from(r) * 3 + u32::from(g) * 6 + u32::from(b)) / 10 > 150 { (20, 20, 22) } else { (255, 255, 255) }
}

/// Everything the marks cover, within their display.
fn bounds(items: &[&AnnotationItem], labels: &[Callout], screens: Screens) -> Option<Rect> {
    let mut all: Option<Rect> = None;
    for (i, item) in items.iter().enumerate() {
        let a = target(item);
        let screen = screens(a.center().0 as i32, a.center().1 as i32).map(Rect::from);
        let mut own = a.grown(30.);
        if matches!(item, AnnotationItem::Label { .. }) {
            if let Some(c) = labels.iter().find(|c| c.of == i) { own = c.at.grown(20.); }
        }
        if matches!(item, AnnotationItem::Mark { shape: MarkShape::Spotlight, .. }) { own = screen.unwrap_or(a.grown(600.)); }
        let mut include = |p: Rect| own = Rect { l: own.l.min(p.l), t: own.t.min(p.t), r: own.r.max(p.r), b: own.b.max(p.b) };
        for (x, y) in strokes(item).into_iter().flatten() { include(Rect::new(x, y, 0., 0.).grown(20.)); }
        for c in labels.iter().filter(|c| c.of == i) { include(c.at.grown(12.)); }
        if let Some(s) = screen { own = Rect { l: own.l.max(s.l), t: own.t.max(s.t), r: own.r.min(s.r), b: own.b.min(s.b) }; }
        if own.r - own.l < 1. || own.b - own.t < 1. { continue; }
        all = Some(all.map_or(own, |a| Rect { l: a.l.min(own.l), t: a.t.min(own.t), r: a.r.max(own.r), b: a.b.max(own.b) }));
    }
    all
}

/// Draws the marks. `drawn` tells how much of each one shows, from 0 to 1.
/// Returns the position of the picture on the screen as well.
pub fn render(
    items: &[&AnnotationItem], labels: &[Callout], font: Option<&Font>, scale: f32, screens: Screens, drawn: impl Fn(usize) -> f32,
) -> Option<(i32, i32, Pixmap)> {
    let area = bounds(items, labels, screens)?;
    let (x, y) = (area.l.floor(), area.t.floor());
    let side = |from: f32, to: f32| ((to.ceil() - from).clamp(16., 6000.) * scale).round() as u32;
    let pixmap = Pixmap::new(side(x, area.r), side(y, area.b))?;
    let mut c = Canvas { pixmap, origin: (x, y), scale };

    // One dark layer with a hole for each spotlight.
    let lit: Vec<usize> = (0..items.len())
        .filter(|i| matches!(items[*i], AnnotationItem::Mark { shape: MarkShape::Spotlight, .. })).collect();
    if let Some(first) = lit.first() {
        let a = target(items[*first]);
        let all = screens(a.center().0 as i32, a.center().1 as i32).map_or(a.grown(600.), Rect::from);
        let mut pb = PathBuilder::new();
        for line in std::iter::once(rounded(all, 0.)).chain(lit.iter().map(|i| rounded(target(items[*i]), 8.))) {
            pb.move_to(line[0].0, line[0].1);
            for p in &line[1..] { pb.line_to(p.0, p.1); }
            pb.close();
        }
        if let Some(path) = pb.finish() { c.fill(&path, (0, 0, 0), (150. * drawn(*first)) as u8); }
    }
    for (i, item) in items.iter().enumerate() {
        let (rgb, t, a) = (color(item), drawn(i), target(item));
        if t <= 0. { continue; }
        let tint = match item {
            AnnotationItem::Box { fill_alpha, .. } => fill_alpha.unwrap_or(22),
            AnnotationItem::Circle { .. } => 16,
            AnnotationItem::Mark { shape: MarkShape::Step(_), .. } => 22,
            _ => 0,
        };
        if tint > 0 && let Some(path) = path(&strokes(item)[0], true) { c.fill(&path, rgb, (f32::from(tint) * t) as u8); }
        if matches!(item, AnnotationItem::Mark { shape: MarkShape::Marker, .. }) {
            // The pen moves from left to right.
            let swipe = Rect { r: a.l + (a.r - a.l) * t, ..a };
            if let Some(path) = path(&rounded(swipe, 4.), true) { c.fill(&path, rgb, 105); }
        }
        let lines = strokes(item);
        let whole: f32 = lines.iter().map(|l| length(l)).sum();
        let mut left = whole * t;
        let mut shown = Vec::new();
        for line in &lines {
            if left <= 0. { break; }
            shown.push(if t >= 1. { line.clone() } else { part(line, left) });
            left -= length(line);
        }
        let width = match item {
            AnnotationItem::Line { width, .. } => width.unwrap_or(4.).clamp(1.5, 24.),
            AnnotationItem::Arrow { .. } => 3.6,
            AnnotationItem::Mark { shape: MarkShape::Cross | MarkShape::Check, .. } => 4.5,
            AnnotationItem::Mark { shape: MarkShape::Spotlight, .. } => 2.,
            // Numbers on every control stay thin.
            AnnotationItem::Box { .. } if number(item).is_some() => 1.8,
            _ => STROKE,
        };
        if let AnnotationItem::Arrow { double, .. } = item && let Some(line) = shown.first().cloned() {
            let mut heads: Vec<Vec<Point>> = head(&line).into_iter().collect();
            if *double {
                let back: Vec<Point> = line.iter().rev().copied().collect();
                heads.extend(head(&back));
            }
            // The line ends inside the head, so that the tip stays sharp.
            let cut = HEAD.min(length(&line) * 0.5) * 0.6;
            let mut shaft = part(&line, length(&line) - cut);
            if *double {
                shaft.reverse();
                shaft = part(&shaft, length(&shaft) - cut);
            }
            for h in &heads {
                let outline: Vec<Point> = h.iter().chain(h.first()).copied().collect();
                for (width, alpha) in [(4., 26), (2., 60)] { c.stroke(&outline, (0, 0, 0), alpha, width); }
            }
            c.ink(&[shaft], rgb, width);
            for h in &heads { if let Some(path) = path(h, true) { c.fill(&path, rgb, 255); } }
        } else {
            c.ink(&shown, rgb, width);
        }
    }
    for (i, item) in items.iter().enumerate() {
        let (Some(n), Some(font), true) = (number(item), font, drawn(i) > 0.15) else { continue };
        let (rgb, a, text) = (color(item), target(item), n.to_string());
        let small = matches!(item, AnnotationItem::Box { .. });
        let (radius, px) = if small { (9., 11.) } else { (DISC, 14.) };
        // Numbers for controls stay inside the screen even for controls at its edge.
        let half = (measure_text(&text, px, Some(font)) / 2. + 5.).max(radius);
        let (x, y) = (a.l.max(area.l + half), a.t.max(area.t + radius));
        let pill = rounded(Rect { l: x - half, t: y - radius, r: x + half, b: y + radius }, radius);
        c.ink(&[pill.clone()], (255, 255, 255), 1.5);
        if let Some(path) = path(&pill, true) { c.fill(&path, rgb, 255); }
        c.text(font, &text, px, (x - measure_text(&text, px, Some(font)) / 2., y + px * 0.36), on(rgb));
    }
    for callout in labels {
        // A label appears once its mark is mostly there.
        if drawn(callout.of) < 0.7 { continue; }
        let (rgb, a) = (color(items[callout.of]), callout.at);
        for (spread, down, alpha) in [(5., 3., 14), (3., 2., 24), (1., 1., 40)] {
            let shadow = Rect { t: a.t + down, b: a.b + down, ..a }.grown(spread);
            if let Some(path) = path(&rounded(shadow, 9. + spread), true) { c.fill(&path, (0, 0, 0), alpha); }
        }
        let shape = rounded(a, 9.);
        if let Some(path) = path(&shape, true) {
            c.fill(&path, (17 + rgb.0 / 20, 17 + rgb.1 / 20, 19 + rgb.2 / 20), 250);
        }
        c.stroke(&shape, rgb, 255, 2.);
        if let Some(font) = font {
            for (i, line) in callout.lines.iter().enumerate() {
                c.text(font, line, TEXT, (a.l + PAD.0, a.t + PAD.1 + i as f32 * LINE + 14.5), (250, 250, 251));
            }
        }
    }
    Some((x as i32, y as i32, c.pixmap))
}

fn mark(shape: MarkShape, (x, y, width, height): Area, color: &str, label: &str) -> AnnotationItem {
    AnnotationItem::Mark {
        shape, x, y, width, height,
        color: Some(color.into()).filter(|c: &String| !c.is_empty()), label: Some(label.into()).filter(|l: &String| !l.is_empty()),
    }
}

/// Every kind of mark on a page that is half light and half dark.
pub fn sample() -> Result<Pixmap> {
    let (w, h, scale) = (1200, 760, 2.);
    let screen: Screens = |_, _| Some((0, 0, 1200, 760));
    let font = inter(true).ok_or_else(|| anyhow!("no font"))?;
    let mut page = Canvas {
        pixmap: Pixmap::new((w as f32 * scale) as u32, (h as f32 * scale) as u32).ok_or_else(|| anyhow!("no picture"))?,
        origin: (0., 0.), scale,
    };
    for (left, back, ink) in [(0., (250, 250, 250), (60, 60, 66)), (600., (24, 24, 28), (190, 190, 198))] {
        let half = path(&rounded(Rect::new(left, 0., 600., 760.), 0.), true).ok_or_else(|| anyhow!("no path"))?;
        page.fill(&half, back, 255);
        for row in 0..18 {
            page.text(font, "Quarterly report.pdf      Shared with you      12 March", 15., (left + 60., 60. + row as f32 * 40.), ink);
        }
    }
    let mut items: Vec<AnnotationItem> = Vec::new();
    for x in [0, 600] {
        items.extend([
            AnnotationItem::Box { x: x + 54, y: 82, width: 142, height: 26, color: None, label: Some("This is the file you asked about".into()), fill_alpha: None },
            AnnotationItem::Circle { cx: x + 356, cy: 95, rx: 44, ry: Some(18), color: Some("orange".into()), label: Some("Sent in March".into()) },
            mark(MarkShape::Marker, (x + 57, 285, 134, 21), "", ""),
            mark(MarkShape::Underline, (x + 205, 285, 105, 20), "red", ""),
            mark(MarkShape::Strike, (x + 326, 285, 59, 20), "red", ""),
            mark(MarkShape::Step(1), (x + 54, 362, 142, 26), "green", "Open the report"),
            mark(MarkShape::Step(2), (x + 199, 402, 117, 26), "green", "Then share it"),
            mark(MarkShape::Cross, (x + 326, 365, 59, 20), "red", ""),
            mark(MarkShape::Check, (x + 326, 445, 59, 20), "green", ""),
            mark(MarkShape::Bracket, (x + 56, 484, 300, 100), "purple", "These three belong together"),
        ]);
    }
    for (i, x) in [0, 600].into_iter().enumerate() {
        let click = Some("Click here to change who can see it, then choose Only me".to_owned());
        let avoid = occupied(&items, screen);
        items.push(arrow((x + 205, 206, x + 310, 226), None, &avoid, screen(0, 0), Some("red".into()), click));
        items.push(arrow((x + 326, 606, x + 385, 626), Some((x + 58, 646, x + 191, 666)), &[], screen(0, 0), Some("pink".into()), None));
        if i == 1 && let Some(AnnotationItem::Arrow { double, .. }) = items.last_mut() { *double = true; }
        // Ends that are close to each other: two rows, and two things side by side.
        items.push(arrow((x + 54, 682, x + 312, 706), Some((x + 54, 722, x + 312, 746)), &[], screen(0, 0), Some("orange".into()), None));
        items.push(arrow((x + 326, 686, x + 385, 706), Some((x + 205, 686, x + 316, 706)), &[], screen(0, 0), Some("green".into()), None));
    }
    let items: Vec<&AnnotationItem> = items.iter().collect();
    #[cfg(target_os = "macos")]
    let map = {
        let (half, cols, rows) = super::follow::halved(page.pixmap.data(), page.pixmap.width() as usize, page.pixmap.height() as usize);
        let (small, cols, rows) = super::follow::halved(&half, cols, rows);
        crate::placement::ScreenMap::new(&small, cols, rows).ok_or_else(|| anyhow!("no map"))?
    };
    #[cfg(target_os = "macos")]
    let busy = |_: usize, a: Rect| super::follow::busy(&map, (0, 0), a);
    #[cfg(not(target_os = "macos"))]
    let busy = |_: usize, _: Rect| 0f32;
    let labels = layout(&items, Some(font), screen, &busy);
    let (x, y, marks) = render(&items, &labels, Some(font), scale, screen, |_| 1.).ok_or_else(|| anyhow!("no marks"))?;
    let paint = tiny_skia::PixmapPaint::default();
    page.pixmap.draw_pixmap((x as f32 * scale) as i32, (y as f32 * scale) as i32, marks.as_ref(), &paint, Transform::identity(), None);
    Ok(page.pixmap)
}

#[cfg(test)]
mod tests {
    use super::*;
    const SCREEN: Screens = |_, _| Some((0, 0, 1200, 760));

    fn boxed(x: i32, y: i32, label: &str) -> AnnotationItem {
        AnnotationItem::Box { x, y, width: 160, height: 30, color: None, label: Some(label.into()), fill_alpha: None }
    }

    #[test]
    fn labels_stay_on_screen_and_cover_no_mark_or_other_label() {
        let mut items: Vec<_> = (0..5).map(|i| boxed(300, 200 + i * 46, "A longer explanation of what this row does here")).collect();
        items.extend([boxed(0, 0, "Top left"), boxed(1040, 730, "Bottom right corner"), boxed(1040, 0, "Top right")]);
        items.push(arrow((1000, 400, 1060, 430), None, &[], SCREEN(0, 0), None, Some("Press this".into())));
        let items: Vec<&AnnotationItem> = items.iter().collect();
        let labels = layout(&items, inter(true), SCREEN, &|_, _| 0.);
        assert_eq!(labels.len(), items.len());
        for (i, a) in labels.iter().enumerate() {
            assert!(a.at.l >= 0. && a.at.t >= 0. && a.at.r <= 1200. && a.at.b <= 760., "{a:?}");
            for b in &labels[i + 1..] { assert!(a.at.shared(b.at) == 0., "{a:?} over {b:?}"); }
        }
        let first = &labels[0];
        assert_eq!(first.at.shared(target(items[0])), 0.);
    }

    #[test]
    fn long_labels_wrap_instead_of_being_cut() {
        let text = "Click here to change who can see it, then choose Only me from the list that opens";
        let lines = wrap(text, inter(true));
        assert!(lines.len() > 1 && lines.join(" ") == text, "{lines:?}");
        assert_eq!(wrap(&"many words ".repeat(60), inter(true)).len(), LABEL_LINES);
        assert!(wrap("  ", inter(true)).is_empty());
    }

    #[test]
    fn an_arrow_ends_at_the_edge_of_its_target_and_starts_on_screen() {
        for to in [(500, 300, 620, 330), (0, 0, 60, 24), (1150, 740, 1200, 760), (0, 700, 80, 760)] {
            let AnnotationItem::Arrow { from_x, from_y, to_x, to_y, .. } = arrow(to, None, &[], SCREEN(0, 0), None, None) else { panic!() };
            assert!((0..1200).contains(&from_x) && (0..760).contains(&from_y), "{to:?}: {from_x} {from_y}");
            let t = Rect::from(to);
            assert!(!t.holds((to_x as f32, to_y as f32)) && t.grown(9.).holds((to_x as f32, to_y as f32)), "{to:?}: {to_x} {to_y}");
        }
        // Between two areas it goes from edge to edge.
        let AnnotationItem::Arrow { from_x, to_x, .. } = arrow((500, 300, 600, 330), Some((100, 300, 200, 330)), &[], None, None, None) else { panic!() };
        assert!((200..=206).contains(&from_x) && (494..=500).contains(&to_x), "{from_x} {to_x}");
        // Things that are close to each other still get an arrow that can be seen, clear of its target.
        let row = (400, 300, 580, 330);
        for (from, to) in [(row, (590, 305, 690, 322)), (row, (400, 332, 580, 362)), ((400, 332, 580, 362), row),
            ((1010, 300, 1190, 330), (1010, 332, 1190, 362)), ((400, 300, 440, 324), (450, 300, 490, 324)), ((450, 5, 490, 24), (400, 5, 440, 24))] {
            let item = arrow(to, Some(from), &[], SCREEN(0, 0), None, Some("Goes here".into()));
            let line = &strokes(&item)[0];
            assert!(length(line) >= 60., "{from:?} {to:?}: {}", length(line));
            assert!(line.iter().all(|p| (0f32..1200.).contains(&p.0) && (0f32..760.).contains(&p.1)), "{line:?}");
            let on = line.iter().filter(|p| Rect::from(to).holds(**p)).count();
            assert_eq!(on, 0, "{from:?} {to:?}: {line:?}");
            let at = layout(&[&item], inter(true), SCREEN, &|_, _| 0.)[0].at;
            assert!(at.shared(from.into()) + at.shared(to.into()) < 1., "{from:?} {to:?}: {at:?}");
        }
        // A point is hit exactly.
        let AnnotationItem::Arrow { to_x, to_y, .. } = arrow((400, 90, 400, 90), Some((10, 10, 10, 10)), &[], None, None, None) else { panic!() };
        assert_eq!((to_x, to_y), (400, 90));
    }

    #[test]
    fn a_label_never_hides_its_arrow_and_prefers_blank_space() {
        let text = "Click here to change who can see it, then choose Only me";
        for to in [(205, 206, 310, 226), (10, 10, 90, 34), (1100, 20, 1190, 44), (560, 370, 640, 390), (20, 720, 120, 750), (1080, 720, 1190, 750)] {
            let item = arrow(to, None, &[], SCREEN(0, 0), None, Some(text.into()));
            let line = &strokes(&item)[0];
            // Even if the page is busy everywhere but on top of the arrow.
            let busy = |_: usize, a: Rect| if line.iter().any(|p| a.holds(*p)) { 0. } else { 900. };
            let labels = layout(&[&item], inter(true), SCREEN, &busy);
            let hidden = line.iter().filter(|p| labels[0].at.holds(**p)).count();
            assert!(hidden <= 1 && labels[0].at.shared(Rect::from(to)) == 0., "{to:?}: {hidden} of {} points, {labels:?}", line.len());
        }
        // Other marks and their labels are kept clear, wherever they are.
        let others: Vec<_> = [(60, 86), (300, 86), (60, 250), (330, 300)].map(|(x, y)| boxed(x, y, "Another one")).into();
        let free = arrow((205, 170, 310, 190), None, &occupied(&others, SCREEN), SCREEN(0, 0), None, Some("Press this one".into()));
        let mut all: Vec<&AnnotationItem> = others.iter().collect();
        all.push(&free);
        let labels = layout(&all, inter(true), SCREEN, &|_, _| 0.);
        for (i, item) in others.iter().enumerate() {
            assert!(labels[4].at.shared(target(item)) == 0. && labels[4].at.shared(labels[i].at) == 0., "{labels:?}");
        }
        // Something is above the box, so its label goes below.
        let item = boxed(400, 300, "Label");
        let labels = layout(&[&item], inter(true), SCREEN, &|_, a| if a.t < 300. { 900. } else { 0. });
        assert!(labels[0].at.t >= 330., "{labels:?}");
    }

    #[test]
    fn every_kind_of_mark_draws_and_grows_until_it_is_whole() {
        let a = (200, 200, 160, 40);
        let mut all = vec![boxed(200, 200, "Label"), boxed(200, 200, "#12"),
            AnnotationItem::Circle { cx: 280, cy: 220, rx: 80, ry: None, color: None, label: None },
            AnnotationItem::Line { points: vec![(200, 200), (260, 230), (360, 210)], color: None, width: None },
            AnnotationItem::Label { x: 200, y: 200, text: "Here".into(), color: None },
            arrow((300, 200, 360, 240), None, &[], SCREEN(0, 0), None, None)];
        for shape in [MarkShape::Marker, MarkShape::Underline, MarkShape::Strike, MarkShape::Cross, MarkShape::Check,
            MarkShape::Bracket, MarkShape::Spotlight, MarkShape::Step(3)] {
            all.push(mark(shape, a, "red", ""));
        }
        for item in &all {
            let items = [item];
            let labels = layout(&items, inter(true), SCREEN, &|_, _| 0.);
            let ink = |t: f32| {
                let (_, _, p) = render(&items, &labels, inter(true), 2., SCREEN, |_| t).unwrap();
                p.pixels().iter().map(|p| u64::from(p.alpha())).sum::<u64>()
            };
            let (none, half, whole) = (ink(0.), ink(0.5), ink(1.));
            assert!(none == 0 && whole > 0 && half <= whole, "{item:?}: {none} {half} {whole}");
        }
        // The spotlight leaves its target clear.
        let item = mark(MarkShape::Spotlight, a, "", "");
        let (x, y, p) = render(&[&item], &[], None, 1., SCREEN, |_| 1.).unwrap();
        assert_eq!((x, y, p.width(), p.height()), (0, 0, 1200, 760));
        assert_eq!(p.pixel(280, 220).unwrap().alpha(), 0);
        assert!(p.pixel(600, 600).unwrap().alpha() > 120);
    }

    /// Set `BUADIVE_PREVIEW` to a path to look at the marks.
    #[test]
    fn the_sample_shows_marks_on_light_and_dark() {
        let picture = sample().unwrap();
        assert_eq!((picture.width(), picture.height()), (2400, 1520));
        if let Ok(path) = std::env::var("BUADIVE_PREVIEW") { picture.save_png(path).unwrap(); }
    }
}
