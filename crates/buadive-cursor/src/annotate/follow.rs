//! Keeps marks on what they point at. When the page scrolls they leave, and they come back where
//! the same content is now. Marks whose content is gone stay hidden.
use super::{paint, AnnotationItem, Area, Mark};
use crate::panel::monitor_at;
use crate::placement::{Cells, ScreenMap, CELL};
use crate::screenshot::capture_without;
use objc2_core_graphics::{CGEventSource, CGEventSourceStateID, CGEventType};
use std::time::{Duration, Instant};

/// This app's own windows are not part of the page.
const OURS: &[&str] = &[super::TITLE, crate::caption::TITLE, "BUADive Cursor"];
/// The page counts as still once this long has passed without a scroll event.
const STILL: Duration = Duration::from_millis(160);
/// How often to look when nothing was scrolled. Pages also change with a key or a click.
const LOOK: Duration = Duration::from_millis(700);
/// Content above and below a mark that is compared as well.
const ABOVE: i32 = 16;
/// Content beside it, for marks on too little to recognise. What is beside a mark may not scroll with it.
const BESIDE: [i32; 3] = [0, 30, 60];
const SAMPLES: f32 = 3000.;
/// Detail is what differs from its surroundings within this many points.
const FINE: usize = 6;
/// How alike two places have to be, where 1 is the same. The right place reaches 0.7 or more even
/// between pixels, and other lines of text stay below 0.5.
const FOUND: f32 = 0.6;
/// Enough to look closer, when only some of the samples were compared.
const MAYBE: f32 = 0.35;
/// Enough to stay when the page was not scrolled, such as under a menu.
const STAY: f32 = 0.45;
/// Places this close to the best one may be the right one as well.
const TIE: f32 = 0.05;

/// How far something moved, in points.
type Shift = (i32, i32);

fn close(a: Shift, b: Shift) -> bool {
    (a.0 - b.0).abs() <= 2 && (a.1 - b.1).abs() <= 2
}

/// The fine detail of a display, at one sample for every point.
struct View {
    screen: Area,
    cols: i32,
    rows: i32,
    detail: Vec<f32>,
}

impl View {
    fn new(screen: Area, bgra: &[u8], cols: i32, rows: i32) -> Self {
        let luma = bgra.chunks_exact(4)
            .map(|p| ((u32::from(p[0]) + 6 * u32::from(p[1]) + 3 * u32::from(p[2])) / 10) as f32).collect();
        Self { screen, cols, rows, detail: fine(luma, cols as usize, rows as usize) }
    }

    fn at(&self, x: i32, y: i32) -> Option<f32> {
        let inside = (0..self.cols).contains(&x) && (0..self.rows).contains(&y);
        inside.then(|| self.detail[(y * self.cols + x) as usize])
    }
}

/// Takes away the average along each row and then along each column nearby. Letters and icons are
/// left. Window edges, the bands that all lines of text share and soft backgrounds are gone, since
/// they look the same wherever the page is.
fn fine(mut v: Vec<f32>, cols: usize, rows: usize) -> Vec<f32> {
    if cols == 0 || rows == 0 { return v; }
    let n = (2 * FINE + 1) as f32;
    for row in v.chunks_exact_mut(cols) {
        let old = row.to_vec();
        let mut sum: f32 = (0..=2 * FINE).map(|i| old[i.saturating_sub(FINE).min(cols - 1)]).sum();
        for x in 0..cols {
            row[x] = old[x] - sum / n;
            sum += old[(x + FINE + 1).min(cols - 1)] - old[x.saturating_sub(FINE)];
        }
    }
    let row = |y: usize| y.min(rows - 1) * cols;
    let mut sum = vec![0f32; cols];
    for i in 0..=2 * FINE {
        let at = row(i.saturating_sub(FINE));
        for (s, p) in sum.iter_mut().zip(&v[at..at + cols]) { *s += p; }
    }
    let mut out = Vec::with_capacity(v.len());
    for y in 0..rows {
        let at = row(y);
        out.extend(v[at..at + cols].iter().zip(&sum).map(|(p, s)| p - s / n));
        let (next, last) = (row(y + FINE + 1), row(y.saturating_sub(FINE)));
        for (x, s) in sum.iter_mut().enumerate() { *s += v[next + x] - v[last + x]; }
    }
    out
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
        BESIDE.into_iter().find_map(|beside| {
            let (l, t) = (area.l as i32 - view.screen.0 - beside, area.t as i32 - view.screen.1 - ABOVE);
            let (r, b) = (area.r as i32 - view.screen.0 + beside, area.b as i32 - view.screen.1 + ABOVE);
            let (l, t, r, b) = (l.max(0), t.max(0), r.min(view.cols), b.min(view.rows));
            if r <= l || b <= t { return None; }
            let step = ((((r - l) * (b - t)) as f32 / SAMPLES).sqrt().ceil() as i32).max(1);
            let points: Vec<_> = (t..b).step_by(step as usize)
                .flat_map(|y| (l..r).step_by(step as usize).map(move |x| (x, y)))
                .filter_map(|(x, y)| Some((x, y, view.at(x, y)?))).collect();
            let seen = points.iter().filter(|p| p.2.abs() > 8.).count() as i32 * step * step;
            (seen >= 120).then_some(Self { points, screen: view.screen })
        })
    }

    /// How alike the content is this far away, from -1 to 1, by one in `skip` samples. Changes in
    /// colour or brightness, such as under the pointer, matter little.
    fn alike(&self, view: &View, (dx, dy): Shift, skip: usize) -> f32 {
        let (mut n, mut a, mut b, mut aa, mut bb, mut ab) = (0f32, 0f32, 0f32, 0f32, 0f32, 0f32);
        for &(x, y, was) in self.points.iter().step_by(skip) {
            let Some(is) = view.at(x + dx, y + dy) else { continue };
            n += 1.;
            a += was;
            b += is;
            aa += was * was;
            bb += is * is;
            ab += was * is;
        }
        if n < (self.points.len() / skip) as f32 * 0.6 { return -1.; }
        let spread = ((aa - a * a / n) * (bb - b * b / n)).max(0.).sqrt();
        if spread / n < 1. { return 0.; }
        (ab - a * b / n) / spread
    }

    /// How far the content may have moved, best first. There are several where it repeats, and none
    /// where it is gone.
    fn find(&self, view: &View, now: Shift, slide: i32, scrolled: bool) -> Vec<Shift> {
        if !scrolled && self.alike(view, now, 1) >= STAY { return vec![now]; }
        let sides = if slide == 0 { vec![0] } else { vec![0, slide] };
        let mut found: Vec<(f32, Shift)> = sides.into_iter()
            .flat_map(|dx| (-view.rows..=view.rows).map(move |dy| (dx, dy)))
            .filter(|at| self.alike(view, *at, 5) >= MAYBE)
            .map(|at| (self.alike(view, at, 1), at)).filter(|f| f.0 >= FOUND).collect();
        found.sort_by(|a, b| b.0.total_cmp(&a.0));
        let best = found.first().map_or(0., |f| f.0);
        found.into_iter().take_while(|f| f.0 >= best - TIE).map(|f| f.1).collect()
    }
}

/// Something that a mark is attached to. An arrow from one thing to another has two.
struct Spot {
    mark: usize,
    /// Where an arrow starts.
    tail: bool,
    center: (f32, f32),
    print: Option<Print>,
    /// Checks in a row that did not find the content.
    misses: u8,
    at: Option<Shift>,
}

impl Spot {
    /// How far away another one is. Things above each other scroll together more often.
    fn far(&self, other: &Self) -> f32 {
        (self.center.0 - other.center.0).abs() * 3. + (self.center.1 - other.center.1).abs()
    }
}

pub struct Follow {
    /// What the page looked like without marks, and which display it is on.
    map: Option<(ScreenMap, Area)>,
    spots: Vec<Spot>,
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
        Self { map: None, spots: vec![], scrolling: false, scrolls: 0, scrolled: now, looked: now, front: None }
    }
}

fn scroll_events() -> u32 {
    CGEventSource::counter_for_event_type(CGEventSourceStateID::CombinedSessionState, CGEventType::ScrollWheel)
}

fn front_window() -> Option<(isize, i32)> {
    buadive_uia::foreground_window().map(|w| (w.hwnd, w.rect.left))
}

impl Follow {
    /// Remembers what the new marks are on, and fits the ones placed by eye to it. `first` is the
    /// index of the first new mark.
    pub fn start(&mut self, items: &mut [AnnotationItem], rough: &[usize], first: usize) {
        if first == 0 {
            self.spots.clear();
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
        for (i, item) in items.iter().enumerate() {
            for (tail, area) in paint::attached(item) {
                self.spots.push(Spot {
                    mark: first + i, tail, center: ((area.l + area.r) / 2., (area.t + area.b) / 2.),
                    print: seen.as_ref().and_then(|(view, _)| Print::new(view, area)),
                    misses: 0, at: Some((0, 0)),
                });
            }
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
        let mut views: Vec<View> = Vec::new();
        for print in self.spots.iter().filter_map(|s| s.print.as_ref()) {
            if views.iter().any(|v| v.screen == print.screen) { continue; }
            let Some((view, _)) = look(print.screen.0 + 1, print.screen.1 + 1) else { return false };
            // The displays were rearranged.
            if view.screen != print.screen { return false; }
            views.push(view);
        }
        let slide = match (self.front, front_window()) {
            (Some(was), Some(is)) if was.0 == is.0 => is.1 - was.1,
            _ => 0,
        };
        if views.is_empty() { return false; }
        self.settle(&views, slide, settled);
        let mut moved = false;
        // The tail of an arrow comes after its tip.
        for spot in &self.spots {
            let Some(mark) = marks.get_mut(spot.mark) else { continue };
            let was = (mark.moved, mark.tail);
            if !spot.tail { mark.moved = spot.at; }
            if spot.tail || !self.spots.iter().any(|s| s.mark == spot.mark && s.tail) { mark.tail = spot.at; }
            moved |= was != (mark.moved, mark.tail);
        }
        moved
    }

    /// Finds out where everything is now.
    fn settle(&mut self, views: &[View], slide: i32, settled: bool) {
        let found: Vec<Option<Vec<Shift>>> = self.spots.iter().map(|s| {
            let print = s.print.as_ref()?;
            let view = views.iter().find(|v| v.screen == print.screen)?;
            Some(print.find(view, s.at.unwrap_or((0, 0)), slide, settled))
        }).collect();
        // Those that can only be in one place.
        let sure: Vec<(usize, Shift)> = found.iter().enumerate().filter_map(|(i, f)| {
            let f = f.as_ref()?;
            let best = *f.first()?;
            f.iter().all(|at| close(*at, best)).then_some((i, best))
        }).collect();
        let nearest = |i: usize, among: &mut dyn Iterator<Item = usize>| among.filter(|o| *o != i)
            .min_by(|a, b| self.spots[i].far(&self.spots[*a]).total_cmp(&self.spots[i].far(&self.spots[*b])));
        let picked: Vec<Option<Shift>> = found.iter().enumerate().map(|(i, f)| {
            let f = f.as_ref()?;
            let best = *f.first()?;
            if f.iter().all(|at| close(*at, best)) { return Some(best); }
            // Rows that repeat look the same, so go where the nearest other mark went.
            let with = nearest(i, &mut sure.iter().map(|s| s.0)).and_then(|o| sure.iter().find(|s| s.0 == o)).map(|s| s.1);
            let now = self.spots[i].at.unwrap_or((0, 0));
            [with, Some(now)].into_iter().flatten().find_map(|w| f.iter().find(|at| close(**at, w)).copied()).or(Some(best))
        }).collect();
        // Marks on blank areas go with the nearest one that is not.
        let guides: Vec<Option<usize>> = (0..self.spots.len())
            .map(|i| if found[i].is_some() { None } else { nearest(i, &mut (0..found.len()).filter(|o| found[*o].is_some())) }).collect();
        for ((spot, found), picked) in self.spots.iter_mut().zip(&found).zip(picked) {
            if found.is_none() { continue; }
            if picked.is_some() {
                (spot.at, spot.misses) = (picked, 0);
            } else {
                // Without a scroll, something may only be passing over it.
                spot.misses = spot.misses.saturating_add(1);
                if settled || spot.misses >= 2 { spot.at = None; }
            }
        }
        for (i, guide) in guides.into_iter().enumerate() {
            if let Some(guide) = guide { self.spots[i].at = self.spots[guide].at; }
        }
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

    fn spot(view: &View, mark: usize, (l, t, r, b): (f32, f32, f32, f32)) -> Spot {
        let print = Print::new(view, paint::Rect { l, t, r, b });
        Spot { mark, tail: false, center: ((l + r) / 2., (t + b) / 2.), print, misses: 0, at: Some((0, 0)) }
    }

    #[test]
    fn a_mark_is_found_again_after_scrolling_and_hidden_when_its_content_is_gone() {
        let area = paint::Rect { l: 100., t: 144., r: 165., b: 153. };
        let print = Print::new(&view(0), area).unwrap();
        let find = |view: &View| print.find(view, (0, 0), 0, true).first().copied();
        assert_eq!(find(&view(0)), Some((0, 0)));
        for scroll in [1, 16, 45, -60] {
            assert_eq!(find(&view(scroll)), Some((0, -scroll)), "{scroll}");
        }
        assert_eq!(find(&view(2000)), None);
        // A darker page is still the same page.
        let dark: Vec<u8> = page(16).iter().map(|p| p / 2 + 10).collect();
        assert_eq!(find(&View::new((0, 0, COLS, ROWS), &dark, COLS, ROWS)), Some((0, -16)));
        assert!(Print::new(&view(0), paint::Rect { l: 375., t: 100., r: 390., b: 110. }).is_none(), "nothing to recognise there");
    }

    /// A list that scrolls beside a part of the window that does not.
    #[test]
    fn marks_in_a_list_leave_the_ones_beside_it_where_they_are() {
        let window = |scroll: i32| {
            let (list, still) = (page(scroll), page(0));
            let mut bgra = still.clone();
            for (i, p) in bgra.chunks_exact_mut(4).enumerate() {
                let x = i as i32 % COLS;
                if x < 150 { p.copy_from_slice(&list[i * 4..][..4]); }
                // The edge of the list, which a mark on a row goes over.
                if x == 150 || x == 36 { p.fill(0); }
            }
            View::new((0, 0, COLS, ROWS), &bgra, COLS, ROWS)
        };
        let before = window(0);
        let mut follow = Follow {
            spots: vec![
                spot(&before, 0, (200., 144., 280., 152.)),
                spot(&before, 1, (30., 140., 154., 156.)),
                spot(&before, 2, (30., 204., 154., 220.)),
                // On nothing, beside the list.
                spot(&before, 3, (2., 150., 3., 151.)),
            ],
            ..Follow::default()
        };
        follow.spots[3].print = None;
        let mut check = |scroll: i32, want: [Option<Shift>; 4]| {
            follow.settle(&[window(scroll)], 0, true);
            assert_eq!(follow.spots.iter().map(|s| s.at).collect::<Vec<_>>(), want, "{scroll}");
        };
        check(48, [Some((0, 0)), Some((0, -48)), Some((0, -48)), Some((0, -48))]);
        check(23, [Some((0, 0)), Some((0, -23)), Some((0, -23)), Some((0, -23))]);
        check(3000, [Some((0, 0)), None, None, None]);
        check(0, [Some((0, 0)); 4]);
    }

    /// Set `BUADIVE_SCROLL` to a folder to try real screenshots: `before.bgra`, `after.bgra` and
    /// `marks`, with the width and height and then the area and expected shift of each mark.
    #[test]
    fn marks_follow_real_pages() {
        let Ok(dir) = std::env::var("BUADIVE_SCROLL") else { return };
        let read = |name: &str| std::fs::read(format!("{dir}/{name}")).unwrap();
        let marks: Vec<Vec<i32>> = String::from_utf8(read("marks")).unwrap().lines()
            .map(|l| l.split_whitespace().map(|v| v.parse().unwrap()).collect()).collect();
        let (w, h) = (marks[0][0], marks[0][1]);
        let [before, after] = ["before.bgra", "after.bgra"].map(|name| View::new((0, 0, w, h), &read(name), w, h));
        let spots = marks[1..].iter().enumerate()
            .map(|(i, m)| spot(&before, i, (m[0] as f32, m[1] as f32, m[2] as f32, m[3] as f32))).collect();
        let mut follow = Follow { spots, ..Follow::default() };
        let start = Instant::now();
        follow.settle(&[after], 0, true);
        println!("{:?} for {} marks", start.elapsed(), follow.spots.len());
        for (spot, m) in follow.spots.iter().zip(&marks[1..]) {
            println!("{m:?}: {:?}, recognisable: {}", spot.at, spot.print.is_some());
            let want = m.get(4).map(|dy| (0, *dy));
            assert!(match (spot.at, want) { (Some(a), Some(b)) => close(a, b), (a, b) => a == b }, "{m:?}: {:?}", spot.at);
        }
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
