//! Keeps marks on what they point at. When the page scrolls they leave, and they come back where
//! the same content is now. Marks whose content is gone stay hidden.
use super::{paint, AnnotationItem, Area, Mark};
use crate::panel::monitor_at;
use crate::placement::{Cells, ScreenMap, CELL};
use crate::screenshot::capture_without;
use objc2_core_graphics::{CGEventSource, CGEventSourceStateID, CGEventType};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// This app's own windows are not part of the page.
const OURS: &[&str] = &[super::TITLE, crate::caption::TITLE, "BUADive Cursor"];
/// The page counts as still once this long has passed without a scroll event.
const STILL: Duration = Duration::from_millis(160);
/// How often to look when nothing was scrolled. Pages also change with a key or a click.
const LOOK: Duration = Duration::from_millis(700);
/// Content beside and above a mark that is compared as well. Lines of text look alike, so more of
/// them tells them apart.
const AROUND: (i32, i32) = (60, 24);
const SAMPLES: f32 = 1500.;
/// How alike two places have to be, where 1 is the same. Nothing has to be searched for above `SAME`,
/// and different lines of text reach about 0.8.
const SAME: f32 = 0.93;
const FOUND: f32 = 0.85;
/// Enough to stay when the page was not scrolled, such as under a menu.
const STAY: f32 = 0.5;

/// The brightness of a display, at one sample for every point.
struct View {
    screen: Area,
    cols: i32,
    rows: i32,
    luma: Vec<u8>,
}

impl View {
    fn new(screen: Area, bgra: &[u8], cols: i32, rows: i32) -> Self {
        let luma = bgra.chunks_exact(4)
            .map(|p| ((u32::from(p[0]) + 6 * u32::from(p[1]) + 3 * u32::from(p[2])) / 10) as u8).collect();
        Self { screen, cols, rows, luma }
    }

    fn at(&self, x: i32, y: i32) -> Option<f32> {
        let inside = (0..self.cols).contains(&x) && (0..self.rows).contains(&y);
        inside.then(|| f32::from(self.luma[(y * self.cols + x) as usize]))
    }
}

/// Takes a picture of the display at a point.
fn look(x: i32, y: i32) -> Option<(View, Vec<u8>)> {
    let screen = monitor_at(x, y)?;
    let (w, h) = (screen.2 - screen.0, screen.3 - screen.1);
    let bgra = capture_without(OURS, (screen.0, screen.1, w, h), w, h).ok()?;
    Some((View::new(screen, &bgra, w, h), bgra))
}

/// What a mark looked like it was on.
struct Print {
    points: Vec<(i32, i32, f32)>,
    screen: Area,
}

impl Print {
    /// `None` where there is too little to recognise.
    fn new(view: &View, area: paint::Rect) -> Option<Self> {
        let (l, t) = (area.l as i32 - view.screen.0 - AROUND.0, area.t as i32 - view.screen.1 - AROUND.1);
        let (r, b) = (area.r as i32 - view.screen.0 + AROUND.0, area.b as i32 - view.screen.1 + AROUND.1);
        let step = ((((r - l) * (b - t)) as f32 / SAMPLES).sqrt().ceil() as i32).max(1);
        let points: Vec<_> = (t..b).step_by(step as usize)
            .flat_map(|y| (l..r).step_by(step as usize).map(move |x| (x, y)))
            .filter_map(|(x, y)| Some((x, y, view.at(x, y)?))).collect();
        let n = points.len() as f32;
        let mean = points.iter().map(|p| p.2).sum::<f32>() / n.max(1.);
        let spread = points.iter().map(|p| (p.2 - mean).powi(2)).sum::<f32>() / n.max(1.);
        (n >= 60. && spread > 30.).then_some(Self { points, screen: view.screen })
    }

    /// How alike the content is this many points away, from -1 to 1. Changes in colour or
    /// brightness, such as under the pointer, matter little.
    fn alike(&self, view: &View, dx: i32, dy: i32) -> f32 {
        let (mut n, mut a, mut b, mut aa, mut bb, mut ab) = (0f32, 0f32, 0f32, 0f32, 0f32, 0f32);
        for &(x, y, was) in &self.points {
            let Some(is) = view.at(x + dx, y + dy) else { continue };
            n += 1.;
            a += was;
            b += is;
            aa += was * was;
            bb += is * is;
            ab += was * is;
        }
        if n < self.points.len() as f32 * 0.6 { return -1.; }
        let spread = ((aa - a * a / n) * (bb - b * b / n)).max(0.).sqrt();
        if spread / n < 4. { return 0.; }
        (ab - a * b / n) / spread
    }

    /// Where the content is now, in points from where it was. `others` is where other marks went.
    fn find(&self, view: &View, now: (i32, i32), slide: i32, others: Option<(i32, i32)>, scrolled: bool) -> Option<(i32, i32)> {
        if view.screen != self.screen { return None; }
        let here = self.alike(view, now.0, now.1);
        if here >= SAME { return Some(now); }
        // Rows that repeat look the same, so stay together with the other marks.
        if let Some(at) = others && self.alike(view, at.0, at.1) >= FOUND { return Some(at); }
        let mut best = (FOUND, None);
        let sides = if slide == 0 { vec![0] } else { vec![0, slide] };
        for dx in sides {
            for dy in -view.rows..=view.rows {
                let alike = self.alike(view, dx, dy);
                if alike > best.0 { best = (alike, Some((dx, dy))); }
            }
        }
        best.1.or((!scrolled && here >= STAY).then_some(now))
    }
}

pub struct Follow {
    /// What the page looked like without marks, and which display it is on.
    map: Option<(ScreenMap, Area)>,
    prints: Vec<Option<Rc<Print>>>,
    /// Checks in a row that did not find the content.
    misses: Vec<u8>,
    /// The page is moving, so nothing should point at it.
    pub scrolling: bool,
    scrolls: u32,
    scrolled: Instant,
    looked: Instant,
    /// The window in front and its left edge, when the marks were drawn.
    front: Option<(isize, i32)>,
}

impl Default for Follow {
    fn default() -> Self {
        let now = Instant::now();
        Self { map: None, prints: vec![], misses: vec![], scrolling: false, scrolls: 0, scrolled: now, looked: now, front: None }
    }
}

fn scroll_events() -> u32 {
    CGEventSource::counter_for_event_type(CGEventSourceStateID::CombinedSessionState, CGEventType::ScrollWheel)
}

fn front_window() -> Option<(isize, i32)> {
    buadive_uia::foreground_window().map(|w| (w.hwnd, w.rect.left))
}

impl Follow {
    /// Remembers what the new marks are on, and fits the ones placed by eye to it.
    pub fn start(&mut self, items: &mut [AnnotationItem], rough: &[usize], append: bool) {
        if !append {
            self.prints.clear();
            self.misses.clear();
            self.front = front_window();
        }
        let (x, y) = items.first().map(|i| paint::target(i)).map_or((0, 0), |a| (((a.l + a.r) / 2.) as i32, ((a.t + a.b) / 2.) as i32));
        let seen = look(x, y);
        self.map = seen.as_ref().and_then(|(view, bgra)| {
            let (small, cols, rows) = halved(bgra, view.cols as usize, view.rows as usize);
            Some((ScreenMap::new(&small, cols, rows)?, view.screen))
        });
        if let Some((map, screen)) = &self.map {
            for i in rough { if let Some(item) = items.get_mut(*i) { fit_item(item, map, *screen); } }
        }
        for item in items.iter() {
            self.prints.push(seen.as_ref().and_then(|(view, _)| Print::new(view, paint::target(item))).map(Rc::new));
            self.misses.push(0);
        }
        (self.scrolls, self.scrolling, self.looked) = (scroll_events(), false, Instant::now());
    }

    /// How much of the page a label would cover for a mark that moved this far.
    pub fn busy(&self, (dx, dy): (i32, i32), a: paint::Rect) -> f32 {
        let (dx, dy) = (dx as f32, dy as f32);
        let was = paint::Rect { l: a.l - dx, t: a.t - dy, r: a.r - dx, b: a.b - dy };
        self.map.as_ref().map_or(0., |(map, screen)| busy(map, (screen.0, screen.1), was))
    }

    /// Returns whether any mark has to be drawn again.
    pub fn update(&mut self, marks: &mut [Mark]) -> bool {
        let events = scroll_events();
        if events != self.scrolls {
            (self.scrolls, self.scrolled, self.scrolling) = (events, Instant::now(), true);
        }
        let settled = self.scrolling && self.scrolled.elapsed() >= STILL;
        if self.scrolling && !settled || !self.scrolling && self.looked.elapsed() < LOOK {
            return false;
        }
        self.looked = Instant::now();
        let moved = self.find(marks, settled);
        self.scrolling = false;
        moved || settled
    }

    fn find(&mut self, marks: &mut [Mark], settled: bool) -> bool {
        let Some(print) = self.prints.iter().flatten().next() else { return false };
        let Some((view, _)) = look(print.screen.0 + 1, print.screen.1 + 1) else { return false };
        let slide = match (self.front, front_window()) {
            (Some(was), Some(is)) if was.0 == is.0 => is.1 - was.1,
            _ => 0,
        };
        let was: Vec<_> = marks.iter().map(|m| m.moved).collect();
        let mut common = None;
        for ((mark, print), misses) in marks.iter_mut().zip(&self.prints).zip(&mut self.misses) {
            let Some(print) = print else { continue };
            match print.find(&view, mark.moved.unwrap_or((0, 0)), slide, common, settled) {
                Some(at) => {
                    (mark.moved, *misses) = (Some(at), 0);
                    common = common.or(Some(at));
                }
                // Without a scroll, something may only be passing over it.
                None => {
                    *misses = misses.saturating_add(1);
                    if settled || *misses >= 2 { mark.moved = None; }
                }
            }
        }
        // Marks on blank areas go with the others.
        let all_gone = marks.iter().zip(&self.prints).all(|(m, p)| p.is_none() || m.moved.is_none());
        for (mark, print) in marks.iter_mut().zip(&self.prints) {
            if print.is_none() { mark.moved = if all_gone { None } else { common.or(mark.moved) }; }
        }
        was.iter().zip(marks.iter()).any(|(was, mark)| *was != mark.moved)
    }
}

/// How much there is to see in an area. It counts for less than other marks and labels do.
pub(super) fn busy(map: &ScreenMap, (left, top): (i32, i32), a: paint::Rect) -> f32 {
    let cell = |v: f32, from: i32, end: usize| (((v as i32 - from) / CELL).max(0) as usize).min(end);
    let (l, r) = (cell(a.l, left, map.cols()), cell(a.r, left, map.cols()));
    let (t, b) = (cell(a.t, top, map.rows()), cell(a.b, top, map.rows()));
    if r <= l || b <= t { return 0.; }
    map.detail(l, t, r - l, b - t) as f32 * 0.05
}

/// The picture at one sample for every `CELL` points.
pub(super) fn halved(bgra: &[u8], cols: usize, rows: usize) -> (Vec<u8>, usize, usize) {
    const N: usize = CELL as usize;
    let (w, h) = (cols / N, rows / N);
    let mut small = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            for c in 0..4 {
                let sum: usize = (0..N * N).map(|i| usize::from(bgra[((y * N + i / N) * cols + x * N + i % N) * 4 + c])).sum();
                small.push((sum / (N * N)) as u8);
            }
        }
    }
    (small, w, h)
}

fn fit_item(item: &mut AnnotationItem, map: &ScreenMap, screen: Area) {
    let (AnnotationItem::Box { x, y, width, height, .. } | AnnotationItem::Mark { x, y, width, height, .. }) = item else { return };
    let cell = |v: i32, from: i32| ((v - from) / CELL).max(0) as usize;
    let area = (cell(*x, screen.0), cell(*y, screen.1), cell(*x + *width, screen.0), cell(*y + *height, screen.1));
    if let Some((l, t, r, b)) = fit(map, area) {
        (*x, *y) = (l as i32 * CELL + screen.0, t as i32 * CELL + screen.1);
        (*width, *height) = ((r - l) as i32 * CELL, (b - t) as i32 * CELL);
    }
}

/// Moves each edge to the nearest gap in the content, so that no line of text is cut and little
/// blank space is left. `None` if there is nothing to fit to.
fn fit(map: &ScreenMap, (l, t, r, b): Cells) -> Option<Cells> {
    const REACH: usize = 8;
    let (cols, rows) = (map.cols(), map.rows());
    let (r, b) = (r.min(cols), b.min(rows));
    if r < l + 4 || b < t + 4 { return None; }
    let size = (r - l) * (b - t);
    let row = |y: usize, l: usize, r: usize| map.detail(l, y, r - l, 1) <= (r - l) as i64 / 6;
    // Letters have small gaps as well, so a side needs a wider one.
    let side = |x: usize, t: usize, b: usize| map.detail(x, t, 2.min(cols - x), b - t) <= (b - t) as i64 / 4;
    let back = |from: usize, blank: &dyn Fn(usize) -> bool| (from.saturating_sub(REACH)..=from).rev().find(|v| blank(*v)).unwrap_or(from);
    let ahead = |from: usize, end: usize, blank: &dyn Fn(usize) -> bool| (from..(from + REACH).min(end)).find(|v| blank(*v)).unwrap_or(from);
    let mut t = back(t, &|y| row(y, l, r));
    let mut b = ahead(b, rows, &|y| row(y, l, r));
    while t < b && row(t, l, r) { t += 1; }
    while b > t && row(b - 1, l, r) { b -= 1; }
    if b < t + 2 { return None; }
    let mut l = back(l, &|x| side(x, t, b));
    let mut r = ahead(r, cols, &|x| side(x, t, b));
    while l < r && side(l, t, b) { l += 1; }
    while r > l && side(r - 1, t, b) { r -= 1; }
    if r < l + 2 { return None; }
    let (l, t, r, b) = (l.saturating_sub(3), t.saturating_sub(2), (r + 3).min(cols), (b + 2).min(rows));
    let new = (r - l) * (b - t);
    (new * 5 > size && new < size * 3).then_some((l, t, r, b))
}

#[cfg(test)]
mod tests {
    use super::*;
    const COLS: i32 = 400;
    const ROWS: i32 = 300;

    /// Lines of made-up words, scrolled by a number of samples.
    fn page(scroll: i32) -> Vec<u8> {
        let mut bgra = vec![250u8; (COLS * ROWS * 4) as usize];
        for y in 0..ROWS {
            let (line, row) = ((y + scroll).div_euclid(16), (y + scroll).rem_euclid(16));
            if row >= 7 { continue; }
            for x in 40..300 {
                // Every line has its own words and gaps.
                let word = (x / 26 + line * 7) as u32;
                let gap = x % 26 > 14 + (word.wrapping_mul(2_654_435_761) >> 29) as i32;
                let ink = (x as u32 ^ word.wrapping_mul(31)).wrapping_mul(2_654_435_761).rotate_left(row as u32 / 2) & 3 != 0;
                if !gap && ink { bgra[((y * COLS + x) * 4) as usize..][..3].fill(40); }
            }
        }
        bgra
    }

    fn view(scroll: i32) -> View {
        View::new((0, 0, COLS, ROWS), &page(scroll), COLS, ROWS)
    }

    #[test]
    fn a_mark_is_found_again_after_scrolling_and_hidden_when_its_content_is_gone() {
        let area = paint::Rect { l: 100., t: 144., r: 165., b: 153. };
        let print = Print::new(&view(0), area).unwrap();
        let find = |view: &View| print.find(view, (0, 0), 0, None, true);
        assert_eq!(find(&view(0)), Some((0, 0)));
        for scroll in [1, 16, 45, -60] {
            assert_eq!(find(&view(scroll)), Some((0, -scroll)), "{scroll}");
        }
        assert_eq!(find(&view(2000)), None);
        // A darker page is still the same page.
        let mut dark = view(16);
        for p in &mut dark.luma { *p = *p / 2 + 10; }
        assert_eq!(find(&dark), Some((0, -16)));
        assert!(Print::new(&view(0), paint::Rect { l: 361., t: 100., r: 380., b: 110. }).is_none(), "nothing to recognise there");
    }

    #[test]
    fn a_box_placed_by_eye_is_fitted_to_the_text() {
        let map = ScreenMap::new(&page(0), COLS as usize, ROWS as usize).unwrap();
        // The text is on rows 144 to 151 and starts at sample 40. This box cuts it at the top and is too tall.
        let (l, t, r, b) = fit(&map, (36, 146, 304, 156)).unwrap();
        assert!((33..=40).contains(&l) && (140..=144).contains(&t) && (150..=154).contains(&b), "{l} {t} {r} {b}");
        assert!((290..=306).contains(&r));
        assert!(fit(&map, (320, 100, 380, 120)).is_none(), "a blank area is left alone");
    }
}
