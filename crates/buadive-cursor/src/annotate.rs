//! Marks drawn over the screen: boxes, circles, arrows, underlines, steps and labels.
//! They never take clicks. On a Mac they move with the page when it scrolls.
#[cfg(target_os = "macos")]
mod follow;
mod paint;

use crate::panel::{escape_down, main_scale, monitor_at, pump_messages, Panel};
use crate::typography::inter;
use anyhow::{anyhow, Result};
use paint::{layout, render};
use serde::{Deserialize, Serialize};
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, Instant};

pub(crate) const TITLE: &str = "BUADive Screen Annotations";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum AnnotationItem {
    #[serde(alias = "rect", alias = "highlight")]
    Box {
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        fill_alpha: Option<u8>,
    },
    #[serde(alias = "oval", alias = "ellipse")]
    Circle {
        cx: i32,
        cy: i32,
        rx: i32,
        #[serde(default)]
        ry: Option<i32>,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        label: Option<String>,
    },
    Arrow {
        from_x: i32,
        from_y: i32,
        to_x: i32,
        to_y: i32,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        label: Option<String>,
        /// How far it bends, as a part of its length. Negative bends the other way.
        #[serde(default)]
        curve: f32,
        /// Has a head at both ends.
        #[serde(default)]
        double: bool,
        /// What it starts at and what it points at, if that is known.
        #[serde(default)]
        from_area: Option<Area>,
        #[serde(default)]
        to_area: Option<Area>,
    },
    #[serde(alias = "polyline", alias = "stroke", alias = "freehand")]
    Line {
        points: Vec<(i32, i32)>,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        width: Option<f32>,
    },
    #[serde(alias = "text", alias = "callout")]
    Label {
        x: i32,
        y: i32,
        text: String,
        #[serde(default)]
        color: Option<String>,
    },
    /// A mark on or around an area.
    Mark {
        shape: MarkShape,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        label: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarkShape {
    /// Colour over the text, like a highlighter pen.
    Marker,
    Underline,
    Strike,
    Cross,
    Check,
    /// A bracket along the left side.
    Bracket,
    /// Darkens everything else.
    Spotlight,
    /// A box with a number on its corner.
    Step(u32),
}

/// Left, top, right and bottom, in screen points.
pub type Area = (i32, i32, i32, i32);

/// An arrow that ends at the edge of `to`, starting from an area, a point (an empty area), or a
/// free place nearby that stays clear of `avoid`.
pub fn arrow_to(to: Area, from: Option<Area>, avoid: &[Area], color: Option<String>, label: Option<String>) -> AnnotationItem {
    let screen = monitor_at((to.0 + to.2) / 2, (to.1 + to.3) / 2);
    paint::arrow(to, from, avoid, screen, color, label)
}

/// The areas that marks and their labels need, for keeping arrows away from them.
pub fn occupied_areas(items: &[AnnotationItem]) -> Vec<Area> {
    paint::occupied(items, monitor_at)
}

enum AnnotateCmd {
    Show {
        items: Vec<AnnotationItem>,
        /// Items placed by eye, whose edges should move to the content they are around.
        rough: Vec<usize>,
        duration_ms: u64,
        append: bool,
    },
    Clear,
}

static OVERLAY: OnceLock<mpsc::Sender<AnnotateCmd>> = OnceLock::new();

fn overlay_tx() -> Result<&'static mpsc::Sender<AnnotateCmd>> {
    if let Some(tx) = OVERLAY.get() {
        return Ok(tx);
    }
    let (tx, rx) = mpsc::channel::<AnnotateCmd>();
    std::thread::Builder::new()
        .name("buadive-screen-annotate".into())
        .spawn(move || {
            if let Err(e) = run_annotate_loop(rx) {
                tracing::warn!("Screen annotation overlay loop ended: {e:#}");
            }
        })?;
    let _ = OVERLAY.set(tx);
    OVERLAY
        .get()
        .ok_or_else(|| anyhow!("failed to initialize screen annotation overlay"))
}

/// Draws click-through marks over the desktop without stealing focus or blocking input.
///
/// `duration_ms == 0` persists until `clear_screen_annotations()` is called or Esc is pressed.
pub fn show_screen_annotations(items: Vec<AnnotationItem>, duration_ms: u64, append: bool) -> Result<usize> {
    show_fitted_annotations(items, Vec::new(), duration_ms, append)
}

/// Like `show_screen_annotations`. The items at the indexes in `rough` were placed by eye, so where
/// the screen can be read their edges are moved to the content they surround.
pub fn show_fitted_annotations(items: Vec<AnnotationItem>, rough: Vec<usize>, duration_ms: u64, append: bool) -> Result<usize> {
    if items.is_empty() {
        return Err(anyhow!("annotate_screen requires at least one annotation item"));
    }
    let count = items.len();
    overlay_tx()?
        .send(AnnotateCmd::Show { items, rough, duration_ms, append })
        .map_err(|_| anyhow!("screen annotation overlay channel closed"))?;
    SHOWING.store(true, std::sync::atomic::Ordering::Relaxed);
    Ok(count)
}

static SHOWING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether marks are on the screen right now.
pub fn annotations_showing() -> bool {
    SHOWING.load(std::sync::atomic::Ordering::Relaxed)
}

/// Immediately hides and clears all active on-screen annotations.
pub fn clear_screen_annotations() -> Result<()> {
    if let Some(tx) = OVERLAY.get() {
        let _ = tx.send(AnnotateCmd::Clear);
    }
    Ok(())
}

/// Time to draw one mark, and the pause before the next one starts.
const DRAW: f32 = 0.32;
const PAUSE: f32 = 0.14;
const FADE: f32 = 0.22;

struct Mark {
    /// Where it was put, before any scrolling.
    item: AnnotationItem,
    born: Instant,
    /// How far the content under it has moved. `None` while that content is out of sight.
    moved: Option<(i32, i32)>,
    /// The same for what an arrow starts at.
    tail: Option<(i32, i32)>,
}

impl Mark {
    /// How much of it has been drawn, from 0 to 1.
    fn drawn(&self) -> f32 {
        // It may start later, when it waits its turn.
        let t = Instant::now().saturating_duration_since(self.born).as_secs_f32() / DRAW;
        1. - (1. - t.clamp(0., 1.)).powi(3)
    }
}

fn run_annotate_loop(rx: mpsc::Receiver<AnnotateCmd>) -> Result<()> {
    let font = inter(true);
    let panel = Panel::new("BUADiveScreenAnnotateClass", TITLE)?;
    let mut marks: Vec<Mark> = Vec::new();
    let mut expires_at: Option<Instant> = None;
    let mut visible = false;
    let mut opacity = 0f32;
    let mut escape = false;
    // The last frame showed a mark that was not finished.
    let mut unfinished = false;
    #[cfg(target_os = "macos")]
    let mut follow = follow::Follow::default();

    loop {
        pump_messages();
        let drawing = marks.last().is_some_and(|m| m.drawn() < 1.);
        let fading = !marks.is_empty() && opacity < 1.;
        let wait = if drawing || fading { 16 } else if visible || !marks.is_empty() { 40 } else { 120 };
        let mut dirty = drawing || std::mem::replace(&mut unfinished, drawing);
        match rx.recv_timeout(Duration::from_millis(wait)) {
            #[cfg_attr(not(target_os = "macos"), allow(unused_mut, unused_variables))]
            Ok(AnnotateCmd::Show { mut items, rough, duration_ms, append }) => {
                let append = append && !expires_at.is_some_and(|at| Instant::now() >= at);
                if !append {
                    marks.clear();
                }
                #[cfg(target_os = "macos")]
                follow.start(&mut items, &rough, marks.len());
                // Many marks at once, such as numbers on every control, are drawn together.
                let pause = PAUSE.min(1.2 / items.len() as f32);
                let now = Instant::now();
                marks.extend(items.into_iter().enumerate().map(|(i, item)| Mark {
                    item,
                    born: now + Duration::from_secs_f32(pause * i as f32),
                    moved: Some((0, 0)),
                    tail: Some((0, 0)),
                }));
                expires_at = (duration_ms > 0).then(|| now + Duration::from_millis(duration_ms.clamp(500, 120_000)));
                dirty = true;
            }
            Ok(AnnotateCmd::Clear) => {
                expires_at = Some(Instant::now());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if marks.is_empty() {
            continue;
        }
        let down = !crate::input::is_synthetic_escape_active() && escape_down();
        if down && !escape {
            expires_at = Some(Instant::now());
        }
        escape = down;
        #[cfg(target_os = "macos")]
        {
            dirty |= follow.update(&mut marks);
        }
        #[cfg(target_os = "macos")]
        let away = follow.scrolling;
        #[cfg(not(target_os = "macos"))]
        let away = false;

        let over = expires_at.is_some_and(|at| Instant::now() >= at);
        let goal = if over || away { 0. } else { 1. };
        let step = wait as f32 / 1000. / FADE;
        let before = opacity;
        // Marks leave at once when the page moves, so that they never point at the wrong thing.
        opacity = if away { 0. } else if goal > opacity { (opacity + step).min(1.) } else { (opacity - step).max(goal) };
        if over && opacity == 0. {
            marks.clear();
            SHOWING.store(false, std::sync::atomic::Ordering::Relaxed);
            expires_at = None;
        }
        if opacity == 0. {
            if visible {
                panel.set_visible(false);
                visible = false;
            }
            continue;
        }
        if !dirty && opacity == before {
            continue;
        }
        let shown: Vec<(AnnotationItem, f32, (i32, i32))> = marks.iter()
            .filter_map(|m| Some((shifted(&m.item, m.moved?, m.tail?), m.drawn(), m.moved?))).collect();
        let items: Vec<&AnnotationItem> = shown.iter().map(|(item, ..)| item).collect();
        #[cfg(target_os = "macos")]
        let busy = |i: usize, a: paint::Rect| follow.busy(shown[i].2, a);
        #[cfg(not(target_os = "macos"))]
        let busy = |_: usize, _: paint::Rect| 0f32;
        let scale = main_scale();
        let labels = layout(&items, font, monitor_at, &busy);
        match render(&items, &labels, font, scale, monitor_at, |i| shown[i].1) {
            Some((x, y, pixmap)) => {
                panel.present_scaled(x, y, &pixmap, scale, opacity);
                panel.raise();
                if !visible {
                    panel.set_visible(true);
                    visible = true;
                }
            }
            None if visible => {
                panel.set_visible(false);
                visible = false;
            }
            None => {}
        }
    }
    Ok(())
}

/// The mark moved along with its content. An arrow is aimed again if its ends moved apart.
fn shifted(item: &AnnotationItem, (dx, dy): (i32, i32), tail: (i32, i32)) -> AnnotationItem {
    let mut item = item.clone();
    match &mut item {
        AnnotationItem::Box { x, y, .. } | AnnotationItem::Label { x, y, .. } | AnnotationItem::Mark { x, y, .. } =>
            (*x, *y) = (*x + dx, *y + dy),
        AnnotationItem::Circle { cx, cy, .. } => (*cx, *cy) = (*cx + dx, *cy + dy),
        AnnotationItem::Arrow { from_x, from_y, to_x, to_y, curve, from_area, to_area, .. } => {
            let by = |a: Area, (dx, dy): (i32, i32)| (a.0 + dx, a.1 + dy, a.2 + dx, a.3 + dy);
            (*from_area, *to_area) = (from_area.map(|a| by(a, tail)), to_area.map(|a| by(a, (dx, dy))));
            (*from_x, *from_y, *to_x, *to_y) = (*from_x + dx, *from_y + dy, *to_x + dx, *to_y + dy);
            if let (Some(from), Some(to), true) = (*from_area, *to_area, tail != (dx, dy)) {
                let (start, tip, bend) = paint::between(from, to, monitor_at(to.0, to.1));
                (*from_x, *from_y, *to_x, *to_y) = (start.0 as i32, start.1 as i32, tip.0 as i32, tip.1 as i32);
                *curve = bend;
            }
        }
        AnnotationItem::Line { points, .. } => for p in points { *p = (p.0 + dx, p.1 + dy); },
    }
    item
}

/// Writes a picture of every kind of mark, for checking them by eye.
pub fn preview(path: &str) -> Result<()> {
    paint::sample()?.save_png(path)?;
    Ok(())
}

pub fn parse_color(name: Option<&str>) -> (u8, u8, u8) {
    let Some(raw) = name.map(str::trim).filter(|s| !s.is_empty()) else {
        return (65, 124, 237);
    };
    if let Some(hex) = raw.strip_prefix('#') {
        if hex.len() == 6 && hex.is_ascii() {
            if let (Ok(r), Ok(g), Ok(b)) = (
                u8::from_str_radix(&hex[0..2], 16),
                u8::from_str_radix(&hex[2..4], 16),
                u8::from_str_radix(&hex[4..6], 16),
            ) {
                return (r, g, b);
            }
        }
    }
    match raw.to_ascii_lowercase().as_str() {
        "green" | "lime" | "emerald" => (34, 197, 94),
        "yellow" | "amber" | "gold" => (250, 204, 21),
        "orange" => (251, 146, 60),
        "red" | "crimson" => (239, 68, 68),
        "pink" | "magenta" | "rose" => (236, 72, 153),
        "purple" | "violet" => (168, 85, 247),
        "white" => (248, 250, 252),
        "black" => (24, 24, 27),
        "blue" => (65, 124, 237),
        _ => (56, 189, 248),
    }
}
