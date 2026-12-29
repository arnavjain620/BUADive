//! Answers written straight onto the screen, without a panel behind them.
use crate::placement::{CELL, NOTCH, ScreenMap};
use crate::panel::{escape_down, main_scale, monitor_at, Panel};
use crate::screenshot::capture_without;
use crate::typography::{draw_outlined, inter, measure_text};
use fontdue::Font;
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant};
use tiny_skia::Pixmap;

const TITLE: &str = "BUA Dive Answer";
const SIZE: f32 = 18.;
const LINE: f32 = 25.;
/// Column widths to try. Narrow ones fit beside a page.
const WIDTHS: [f32; 3] = [400., 320., 250.];
/// Lines in one column. A longer answer continues in the next column, then on another page.
const MAX_LINES: usize = 20;
/// Space between columns.
const GAP: f32 = 28.;
/// Clear space kept at the sides and the bottom of the screen.
const MARGIN: f32 = 24.;
/// Ends a page that another one follows.
const MORE: &str = "Continues…";
/// Lines set aside while the length of an answer is still unknown, if there is space for them.
const ROOMS: [usize; 2] = [9, 4];
const EDGE: f32 = 6.;
const FADE: f32 = 0.25;
/// Size of the round close button.
const CLOSE: i32 = 24;
/// Pause between words.
const PACE: Duration = Duration::from_millis(40);

enum Message {
    /// An answer so far. More may follow.
    Part(String),
    /// A whole answer, and how long it stays once written out.
    Whole(String, Duration),
    Clear,
    /// The user is done with this answer.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Close,
}

/// Long enough to read, including the time to notice it.
pub fn reading_time(text: &str) -> Duration {
    Duration::from_millis((5000 + 380 * text.split_whitespace().count() as u64).clamp(8000, 240_000))
}

/// Writes click-through text word by word on the emptiest part of the main display, moving if that
/// fills up. Finishes an answer started with `stream_caption`. Esc hides it, and on a Mac so does its close button.
pub fn show_caption(text: &str, duration: Duration) {
    send(Message::Whole(text.to_owned(), duration));
}

/// Shows an answer that is still arriving. Pass all of the text so far each time.
pub fn stream_caption(text: &str) {
    send(Message::Part(text.to_owned()));
}

pub fn clear_caption() {
    send(Message::Clear);
}

fn send(message: Message) {
    static CAPTION: OnceLock<mpsc::Sender<Message>> = OnceLock::new();
    let tx = CAPTION.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new().name("buadive-caption".into()).spawn(move || run(rx));
        if let Err(e) = spawned {
            tracing::warn!("Answer text could not start: {e}");
        }
        tx
    });
    let _ = tx.send(message);
}

/// How often the place is checked while text is showing.
const RECHECK: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, PartialEq, Debug)]
struct Spot {
    x: i32,
    y: i32,
    /// Width of one column, and how many lines fit in it.
    width: f32,
    rows: usize,
    light: bool,
    /// Nowhere is blank enough, so the words need shading behind them.
    busy: bool,
}

struct Shown {
    text: String,
    /// The whole answer, and the part of it on the current page.
    all: Vec<String>,
    lines: Vec<String>,
    /// Index in `all` of the first line on this page.
    first: usize,
    /// The most lines a page can hold.
    limit: usize,
    /// When the next page replaces this one.
    turn: Option<Instant>,
    /// How long it stays once written out. `None` while more text may arrive.
    stay: Option<Duration>,
    /// Words written so far.
    words: usize,
    wrote: Instant,
    pixmap: Pixmap,
    scale: f32,
    /// Lines the pixmap has room for.
    room: usize,
    spot: Spot,
    /// A better place seen by the last check. Moving waits for a second one, so a passing change is ignored.
    unsettled: bool,
    checked: Instant,
    since: Instant,
    end: Option<Instant>,
}

impl Shown {
    fn new(text: String, stay: Option<Duration>) -> Option<Self> {
        let (spot, room) = place(&text, stay.is_none(), None)?;
        let now = Instant::now();
        let all = wrap(&text, inter(true), spot.width);
        let limit = capacity(spot.width, spot.rows, screen_width());
        let (pixmap, scale) = blank(spot, room)?;
        Some(Self {
            lines: page(&all, 0, limit), first: 0, turn: None,
            all, limit, pixmap, scale, text, spot, stay, room, words: 0, wrote: now,
            unsettled: false, checked: now, since: now, end: None,
        })
    }

    fn update(&mut self, text: String, stay: Option<Duration>) {
        let all = wrap(&text, inter(true), self.spot.width);
        if !continues(&self.all, &all) && self.first > 0 {
            // The text on earlier pages is no longer the same, so start again.
            (self.first, self.words, self.turn) = (0, 0, None);
        }
        let lines = page(&all, self.first, self.limit);
        let changed = !continues(&self.lines, &lines);
        (self.text, self.all, self.lines, self.stay, self.end) = (text, all, lines, stay, None);
        self.words = self.words.min(self.total());
        if self.lines.len() > self.room {
            self.room = (self.lines.len() + 2).min(self.limit);
            // A new column may not fit beside the first one here.
            self.spot = inside(self.spot, self.room, screen());
            // It may now reach content below, so look for a better place right away.
            (self.checked, self.unsettled) = (Instant::now() - RECHECK, true);
            self.redraw();
        } else if changed {
            self.redraw();
        }
    }

    /// Whether the answer needs more than one page.
    fn paged(&self) -> bool {
        self.all.len() > self.limit
    }

    /// Shows the next page once this one was written out and there was time to read it.
    fn turn_page(&mut self) {
        if self.first + self.limit >= self.all.len() || self.words < self.total() {
            return;
        }
        match self.turn {
            None => self.turn = Some(Instant::now() + reading_time(&self.lines.join(" "))),
            Some(at) if Instant::now() >= at => {
                self.first += self.limit - 1;
                self.lines = page(&self.all, self.first, self.limit);
                (self.words, self.turn) = (0, None);
                self.redraw();
            }
            Some(_) => {}
        }
    }

    /// Looks for a better place. Returns true if the text moved.
    fn check(&mut self) -> bool {
        self.checked = Instant::now();
        // Pages fill most of the screen, and moving would change which words are on them.
        if self.paged() { return false; }
        // Once the answer is complete, only the lines it uses matter.
        let room = if self.stay.is_some() { self.lines.len() } else { self.room };
        let Some((spot, room)) = place(&self.text, self.stay.is_none(), Some((self.spot, room))) else { return false };
        let better = spot != self.spot;
        let moves = better && self.unsettled;
        if moves {
            (self.spot, self.room, self.since) = (spot, room, Instant::now());
            self.all = wrap(&self.text, inter(true), spot.width);
            self.limit = capacity(spot.width, spot.rows, screen_width());
            self.lines = page(&self.all, 0, self.limit);
            self.words = self.words.min(self.total());
            self.redraw();
        }
        self.unsettled = better && !moves;
        moves
    }

    fn total(&self) -> usize {
        self.lines.iter().map(|l| l.split(' ').count()).sum()
    }

    fn redraw(&mut self) {
        if let Some((pixmap, scale)) = blank(self.spot, self.room) {
            (self.pixmap, self.scale) = (pixmap, scale);
            draw(&mut self.pixmap, scale, &self.lines, 0..self.words, self.spot);
        }
    }

    /// Writes the next words, faster when many are waiting. Returns whether any were added.
    fn write(&mut self) -> bool {
        let waiting = self.total().saturating_sub(self.words);
        if waiting == 0 {
            let last = self.first + self.lines.len() >= self.all.len();
            if last && self.end.is_none() && let Some(stay) = self.stay {
                // Earlier pages had their own time.
                let stay = if self.first > 0 { reading_time(&self.lines.join(" ")) } else { stay };
                self.end = Some(Instant::now() + stay);
            }
            return false;
        }
        if self.wrote.elapsed() < PACE {
            return false;
        }
        let next = self.words + 1 + waiting / 12;
        draw(&mut self.pixmap, self.scale, &self.lines, self.words..next, self.spot);
        (self.words, self.wrote) = (next.min(self.total()), Instant::now());
        true
    }
}

fn screen() -> (i32, i32, i32, i32) {
    monitor_at(0, 0).unwrap_or((0, 0, 1280, 720))
}

fn screen_width() -> i32 {
    let (left, _, right, _) = screen();
    right - left
}

/// Lines that fit in one column on a screen of this height, below the notch.
fn rows(height: i32) -> usize {
    let free = (height - NOTCH) as f32 - MARGIN * 2. - EDGE * 2.;
    ((free / LINE) as usize).clamp(4, MAX_LINES)
}

/// Lines that fit on the screen at once, in as many columns as there is space for.
fn capacity(width: f32, rows: usize, screen: i32) -> usize {
    // The last points are for rounding to whole samples.
    let free = screen as f32 - MARGIN * 2. - EDGE * 2. - CELL as f32 * 2.;
    (((free + GAP) / (width + GAP)) as usize).max(1) * rows
}

/// The lines of one page. All but the last page end with `MORE`, and the next page starts `limit - 1` lines later.
fn page(all: &[String], first: usize, limit: usize) -> Vec<String> {
    let rest = &all[first.min(all.len())..];
    if rest.len() <= limit {
        return rest.to_vec();
    }
    let mut lines = rest[..limit - 1].to_vec();
    lines.push(MORE.to_owned());
    lines
}

/// Moves a spot so that all of its columns are on the screen.
fn inside(spot: Spot, room: usize, (left, top, right, bottom): (i32, i32, i32, i32)) -> Spot {
    let ((w, h), edge) = (size(spot.width, spot.rows, room), MARGIN as i32);
    Spot {
        x: spot.x.min(right - w.ceil() as i32 - edge).max(left + edge),
        y: spot.y.min(bottom - h.ceil() as i32 - edge).max(top + NOTCH),
        ..spot
    }
}

/// True if `new` only adds words after `old`, so what is already written can stay.
fn continues(old: &[String], new: &[String]) -> bool {
    let Some((last, before)) = old.split_last() else { return true };
    new.len() >= old.len() && new[..before.len()] == *before
        && new[before.len()].strip_prefix(last.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

/// The answer lets clicks through, so its close button is a window of its own. The shared title keeps
/// both out of the picture that a blank place is looked for in.
#[cfg(target_os = "macos")]
fn close_button() -> Option<Panel> {
    Panel::clickable(TITLE, || send(Message::Close)).ok()
}

#[cfg(not(target_os = "macos"))]
fn close_button() -> Option<Panel> {
    None
}

/// Where the close button goes: left of the first line, or above it at the edge of the screen.
fn beside(spot: Spot, left: i32) -> (i32, i32) {
    let x = spot.x - CLOSE - 2;
    if x >= left + 2 { (x, spot.y + EDGE as i32) } else { (spot.x.max(left + 2), spot.y - CLOSE - 2) }
}

/// A white cross on a dark disc, with a light rim so that it shows on any background.
fn cross(scale: f32) -> Option<Pixmap> {
    use tiny_skia::{FillRule, LineCap, Paint, PathBuilder, Stroke, Transform};
    let (side, at) = (CLOSE as f32, Transform::from_scale(scale, scale));
    let pixels = (side * scale).ceil() as u32;
    let mut pixmap = Pixmap::new(pixels, pixels)?;
    let mut paint = Paint { anti_alias: true, ..Default::default() };
    for (inset, (r, g, b)) in [(0.5, (235, 235, 240)), (2., (38, 38, 42))] {
        paint.set_color_rgba8(r, g, b, 255);
        let disc = PathBuilder::from_circle(side / 2., side / 2., side / 2. - inset)?;
        pixmap.fill_path(&disc, &paint, FillRule::Winding, at, None);
    }
    let (near, far) = (side * 0.35, side * 0.65);
    let mut path = PathBuilder::new();
    path.move_to(near, near);
    path.line_to(far, far);
    path.move_to(far, near);
    path.line_to(near, far);
    paint.set_color_rgba8(255, 255, 255, 255);
    let stroke = Stroke { width: 2., line_cap: LineCap::Round, ..Default::default() };
    pixmap.stroke_path(&path.finish()?, &paint, &stroke, at, None);
    Some(pixmap)
}

#[test]
fn the_close_button_never_covers_the_answer() {
    for (x, y) in [(0, NOTCH), (24, NOTCH), (25, 400), (28, 400), (900, 700)] {
        let spot = Spot { x, y, width: 400., rows: 20, light: false, busy: false };
        let (left, top) = beside(spot, 0);
        assert!(left >= 0 && top > 0, "{x} {y}: {left} {top}");
        assert!(left + CLOSE <= x || top + CLOSE <= y, "{x} {y}: {left} {top}");
    }
    for scale in [1., 2.] {
        let button = cross(scale).unwrap();
        let at = |x: f32, y: f32| button.pixel((x * scale) as u32, (y * scale) as u32).unwrap();
        assert_eq!(at(0., 0.).alpha(), 0, "the corners are clear");
        assert!(at(12., 12.).red() > 200 && at(12., 5.).red() < 60 && at(12., 5.).alpha() == 255);
    }
}

fn run(rx: mpsc::Receiver<Message>) {
    let Ok(panel) = Panel::new("", TITLE) else { return };
    let close = close_button();
    let mut visible = false;
    let hide = |visible: &mut bool| {
        panel.set_visible(false);
        if let Some(close) = &close { close.set_visible(false); }
        *visible = false;
    };
    let mut shown: Option<Shown> = None;
    // It was closed while the answer was arriving, so the rest of it stays hidden.
    let mut dismissed = false;
    let mut opacity = 0.;
    loop {
        let busy = shown.as_ref().is_some_and(|s| {
            opacity < 1. || s.words < s.total() || s.turn.is_none() && s.end.is_none_or(|end| Instant::now() + Duration::from_millis(300) > end)
        });
        // A quick tap of Esc lasts only a few hundredths of a second.
        let wait = if busy { 16 } else if shown.is_some() { 20 } else { 150 };
        let (text, stay) = match rx.recv_timeout(Duration::from_millis(wait)) {
            // The last word may be cut in half.
            Ok(Message::Part(text)) => (text.rfind(char::is_whitespace).map(|end| text[..end].to_owned()), None),
            Ok(Message::Whole(text, stay)) => (Some(text), Some(stay)),
            Ok(Message::Clear) => {
                if shown.take().is_some() { hide(&mut visible); }
                dismissed = false;
                (None, None)
            }
            Ok(Message::Close) => {
                if let Some(s) = shown.take() {
                    dismissed = s.stay.is_none();
                    hide(&mut visible);
                }
                (None, None)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (None, None),
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        if let Some(text) = text {
            if dismissed {
                dismissed = stay.is_none();
            } else {
                match &mut shown {
                    Some(s) if s.stay.is_none() => s.update(text, stay),
                    _ => {
                        hide(&mut visible);
                        shown = Shown::new(text, stay);
                        opacity = 0.;
                    }
                }
            }
        }
        let Some(s) = &mut shown else { continue };
        let left = s.end.map_or(f32::MAX, |end| end.saturating_duration_since(Instant::now()).as_secs_f32());
        if left == 0. || (!crate::input::is_synthetic_escape_active() && escape_down()) {
            dismissed = left != 0. && s.stay.is_none();
            hide(&mut visible);
            shown = None;
            continue;
        }
        // The user may switch windows or scroll while reading.
        if !cfg!(target_os = "linux")
            && (opacity == 1. || s.unsettled)
            && s.checked.elapsed() >= RECHECK
        {
            if s.check() {
                hide(&mut visible);
                opacity = 0.;
            }
        }
        let page = s.first;
        s.turn_page();
        let wrote = s.write() || s.first != page;
        let next = (s.since.elapsed().as_secs_f32() / FADE).min(left / FADE).clamp(0.02, 1.);
        if next != opacity || wrote {
            opacity = next;
            panel.present_scaled(s.spot.x, s.spot.y, &s.pixmap, s.scale, opacity);
            if let Some(close) = &close && let Some(image) = cross(s.scale) {
                let (x, y) = beside(s.spot, screen().0);
                close.present_scaled(x, y, &image, s.scale, opacity);
            }
            if !visible {
                panel.set_visible(true);
                if let Some(close) = &close { close.set_visible(true); }
                visible = true;
            }
        }
    }
}

/// Where the text goes and how many lines there is room for: a blank area, or the least busy one.
/// Text already at `current` stays there unless it covers something and another place is clearly better.
fn place(text: &str, arriving: bool, current: Option<(Spot, usize)>) -> Option<(Spot, usize)> {
    let (left, top, right, bottom) = screen();
    let (across, down) = ((right - left) / CELL, (bottom - top) / CELL);
    let map = capture_without(Some(TITLE), (left, top, right - left, bottom - top), across, down)
        .ok()
        .and_then(|bgra| ScreenMap::new(&bgra, across as usize, down as usize));
    let Some(map) = map else {
        // The screen can't be read.
        return current.or_else(|| {
            let rows = rows(bottom - top);
            let room = wrap(text, inter(true), WIDTHS[0]).len().min(capacity(WIDTHS[0], rows, right - left));
            let (w, h) = size(WIDTHS[0], rows, room);
            let (x, y) = (left + (right - left - w as i32) / 2, top + ((bottom - top - h as i32) / 3).max(NOTCH));
            (room > 0).then_some((Spot { x, y, width: WIDTHS[0], rows, light: false, busy: true }, room))
        });
    };
    pick(&map, text, arriving, current.map(|(s, room)| (Spot { x: s.x - left, y: s.y - top, ..s }, room)))
        .map(|(s, room)| (Spot { x: s.x + left, y: s.y + top, ..s }, room))
}

fn pick(map: &ScreenMap, text: &str, arriving: bool, current: Option<(Spot, usize)>) -> Option<(Spot, usize)> {
    let (screen, rows) = (map.cols() as i32 * CELL, rows(map.rows() as i32 * CELL));
    let cells = |width, room| {
        let (w, h) = size(width, rows, room);
        ((w as i32 / CELL + 1) as usize, (h as i32 / CELL + 1) as usize)
    };
    let now = current.and_then(|(s, room)| {
        let (w, h) = cells(s.width, room);
        Some((s, room, map.at((s.x / CELL) as usize, (s.y / CELL) as usize, w, h)?))
    });
    let light = |area, (w, h)| {
        // Near the limit the colour stays as it was, so it doesn't flicker.
        let limit = match current { Some((s, _)) if s.light => 120, Some(_) => 160, None => 140 };
        map.brightness(area, w, h) > limit
    };
    if let Some((s, room, area)) = now.filter(|n| n.2.is_blank()) {
        return Some((Spot { light: light(area, cells(s.width, room)), busy: false, ..s }, room));
    }
    // Wide and roomy first; a later shape is used only if it covers clearly less.
    let mut best: Option<(f32, usize, crate::placement::Area)> = None;
    for spare in if arriving { &ROOMS[..] } else { &[0][..] } {
        for width in WIDTHS {
            let limit = capacity(width, rows, screen);
            let lines = wrap(text, inter(true), width).len().min(limit);
            if lines == 0 { return None; }
            // An answer still arriving keeps some space for its next lines.
            let room = if lines > *spare { (lines + if arriving { 2 } else { 0 }).min(limit) } else { *spare };
            let (w, h) = cells(width, room);
            if let Some(area) = map.best(w, h) && best.as_ref().is_none_or(|b| area.beats(&b.2)) {
                best = Some((width, room, area));
            }
        }
    }
    match (best, now) {
        (Some((width, room, area)), now) if now.as_ref().is_none_or(|n| area.beats(&n.2)) => {
            let (x, y) = (area.x as i32 * CELL, area.y as i32 * CELL);
            Some((Spot { x, y, width, rows, light: light(area, cells(width, room)), busy: !area.is_blank() }, room))
        }
        (_, Some((s, room, area))) => Some((Spot { light: light(area, cells(s.width, room)), busy: true, ..s }, room)),
        (_, None) => current,
    }
}

#[test]
fn a_narrower_column_is_used_when_only_a_margin_is_blank() {
    let (cols, rows) = (750, 490);
    // Text covers the page except for 320 points on the right.
    let mut bgra = vec![250u8; cols * rows * 4];
    for y in 0..rows {
        for x in (0..cols - 160).step_by(3) {
            if y % 9 < 5 { bgra[(y * cols + x) * 4..][..3].fill(30); }
        }
    }
    let map = ScreenMap::new(&bgra, cols, rows).unwrap();
    let text = "Air molecules scatter short blue wavelengths of sunlight far more than red.";
    for arriving in [false, true] {
        let (spot, room) = pick(&map, text, arriving, None).unwrap();
        assert!(!spot.busy && spot.light && spot.width == 250. && spot.x >= 1180, "{spot:?}");
        assert!(room >= wrap(text, inter(true), spot.width).len());
        assert_eq!(pick(&map, text, arriving, Some((spot, room))), Some((spot, room)), "it stays there");
        // From on top of the page it moves into the margin.
        let over = Spot { x: 300, y: 300, width: 400., rows: 20, light: true, busy: true };
        assert!(!pick(&map, text, arriving, Some((over, 4))).unwrap().0.busy);
    }
    assert!(pick(&map, "  ", false, None).is_none());
}

#[test]
fn only_words_over_other_content_are_shaded() {
    let lines = ["One two".to_string()];
    let clear = |busy| {
        let spot = Spot { x: 0, y: 0, width: 400., rows: 20, light: false, busy };
        let (mut pixmap, scale) = blank(spot, 1).unwrap();
        draw(&mut pixmap, scale, &lines, 0..2, spot);
        pixmap.pixels().iter().filter(|p| p.alpha() == 0).count() as f32 / pixmap.pixels().len() as f32
    };
    let (plain, shaded) = (clear(false), clear(true));
    assert!(plain > shaded + 0.05 && shaded > 0.5, "{plain} {shaded}");
}

fn size(width: f32, rows: usize, lines: usize) -> (f32, f32) {
    let columns = lines.div_ceil(rows).max(1) as f32;
    (width * columns + GAP * (columns - 1.) + EDGE * 2., lines.min(rows) as f32 * LINE + EDGE * 2.)
}

/// An empty image with room for this many lines, and its pixels per point.
fn blank(spot: Spot, lines: usize) -> Option<(Pixmap, f32)> {
    let (scale, (w, h)) = (main_scale(), size(spot.width, spot.rows, lines));
    Some((Pixmap::new((w * scale).ceil() as u32, (h * scale).ceil() as u32)?, scale))
}

/// Fills left, top, right and height with a mostly opaque colour.
fn shade(pixmap: &mut Pixmap, (r, g, b): (u8, u8, u8), [left, top, right, height]: [f32; 4]) {
    let mut paint = tiny_skia::Paint::default();
    paint.set_color_rgba8(r, g, b, 218);
    paint.blend_mode = tiny_skia::BlendMode::Source;
    if let Some(rect) = tiny_skia::Rect::from_ltrb(left.round(), top.round(), right.round(), (top + height).round()) {
        pixmap.fill_rect(rect, &paint, tiny_skia::Transform::identity(), None);
    }
}

/// Draws the words in `range`, counted over all lines. Lines start at the left so that written words stay put.
fn draw(pixmap: &mut Pixmap, scale: f32, lines: &[String], range: std::ops::Range<usize>, spot: Spot) {
    let Some(font) = inter(true) else { return };
    let (white, black) = ((255, 255, 255), (14, 14, 16));
    let (face, edge) = if spot.light { (black, white) } else { (white, black) };
    let mut index = 0;
    for (i, line) in lines.iter().enumerate() {
        let start = EDGE + (i / spot.rows) as f32 * (spot.width + GAP);
        let y = EDGE + (i % spot.rows) as f32 * LINE;
        let mut x = start;
        for word in line.split(' ') {
            if range.contains(&index) {
                if spot.busy {
                    let end = x + measure_text(word, SIZE, Some(font)) + EDGE;
                    shade(pixmap, edge, [if x == start { x - EDGE } else { x }, y, end, LINE].map(|v| v * scale));
                }
                draw_outlined(pixmap, font, word, SIZE, scale, x, y + 18., face, edge);
            }
            x += measure_text(word, SIZE, Some(font)) + measure_text(" ", SIZE, Some(font));
            index += 1;
        }
    }
}

#[test]
fn an_arriving_answer_adds_words_without_moving_written_ones() {
    let text = "Red, green and blue make white light, which is why screens use tiny dots of each.\nPrinters use cyan, magenta and yellow.";
    let ends: Vec<_> = text.char_indices().filter(|(_, c)| c.is_whitespace()).map(|(i, _)| i).collect();
    for pair in ends.windows(2) {
        let [old, new] = [pair[0], pair[1]].map(|end| wrap(&text[..end], inter(true), WIDTHS[0]));
        assert!(continues(&old, &new), "{old:?} -> {new:?}");
    }
    let lines = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert!(!continues(&lines(&["Opened Maps"]), &lines(&["Opened Mapsy"])));
    assert!(!continues(&lines(&["One", "two"]), &lines(&["One"])));
}

fn wrap(text: &str, font: Option<&Font>, width: f32) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.replace("**", "").replace('`', "").lines() {
        let mut line = String::new();
        for word in paragraph.split_whitespace().flat_map(|word| split(word, font, width)) {
            let longer = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
            if measure_text(&longer, SIZE, font) <= width {
                line = longer;
            } else {
                lines.push(std::mem::replace(&mut line, word.to_owned()));
            }
        }
        if !line.is_empty() { lines.push(line); }
    }
    lines
}

/// Cuts a word that is wider than a line, such as a web address, into parts that fit.
fn split<'a>(word: &'a str, font: Option<&Font>, width: f32) -> Vec<&'a str> {
    if measure_text(word, SIZE, font) <= width {
        return vec![word];
    }
    let (mut parts, mut start) = (Vec::new(), 0);
    for (i, c) in word.char_indices() {
        if i > start && measure_text(&word[start..i + c.len_utf8()], SIZE, font) > width {
            parts.push(&word[start..i]);
            start = i;
        }
    }
    parts.push(&word[start..]);
    parts
}

#[test]
fn answers_wrap_within_the_width_and_lose_no_words() {
    let font = inter(true);
    let lines = wrap("The **total** is 42.\n\nIt adds `6` sevens.", font, 400.);
    assert_eq!(lines, ["The total is 42.", "It adds 6 sevens."]);
    let text = "several words that need wrapping ".repeat(80);
    let long = wrap(&text, font, 400.);
    assert!(long.len() > MAX_LINES);
    assert_eq!(long.join(" "), text.trim());
    assert!(long.iter().all(|l| measure_text(l, SIZE, font) <= 400.));
    let link = format!("https://example.com/{}", "path-é/".repeat(40));
    let parts = wrap(&link, font, 250.);
    assert_eq!(parts.concat(), link);
    assert!(parts.iter().all(|l| measure_text(l, SIZE, font) <= 250.));
    assert!(wrap("  ", font, 400.).is_empty());
    assert!(reading_time("42") >= Duration::from_secs(8));
}

#[test]
fn a_long_answer_uses_more_columns_and_then_more_pages() {
    let font = inter(true);
    for (cols, screen_rows) in [(756, 491), (512, 332), (1280, 720)] {
        let map = ScreenMap::new(&vec![20u8; cols * screen_rows * 4], cols, screen_rows).unwrap();
        for count in [5, 60, 200, 1500] {
            let text = (0..count).map(|i| format!("word{i}")).collect::<Vec<_>>().join(" ");
            for arriving in [false, true] {
                let (spot, room) = pick(&map, &text, arriving, None).expect("a long answer is always shown");
                let (w, h) = size(spot.width, spot.rows, room);
                assert!(spot.x >= 0 && spot.x as f32 + w <= (cols as i32 * CELL) as f32, "{cols} {count} {spot:?} {w}");
                assert!(spot.y >= NOTCH && spot.y as f32 + h <= (screen_rows as i32 * CELL) as f32, "{count} {spot:?} {h}");
                // Reading every page gives back the whole answer.
                let all = wrap(&text, font, spot.width);
                let limit = capacity(spot.width, spot.rows, cols as i32 * CELL);
                let (mut first, mut read) = (0, Vec::new());
                loop {
                    let mut lines = page(&all, first, limit);
                    assert!(lines.len() <= room, "{} lines, room for {room}", lines.len());
                    if first + limit >= all.len() { read.extend(lines); break; }
                    assert_eq!(lines.pop().as_deref(), Some(MORE));
                    read.extend(lines);
                    first += limit - 1;
                }
                assert_eq!(read.join(" "), text);
            }
        }
    }
    // A growing answer near the right edge moves so that its second column is visible.
    let near = Spot { x: 1100, y: 600, width: 400., rows: 20, light: false, busy: false };
    let moved = inside(near, 30, (0, 0, 1512, 982));
    assert!(moved.x as f32 + size(400., 20, 30).0 <= 1512. && moved.y as f32 + size(400., 20, 30).1 <= 982.);
}

#[test]
fn the_second_column_is_drawn_beside_the_first() {
    let spot = Spot { x: 0, y: 0, width: 250., rows: 4, light: false, busy: false };
    let lines: Vec<String> = (0..6).map(|i| format!("line {i}")).collect();
    let (mut pixmap, scale) = blank(spot, 6).unwrap();
    draw(&mut pixmap, scale, &lines, 0..12, spot);
    let ink = |left: f32, top: f32, right: f32, bottom: f32| {
        let (w, inside) = (pixmap.width(), |v: u32, a: f32, b: f32| (v as f32) >= a * scale && (v as f32) < b * scale);
        pixmap.pixels().iter().enumerate()
            .filter(|(i, p)| p.alpha() > 0 && inside(*i as u32 % w, left, right) && inside(*i as u32 / w, top, bottom)).count()
    };
    let column = EDGE + 250. + GAP;
    assert!(ink(0., 0., 250., 110.) > 0 && ink(column, 0., column + 250., LINE * 2.) > 0);
    assert_eq!(ink(column, LINE * 2. + EDGE * 2., column + 250., 200.), 0, "only two lines are left for it");
}
