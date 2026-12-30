//! Turns `annotate_screen` arguments into marks. Every kind of mark takes its place in the same
//! ways: a control's `id` or `name`, pixels of the last screenshot, or screen coordinates.
use crate::executor::ShotTransform;
use anyhow::{anyhow, Result};
use buadive_cursor::{arrow_to, occupied_areas, AnnotationItem, MarkShape};
use buadive_uia::UiSnapshot;
use serde_json::Value;

/// Left, top, right and bottom on the screen.
type Area = (i32, i32, i32, i32);

#[derive(Debug, Default)]
pub(crate) struct Placed {
    pub items: Vec<AnnotationItem>,
    /// Indexes of items placed by eye from a screenshot.
    pub rough: Vec<usize>,
    /// What could not be drawn, and why.
    pub missed: Vec<String>,
}

#[derive(Clone, Copy)]
struct Place {
    area: Area,
    from: Source,
}

#[derive(Clone, Copy, PartialEq)]
enum Source {
    Control,
    Screenshot,
    Screen,
}

fn number(obj: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|k| obj.get(*k)).and_then(|v| v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()))
}

fn numbers(value: Option<&Value>) -> Option<Vec<f64>> {
    value?.as_array()?.iter().map(Value::as_f64).collect()
}

fn text<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| obj.get(*k)).and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty())
}

/// The names of controls a call refers to, so that ones missing from the snapshot can be looked up.
pub(crate) fn names(args: &Value) -> Vec<String> {
    let items = args.get("items").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let mut names: Vec<String> = Vec::new();
    for obj in std::iter::once(args).chain(items) {
        for key in ["name", "to_name", "from_name"] {
            if let Some(name) = text(obj, &[key]) && !names.iter().any(|n| n == name) { names.push(name.to_owned()); }
        }
    }
    names
}

struct Reader<'a> {
    snap: Option<&'a UiSnapshot>,
    shot: Option<ShotTransform>,
}

impl Reader<'_> {
    fn control(&self, id: Option<&str>, name: Option<&str>, pad: i32) -> Option<Place> {
        if id.is_none() && name.is_none() { return None; }
        let r = self.snap?.find_node(id, name)?.rect;
        if r.is_empty() { return None; }
        Some(Place { area: (r.left - pad, r.top - pad, r.right + pad, r.bottom + pad), from: Source::Control })
    }

    /// Where a mark goes. `kind` decides how much room a bare point gets.
    fn place(&self, obj: &Value, kind: &str) -> Option<Place> {
        let snug = matches!(kind, "underline" | "strike" | "marker" | "cross" | "check");
        if let Some(found) = self.control(text(obj, &["id"]), text(obj, &["name"]), if snug { 1 } else { 6 }) {
            return Some(found);
        }
        let around = |x: i32, y: i32| match kind {
            "circle" => (x - 30, y - 30, x + 30, y + 30),
            _ => (x - 55, y - 21, x + 55, y + 21),
        };
        let area = |(x, y, w, h): (i32, i32, i32, i32)| (x, y, x + w, y + h);
        let size = |w: &[&str], h: &[&str]| Some((number(obj, w)?, number(obj, h)?));
        if let Some(shot) = self.shot {
            let found = |area| Some(Place { area, from: Source::Screenshot });
            if let Some(r) = numbers(obj.get("img_rect").or_else(|| obj.get("image_rect"))).filter(|r| r.len() == 4) {
                return found(area(shot.to_screen_rect(r[0], r[1], r[2], r[3])));
            }
            if let (Some(x), Some(y)) = (number(obj, &["ix"]), number(obj, &["iy"])) {
                return found(match size(&["iw", "width", "w"], &["ih", "height", "h"]) {
                    Some((w, h)) => area(shot.to_screen_rect(x, y, x + w, y + h)),
                    None => {
                        let (x, y) = shot.to_screen_point(x, y);
                        around(x, y)
                    }
                });
            }
        }
        let found = |area| Some(Place { area, from: Source::Screen });
        if let Some(r) = numbers(["rect", "bbox", "bounds"].iter().find_map(|k| obj.get(*k))).filter(|r| r.len() == 4) {
            let r: Vec<i32> = r.iter().map(|v| v.round() as i32).collect();
            let (l, t) = (r[0].min(r[2]), r[1].min(r[3]));
            return found((l, t, r[0].max(r[2]).max(l + 12), r[1].max(r[3]).max(t + 12)));
        }
        let radius = number(obj, &["rx", "r", "radius"]).map(|r| r.abs().round().max(6.) as i32);
        let center = (number(obj, &["cx"]), number(obj, &["cy"]));
        let centered = center.0.is_some() || kind == "circle" && radius.is_some();
        let (x, y) = (center.0.or(number(obj, &["x"]))?.round() as i32, center.1.or(number(obj, &["y"]))?.round() as i32);
        if centered && let Some(rx) = radius {
            let ry = number(obj, &["ry"]).map_or(rx, |r| r.abs().round().max(6.) as i32);
            return found((x - rx, y - ry, x + rx, y + ry));
        }
        found(match size(&["width", "w"], &["height", "h"]) {
            Some((w, h)) => area((x, y, (w.round() as i32).max(12), (h.round() as i32).max(12))),
            None => around(x, y),
        })
    }

    /// One end of an arrow: a control, an area or a point.
    fn end(&self, obj: &Value, key: &str) -> Option<Place> {
        let named = |suffix: &str| text(obj, &[&format!("{key}_{suffix}")]);
        if let Some(found) = self.control(named("id"), named("name"), 4) { return Some(found); }
        let point = |(x, y): (i32, i32), from| Place { area: (x, y, x, y), from };
        let image = obj.get(format!("img_{key}")).or_else(|| obj.get(format!("{key}_img")));
        if let (Some(at), Some(shot)) = (numbers(image), self.shot) {
            return match at[..] {
                [x, y] => Some(point(shot.to_screen_point(x, y), Source::Screenshot)),
                [a, b, c, d] => {
                    let (x, y, w, h) = shot.to_screen_rect(a, b, c, d);
                    Some(Place { area: (x, y, x + w, y + h), from: Source::Screenshot })
                }
                _ => None,
            };
        }
        match obj.get(key) {
            Some(Value::String(name)) => return self.control(Some(name.as_str()), Some(name.as_str()), 4),
            Some(inner @ Value::Object(_)) => return self.place(inner, "arrow"),
            Some(list) => if let Some([x, y]) = numbers(Some(list)).as_deref() {
                return Some(point((x.round() as i32, y.round() as i32), Source::Screen));
            },
            None => {}
        }
        let old = if key == "from" { ["x1", "y1"] } else { ["x2", "y2"] };
        let (x, y) = (number(obj, &[&format!("{key}_x"), old[0]])?, number(obj, &[&format!("{key}_y"), old[1]])?);
        Some(point((x.round() as i32, y.round() as i32), Source::Screen))
    }

    fn points(&self, obj: &Value) -> Option<(Vec<(i32, i32)>, Source)> {
        let read = |v: &Value| -> Vec<(f64, f64)> {
            v.as_array().into_iter().flatten().filter_map(|p| match numbers(Some(p)) {
                Some(pair) if pair.len() >= 2 => Some((pair[0], pair[1])),
                _ => Some((number(p, &["x"])?, number(p, &["y"])?)),
            }).collect()
        };
        let (points, from) = match (obj.get("img_points"), self.shot) {
            (Some(list), Some(shot)) => (read(list).into_iter().map(|(x, y)| shot.to_screen_point(x, y)).collect::<Vec<_>>(), Source::Screenshot),
            _ => (read(obj.get("points")?).into_iter().map(|(x, y)| (x.round() as i32, y.round() as i32)).collect(), Source::Screen),
        };
        (points.len() >= 2).then_some((points, from))
    }
}

fn kind_of(obj: &Value) -> String {
    let named = text(obj, &["type", "shape", "kind"]).map(|t| t.to_ascii_lowercase());
    match named.as_deref() {
        Some("oval" | "ellipse" | "ring") => "circle".into(),
        Some("polyline" | "stroke" | "freehand" | "path") => "line".into(),
        Some("text" | "callout" | "note") => "label".into(),
        Some("highlight" | "highlighter") => "marker".into(),
        Some("strikethrough" | "strikeout") => "strike".into(),
        Some("x" | "crossout") => "cross".into(),
        Some("tick" | "checkmark") => "check".into(),
        Some("number" | "badge") => "step".into(),
        Some("focus" | "dim") => "spotlight".into(),
        Some("connector" | "pointer") => "arrow".into(),
        Some("rect" | "rectangle" | "square" | "outline") => "box".into(),
        Some(kind) => kind.into(),
        None if ["points", "img_points"].iter().any(|k| obj.get(*k).is_some()) => "line".into(),
        None if ["from", "to", "img_from", "img_to", "from_x", "from_id", "from_name", "to_id", "to_name", "x1"]
            .iter().any(|k| obj.get(*k).is_some()) => "arrow".into(),
        None if obj.get("step").is_some() => "step".into(),
        None => "box".into(),
    }
}

/// `placed` are areas to keep arrows away from. `steps` counts the numbered marks so far.
fn read_one(obj: &Value, reader: &Reader, color: Option<&str>, label: Option<&str>, placed: &[Area], steps: &mut u32) -> std::result::Result<Vec<(AnnotationItem, Source)>, String> {
    let kind = kind_of(obj);
    let color = text(obj, &["color"]).or(color).map(str::to_owned);
    let label = text(obj, &["label", "text"]).or(label).map(str::to_owned);
    let what = text(obj, &["name", "to_name", "id", "to_id", "label"]).map_or_else(|| kind.clone(), |t| format!("{kind} \"{t}\""));
    let lost = || match text(obj, &["name", "to_name", "id", "to_id"]) {
        Some(_) => format!("{what}: no such control on screen, use img_rect from a screenshot"),
        None => format!("{what}: no usable position"),
    };
    let one = |item, from| Ok(vec![(item, from)]);
    match kind.as_str() {
        "line" => {
            let (points, from) = reader.points(obj).ok_or_else(lost)?;
            return one(AnnotationItem::Line { points, color, width: number(obj, &["width"]).map(|v| v as f32) }, from);
        }
        "arrow" => {
            let to = reader.end(obj, "to").or_else(|| reader.place(obj, "arrow")).ok_or_else(lost)?;
            let from = reader.end(obj, "from");
            let mut item = arrow_to(to.area, from.map(|f| f.area), placed, color, label);
            if let AnnotationItem::Arrow { double, curve, .. } = &mut item {
                *double = ["double", "both"].iter().any(|k| obj.get(*k).and_then(Value::as_bool) == Some(true));
                if let Some(bend) = number(obj, &["curve"]) { *curve = bend.clamp(-0.8, 0.8) as f32; }
            }
            return one(item, to.from);
        }
        _ => {}
    }
    let place = reader.place(obj, &kind).ok_or_else(lost)?;
    let (x, y, r, b) = place.area;
    let (width, height) = ((r - x).max(20), (b - y).max(16));
    let shape = match kind.as_str() {
        "label" => {
            let text = label.ok_or_else(|| format!("{what}: no text"))?;
            // Beside a control rather than on it. A bare position is exact.
            let bare = place.from == Source::Screen && obj.get("width").is_none() && obj.get("rect").is_none();
            let (x, y) = match (number(obj, &["x"]), number(obj, &["y"])) {
                (Some(x), Some(y)) if bare => (x.round() as i32, y.round() as i32),
                _ => (x, b + 8),
            };
            return one(AnnotationItem::Label { x, y, text, color }, place.from);
        }
        "circle" => {
            // An oval has to be larger than what it goes around, or it cuts the corners.
            let given = number(obj, &["rx", "r", "radius"]).is_some();
            let (wide, high) = if given { (0, 0) } else { ((width / 10).min(24) + 4, (height / 5).min(24) + 4) };
            return one(AnnotationItem::Circle {
                cx: (x + r) / 2, cy: (y + b) / 2, rx: width / 2 + wide, ry: Some(height / 2 + high), color, label,
            }, place.from);
        }
        "marker" => MarkShape::Marker,
        "underline" => MarkShape::Underline,
        "strike" => MarkShape::Strike,
        "cross" => MarkShape::Cross,
        "check" => MarkShape::Check,
        "bracket" => MarkShape::Bracket,
        "spotlight" => MarkShape::Spotlight,
        "step" => {
            *steps = number(obj, &["step", "number", "n"]).map_or(*steps + 1, |n| n.max(0.) as u32);
            MarkShape::Step(*steps)
        }
        _ => {
            let mut out = vec![(AnnotationItem::Box {
                x, y, width, height, color: color.clone(), label,
                fill_alpha: number(obj, &["fill_alpha"]).map(|v| v.clamp(0., 255.) as u8),
            }, place.from)];
            if obj.get("arrow").and_then(Value::as_bool) == Some(true) {
                out.push((arrow_to(place.area, None, placed, color, None), Source::Control));
            }
            return Ok(out);
        }
    };
    one(AnnotationItem::Mark { shape, x, y, width, height, color, label }, place.from)
}

/// Where a mark is, for checking that it is on the right display.
fn spot(item: &AnnotationItem) -> Option<(i32, i32)> {
    Some(match item {
        AnnotationItem::Box { x, y, width, height, .. } | AnnotationItem::Mark { x, y, width, height, .. } => (x + width / 2, y + height / 2),
        AnnotationItem::Circle { cx, cy, .. } => (*cx, *cy),
        AnnotationItem::Label { x, y, .. } => (*x, *y),
        AnnotationItem::Arrow { to_x, to_y, .. } => (*to_x, *to_y),
        AnnotationItem::Line { points, .. } => *points.first()?,
    })
}

pub(crate) fn read(args: &Value, snap: Option<&UiSnapshot>, shot: Option<ShotTransform>) -> Result<Placed> {
    let reader = Reader { snap, shot };
    let window = snap.map(|s| s.window.rect).filter(|r| !r.is_empty());
    let (color, label) = (text(args, &["color"]), text(args, &["label", "text"]));
    let mut out = Placed::default();
    let mut steps = 0;
    let items = match args.get("items").and_then(Value::as_array).filter(|items| !items.is_empty()) {
        Some(items) => items.iter().collect::<Vec<_>>(),
        None => vec![args],
    };
    // The label of the call is about the marks as a whole, so it is written once.
    let mut label = label.filter(|_| !items.iter().any(|i| text(i, &["label", "text"]).is_some()));
    // Arrows go where the other marks leave space, including marks that come later in the list.
    let is_arrow = |obj: &Value| kind_of(obj) == "arrow";
    let mut known: Vec<AnnotationItem> = items.iter().filter(|obj| !is_arrow(obj))
        .filter_map(|obj| read_one(obj, &reader, None, None, &[], &mut 0).ok()).flatten().map(|(item, _)| item).collect();
    for obj in items {
        let placed = if is_arrow(obj) { occupied_areas(&known) } else { Vec::new() };
        let marks = match read_one(obj, &reader, color, label, &placed, &mut steps) {
            Ok(marks) => {
                label = None;
                marks
            }
            Err(why) => {
                out.missed.push(why);
                continue;
            }
        };
        for (item, from) in marks {
            // Pixels of a screenshot passed as screen coordinates end up on another display.
            if from == Source::Screen && let (Some(win), Some((x, y))) = (window, spot(&item)) {
                let margin = 140;
                let wrong_side = win.bottom < 0 && y > 0 || win.right < 0 && x > 0;
                if wrong_side || x < win.left - margin || x > win.right + margin || y < win.top - margin || y > win.bottom + margin {
                    out.missed.push(format!(
                        "({x},{y}) is outside the active window [{},{}..{},{}]: for screenshot pixels use img_rect",
                        win.left, win.top, win.right, win.bottom
                    ));
                    continue;
                }
            }
            if from == Source::Screenshot { out.rough.push(out.items.len()); }
            if is_arrow(obj) { known.push(item.clone()); }
            out.items.push(item);
        }
    }
    if out.items.is_empty() {
        return Err(anyhow!("Nothing was drawn. {}", if out.missed.is_empty() {
            "annotate_screen needs an id, a name, or img_rect from a screenshot".to_owned()
        } else { out.missed.join("; ") }));
    }
    Ok(out)
}

/// Long enough to find every mark and read its label.
pub(crate) fn default_duration(items: &[AnnotationItem]) -> u64 {
    let words: usize = items.iter().map(|item| match item {
        AnnotationItem::Box { label, .. } | AnnotationItem::Circle { label, .. } | AnnotationItem::Arrow { label, .. }
        | AnnotationItem::Mark { label, .. } => label.as_deref().unwrap_or("").split_whitespace().count(),
        AnnotationItem::Label { text, .. } => text.split_whitespace().count(),
        AnnotationItem::Line { .. } => 0,
    }).sum();
    (9000 + 1500 * items.len() as u64 + 350 * words as u64).min(60_000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use buadive_uia::{Rect, UiNode};
    use serde_json::json;

    fn snap() -> UiSnapshot {
        let mut snap = UiSnapshot::default();
        snap.window.rect = Rect { left: 0, top: 100, right: 1700, bottom: 1100 };
        for (id, name, left, top) in [("e1", "Save", 400, 300), ("e2", "Cancel", 900, 700)] {
            snap.nodes.push(UiNode {
                id: id.into(), role: "btn".into(), name: name.into(), is_enabled: true,
                rect: Rect { left, top, right: left + 80, bottom: top + 30 }, ..Default::default()
            });
        }
        snap
    }

    fn shot() -> Option<ShotTransform> {
        // Two points for every pixel, below a menu bar.
        Some(ShotTransform { orig_left: 0, orig_top: 100, orig_width: 1700, orig_height: 1000, img_width: 850, img_height: 500 })
    }

    fn all(args: Value) -> Placed {
        read(&args, Some(&snap()), shot()).unwrap()
    }

    #[test]
    fn every_mark_can_be_placed_by_control_screenshot_or_screen() {
        let kinds = ["box", "circle", "underline", "marker", "strike", "cross", "check", "bracket", "spotlight", "step", "arrow"];
        for kind in kinds {
            for place in [json!({"id": "e1"}), json!({"name": "Save"}), json!({"img_rect": [200, 100, 240, 115]}),
                json!({"rect": [400, 300, 480, 330]}), json!({"x": 400, "y": 300, "width": 80, "height": 30}), json!({"ix": 220, "iy": 107})] {
                let mut item = place.clone();
                item["type"] = json!(kind);
                let drawn = all(json!({"items": [item]}));
                assert_eq!((drawn.items.len(), drawn.missed.len()), (1, 0), "{kind} {place}");
                let (x, y) = spot(&drawn.items[0]).unwrap();
                assert!((370..=510).contains(&x) && (280..=350).contains(&y), "{kind} {place}: {x} {y}");
                assert_eq!(drawn.rough.len(), usize::from(place.get("id").is_none() && place.get("img_rect").is_some() || place.get("ix").is_some()));
            }
        }
    }

    #[test]
    fn an_arrow_connects_two_controls_or_points_at_one() {
        let drawn = all(json!({"type": "arrow", "from_name": "Save", "to_id": "e2", "label": "then", "double": true}));
        let AnnotationItem::Arrow { from_x, from_y, to_x, to_y, double, .. } = drawn.items[0] else { panic!() };
        assert!((400..=500).contains(&from_x) && (300..=345).contains(&from_y), "{from_x} {from_y}");
        assert!((880..=985).contains(&to_x) && (685..=735).contains(&to_y) && double, "{to_x} {to_y}");
        let old = all(json!({"items": [{"type": "arrow", "from_x": 300, "from_y": 250, "to_x": 400, "to_y": 315}]}));
        assert!(matches!(old.items[0], AnnotationItem::Arrow { from_x: 300, from_y: 250, to_x: 400, to_y: 315, .. }));
        let image = all(json!({"img_from": [100, 100], "img_to": [200, 100]}));
        assert!(matches!(image.items[0], AnnotationItem::Arrow { from_x: 200, from_y: 300, to_x: 400, to_y: 300, .. }));
    }

    #[test]
    fn what_cannot_be_placed_is_reported_and_the_rest_is_drawn() {
        let drawn = all(json!({"color": "red", "label": "Start here", "items": [
            {"name": "Save", "type": "step"}, {"name": "Publish", "type": "step"}, {"name": "Cancel", "type": "step"}
        ]}));
        assert_eq!(drawn.items.len(), 2);
        assert!(drawn.missed.len() == 1 && drawn.missed[0].contains("Publish"), "{:?}", drawn.missed);
        // The label is written once, and steps count up.
        let AnnotationItem::Mark { label, color, shape, .. } = &drawn.items[0] else { panic!() };
        assert_eq!((label.as_deref(), color.as_deref(), *shape), (Some("Start here"), Some("red"), MarkShape::Step(1)));
        assert!(matches!(&drawn.items[1], AnnotationItem::Mark { label: None, .. }));
        assert!(read(&json!({"name": "Publish"}), Some(&snap()), None).is_err());
        assert!(read(&json!({}), Some(&snap()), None).is_err());
        assert_eq!(names(&json!({"name": "A", "items": [{"to_name": "B"}, {"name": "A"}]})), ["A", "B"]);
        assert!(default_duration(&drawn.items) > 9000);
    }
}
