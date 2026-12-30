//! A time surface: ruler, rows with a gutter, zoom, pan, snapping, box
//! selection and the playhead.

use gpui::{CursorStyle, SharedString};

use super::surface::{alpha, mix, Align, Ev, HitKey, Painter, Pointer, Rgba4};

pub const RULER: f32 = 24.0;
const PAD: f32 = 14.0;

/// One row: what its gutter says. The editor draws its lane.
#[derive(Clone, Debug, Default)]
pub struct Row {
    pub id: u32,
    pub label: String,
    pub right: String,
    pub height: f32,
    pub indent: u32,
    pub color: Option<Rgba4>,
    /// Whether it is unfolded, for a row that holds others.
    pub open: Option<bool>,
    /// The tip of its add button.
    pub add: Option<SharedString>,
    pub selected: bool,
    pub dim: bool,
    pub bold: bool,
    pub header: bool,
}

impl Row {
    pub fn new(id: u32, label: impl Into<String>, height: f32) -> Self {
        Self {
            id,
            label: label.into(),
            height,
            ..Self::default()
        }
    }
    pub fn color(mut self, color: Rgba4) -> Self {
        self.color = Some(color);
        self
    }
    pub fn add(mut self, tip: impl Into<SharedString>) -> Self {
        self.add = Some(tip.into());
        self
    }
    pub fn indent(mut self, indent: u32) -> Self {
        self.indent = indent;
        self
    }
    pub fn right(mut self, right: impl Into<String>) -> Self {
        self.right = right.into();
        self
    }
    pub fn open(mut self, open: bool) -> Self {
        self.open = Some(open);
        self
    }
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
    pub fn dim(mut self, dim: bool) -> Self {
        self.dim = dim;
        self
    }
    pub fn header(mut self) -> Self {
        self.header = true;
        self.bold = true;
        self
    }
}

/// What a pointer event on the time surface means.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LaneEv {
    Seek(f32),
    Pick(u32),
    Toggle(u32),
    Add(u32),
    /// A click on the empty part of a row.
    Empty(u32),
    /// A double click on the empty part of a row, at a snapped time.
    Double(u32, f32),
    /// The selection box changed (`true` when let go).
    Box(bool),
    /// Scrolled, zoomed or panned.
    View,
}

#[derive(Clone, Debug)]
pub struct Lanes {
    pub t0: f32,
    pub pps: f32,
    pub gutter: f32,
    pub snap: bool,
    /// What the ruler counts, in the language of now.
    pub title: fn() -> String,
    /// Selection box in canvas pixels.
    pub marquee: Option<[f32; 4]>,
    pub boxes: bool,
    fitted: bool,
    scroll: f32,
    full: f32,
    w: f32,
    h: f32,
    length: f32,
    fps: f32,
}

impl Lanes {
    pub fn new(title: fn() -> String, gutter: f32) -> Self {
        Self {
            t0: 0.0,
            pps: 100.0,
            gutter,
            snap: true,
            title,
            marquee: None,
            boxes: false,
            fitted: true,
            scroll: 0.0,
            full: 0.0,
            w: 0.0,
            h: 0.0,
            length: 1.0,
            fps: 30.0,
        }
    }
    pub fn fit(&mut self) {
        self.fitted = true;
    }
    pub fn x(&self, t: f32) -> f32 {
        self.gutter + PAD + (t - self.t0) * self.pps
    }
    pub fn t(&self, x: f32) -> f32 {
        self.t0 + (x - self.gutter - PAD) / self.pps
    }
    /// Snap to `near` times first, then to whole frames.
    pub fn snapped(&self, t: f32, near: &[f32]) -> f32 {
        if !self.snap {
            return t;
        }
        near.iter()
            .copied()
            .filter(|n| (n - t).abs() * self.pps < 7.0)
            .min_by(|a, b| (a - t).abs().total_cmp(&(b - t).abs()))
            .unwrap_or((t * self.fps).round() / self.fps)
    }
    fn limit(&mut self) {
        let shown = (self.w - self.gutter - PAD * 2.0).max(1.0) / self.pps;
        self.t0 = self.t0.clamp(-0.1, (self.length - shown + 0.15).max(0.0));
    }

    fn zoom(&mut self, k: f32, x: f32) {
        let t = self.t(x.max(self.gutter));
        self.fitted = false;
        self.pps = (self.pps * k).clamp(20.0, 4000.0);
        self.t0 = t - (x.max(self.gutter) - self.gutter - PAD) / self.pps;
        self.limit();
    }

    /// Draw the ground, the rows and the ruler. `lane` draws a row's own
    /// content, clipped to it.
    pub fn paint(
        &mut self,
        p: &mut Painter,
        length: f32,
        fps: f32,
        rows: &[Row],
        mut lane: impl FnMut(&mut Painter, &Self, usize, f32, f32),
    ) {
        (self.w, self.h, self.length, self.fps) = (p.w, p.h, length.max(0.05), fps.max(1.0));
        if self.fitted {
            self.t0 = 0.0;
            self.pps = ((self.w - self.gutter - 34.0) / self.length).max(1.0);
        }
        self.full = RULER + rows.iter().map(|r| r.height).sum::<f32>();
        self.scroll = self.scroll.clamp(0.0, (self.full - self.h).max(0.0));
        let look = p.look;
        let (w, h, g) = (self.w, self.h, self.gutter);
        let x0 = self.x(0.0).max(g);
        let x1 = self.x(self.length);
        p.fill(x0, RULER, x1 - x0, h - RULER, look.panel);

        let pick = |steps: &[i32], px: f32| {
            steps
                .iter()
                .copied()
                .find(|s| *s as f32 / self.fps * self.pps >= px)
                .unwrap_or(*steps.last().unwrap_or(&1))
        };
        let major = pick(&[1, 2, 5, 10, 15, 30, 60, 150, 300, 600, 1800], 52.0);
        let minor = pick(&[1, 2, 5, 10, 15, 30, 60, 150, 300], 8.0);
        let first = ((self.t(g) * self.fps / minor as f32).floor() as i32 * minor).max(0);
        let last = ((self.length * self.fps).round() as i32).min((self.t(w) * self.fps) as i32);
        let ticks: Vec<(f32, i32, bool)> = (first..=last)
            .step_by(minor as usize)
            .map(|i| (self.x(i as f32 / self.fps), i, i % major == 0))
            .collect();
        for (x, _, big) in &ticks {
            let c = alpha(look.border, if *big { 0.75 } else { 0.35 });
            p.fill(x.round(), RULER, 1.0, h - RULER, c);
        }

        let this = &*self;
        // What lies outside the length is darker, under the rows' content: a
        // key at the very start or end keeps its colour.
        let shade = alpha(look.bg, 0.6);
        let outside = |p: &mut Painter, y: f32, h: f32| {
            p.fill(x1.max(g), y, w - x1.max(g), h, shade);
            p.fill(g, y, x0 - g, h, shade);
        };
        p.clipped(0.0, RULER, w, h - RULER, |p| {
            let mut y = RULER - this.scroll;
            for (i, row) in rows.iter().enumerate() {
                if y + row.height > RULER && y < h {
                    this.row(p, row, y);
                    outside(p, y, row.height);
                    p.clipped(g, y, w - g, row.height, |p| lane(p, this, i, y, row.height));
                    this.gutter(p, row, y);
                }
                y += row.height;
            }
            outside(p, y.max(RULER), h - y.max(RULER));
        });

        p.fill(0.0, 0.0, w, RULER, look.raised);
        p.clipped(g, 0.0, w - g, RULER, |p| {
            for (x, frame, big) in &ticks {
                let top = if *big { 14.0 } else { 19.0 };
                p.fill(x.round(), top, 1.0, RULER - top, alpha(look.dim, 0.6));
                if *big {
                    p.label(
                        frame.to_string(),
                        (x + 4.0, 10.0),
                        11.0,
                        look.dim,
                        false,
                        Align::Left,
                        None,
                    );
                }
            }
        });
        p.fill(g, 0.0, 1.0, h, look.border);
        p.label(
            (this.title)(),
            (10.0, 12.0),
            11.0,
            look.dim,
            false,
            Align::Left,
            None,
        );
        p.hit(
            HitKey::new("ruler", 0, 0),
            g,
            0.0,
            w - g,
            RULER,
            CursorStyle::ResizeLeftRight,
        );
        if this.full > h {
            let k = h - RULER;
            let bar = (k * k / (this.full - RULER)).max(24.0);
            let y = RULER + (k - bar) * this.scroll / (this.full - h).max(1.0);
            p.round(w - 7.0, y, 5.0, bar, 2.5, alpha(look.dim, 0.5));
        }
    }

    fn row(&self, p: &mut Painter, row: &Row, y: f32) {
        let look = p.look;
        if row.selected {
            p.fill(0.0, y, self.w, row.height, alpha(look.blue, 0.16));
        } else if row.header {
            p.fill(0.0, y, self.w, row.height, alpha(look.raised, 0.9));
        }
        p.fill(
            0.0,
            y + row.height - 1.0,
            self.w,
            1.0,
            alpha(look.border, 0.7),
        );
        p.hit(
            HitKey::new("lane", row.id, 0),
            self.gutter,
            y,
            self.w - self.gutter,
            row.height,
            CursorStyle::Arrow,
        );
    }

    fn gutter(&self, p: &mut Painter, row: &Row, y: f32) {
        let look = p.look;
        let g = self.gutter;
        let ground = if row.selected {
            mix(look.bg, look.blue, 0.2)
        } else if row.header {
            look.raised
        } else {
            look.bg
        };
        p.fill(0.0, y, g, row.height - 1.0, ground);
        let mid = if row.height > 60.0 {
            y + 14.0
        } else {
            y + row.height * 0.5
        };
        let mut x = 10.0 + row.indent as f32 * 13.0;
        p.hit(
            HitKey::new("row", row.id, 0),
            0.0,
            y,
            g,
            row.height,
            CursorStyle::PointingHand,
        );
        if let Some(open) = row.open {
            let c = look.dim;
            if open {
                p.path(
                    &[(x, mid - 2.5), (x + 4.0, mid + 2.0), (x + 8.0, mid - 2.5)],
                    c,
                    1.4,
                );
            } else {
                p.path(
                    &[(x + 2.0, mid - 4.0), (x + 6.0, mid), (x + 2.0, mid + 4.0)],
                    c,
                    1.4,
                );
            }
            p.hit(
                HitKey::new("twist", row.id, 0),
                x - 6.0,
                y,
                22.0,
                row.height,
                CursorStyle::PointingHand,
            );
        }
        if row.open.is_some() || row.indent > 0 {
            x += 15.0;
        }
        if let Some(color) = row.color {
            p.round(x, mid - 4.0, 8.0, 8.0, 2.0, color);
            x += 14.0;
        }
        let end = if row.add.is_some() { 30.0 } else { 10.0 };
        let right = if row.right.is_empty() {
            0.0
        } else {
            p.text_width(&row.right, 11.0) + 8.0
        };
        p.label(
            row.label.clone(),
            (x, mid),
            12.0,
            if row.dim { look.dim } else { look.fg },
            row.bold,
            Align::Left,
            Some(g - x - end - right),
        );
        if right > 0.0 {
            p.label(
                row.right.clone(),
                (g - end, mid),
                11.0,
                look.dim,
                false,
                Align::Right,
                None,
            );
        }
        if let Some(tip) = &row.add {
            let key = HitKey::new("add", row.id, 0);
            if p.hit(
                key,
                g - 26.0,
                mid - 10.0,
                20.0,
                20.0,
                CursorStyle::PointingHand,
            ) {
                p.round(g - 26.0, mid - 9.0, 18.0, 18.0, 4.0, look.border);
            }
            p.tip(tip.clone());
            let c = mix(look.dim, look.fg, 0.5);
            p.line((g - 21.0, mid), (g - 13.0, mid), c, 1.4);
            p.line((g - 17.0, mid - 4.0), (g - 17.0, mid + 4.0), c, 1.4);
        }
    }

    /// The playhead and the selection box, redrawn every frame.
    pub fn over(&self, p: &mut Painter, t: f32) {
        let look = p.look;
        let g = self.gutter;
        p.clipped(g, 0.0, self.w - g, self.h, |p| {
            let x = self.x(t);
            p.line((x, RULER), (x, self.h), look.fg, 1.4);
            let text = ((t * self.fps).round() as i32).to_string();
            let w = p.text_width(&text, 11.0) + 12.0;
            p.round(x - w * 0.5, 3.0, w, 17.0, 4.0, look.fg);
            p.covers.push([x - w * 0.5, 0.0, w, RULER]);
            p.label(text, (x, 11.5), 11.0, look.bg, true, Align::Center, None);
        });
        if let Some([x, y, w, h]) = self.marquee {
            p.card(x, y, w, h, 2.0, alpha(look.blue, 0.13), look.blue, 1.0);
        }
    }

    pub fn in_box(&self, x: f32, y: f32) -> bool {
        self.marquee
            .is_some_and(|[bx, by, w, h]| x >= bx && x <= bx + w && y >= by && y <= by + h)
    }

    /// Handle what belongs to the surface. `None` for the editor's own keys.
    pub fn event(&mut self, key: HitKey, ev: Ev, e: Pointer) -> Option<LaneEv> {
        match ev {
            Ev::Wheel(dx, dy) => {
                if e.mods.control || e.mods.platform {
                    self.zoom((dy * 0.004).exp(), e.at.0);
                } else if e.mods.shift || dx.abs() > dy.abs() {
                    self.fitted = false;
                    self.t0 -= (if dx != 0.0 { dx } else { dy }) / self.pps;
                    self.limit();
                } else {
                    self.scroll =
                        (self.scroll - dy * 0.8).clamp(0.0, (self.full - self.h).max(0.0));
                }
                return Some(LaneEv::View);
            }
            Ev::Pan => {
                self.fitted = false;
                self.t0 -= e.delta.0 / self.pps;
                self.scroll = (self.scroll - e.delta.1).clamp(0.0, (self.full - self.h).max(0.0));
                self.limit();
                return Some(LaneEv::View);
            }
            _ => {}
        }
        let id = key.a;
        match (key.kind, ev) {
            ("ruler", Ev::Down | Ev::Drag) => {
                let t = self.snapped(self.t(e.at.0), &[]).clamp(0.0, self.length);
                Some(LaneEv::Seek(t))
            }
            ("row", Ev::Click | Ev::Double) => Some(LaneEv::Pick(id)),
            ("twist", Ev::Click | Ev::Double) => Some(LaneEv::Toggle(id)),
            ("add", Ev::Click | Ev::Double) => Some(LaneEv::Add(id)),
            ("lane", Ev::Click) => Some(LaneEv::Empty(id)),
            ("lane", Ev::Double) => {
                let t = self.snapped(self.t(e.at.0), &[]).clamp(0.0, self.length);
                Some(LaneEv::Double(id, t))
            }
            ("lane", Ev::Drag) if self.boxes => {
                let (a, b) = (e.start, e.at);
                self.marquee = Some([
                    a.0.min(b.0),
                    a.1.min(b.1),
                    (a.0 - b.0).abs(),
                    (a.1 - b.1).abs(),
                ]);
                Some(LaneEv::Box(false))
            }
            ("lane", Ev::Drop) if self.marquee.is_some() => Some(LaneEv::Box(true)),
            ("ruler" | "row" | "twist" | "add" | "lane", _) => Some(LaneEv::View),
            _ => None,
        }
    }
}

/// A flag at a moment: how markers and notifies look in every editor.
pub fn flag(p: &mut Painter, key: HitKey, x: f32, y: f32, h: f32, name: &str, on: bool) {
    let c = p.look.yellow;
    let bg = p.look.bg;
    let w = (p.text_width(name, 12.0) + 14.0).min(130.0);
    let hot = p.hit(
        key,
        x - 5.0,
        y + 4.0,
        w + 8.0,
        h - 8.0,
        CursorStyle::ResizeLeftRight,
    );
    p.tip(name.to_string());
    let fill = mix(
        bg,
        c,
        if on {
            0.55
        } else if hot {
            0.38
        } else {
            0.25
        },
    );
    let line = if on { p.look.fg } else { c };
    p.line((x, y), (x, y + h), line, 1.5);
    p.card(x, y + 5.0, w, h - 10.0, 3.0, fill, line, 1.0);
    p.text_in(
        name.to_string(),
        x + 6.0,
        y + h * 0.5,
        mix(c, p.look.fg, 0.8),
        w - 8.0,
    );
}

/// A bar over a stretch of time with both ends draggable. `ends` names the
/// hit keys of its start and end.
#[allow(clippy::too_many_arguments)]
pub fn bar(
    p: &mut Painter,
    key: HitKey,
    ends: Option<(HitKey, HitKey)>,
    x0: f32,
    x1: f32,
    y: f32,
    h: f32,
    name: &str,
    color: Rgba4,
    on: bool,
) {
    let look = p.look;
    let hot = p.hit(key, x0, y, x1 - x0, h, CursorStyle::OpenHand);
    let fill = mix(
        look.bg,
        color,
        if on {
            0.5
        } else if hot {
            0.38
        } else {
            0.27
        },
    );
    let line = if on {
        mix(color, look.fg, 0.7)
    } else {
        alpha(color, 0.6)
    };
    p.card(
        x0 + 0.5,
        y,
        (x1 - x0 - 1.0).max(2.0),
        h,
        4.0,
        fill,
        line,
        if on { 1.6 } else { 1.0 },
    );
    p.text_in(
        name.to_string(),
        x0 + 9.0,
        y + h * 0.5,
        mix(color, look.fg, 0.8),
        x1 - x0 - 16.0,
    );
    if let Some((a, b)) = ends {
        for (key, x) in [(a, x0), (b, x1)] {
            if p.hit(key, x - 4.0, y, 8.0, h, CursorStyle::ResizeLeftRight) {
                p.round(x - 1.5, y + 3.0, 3.0, h - 6.0, 1.5, look.fg);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn painted() -> (Lanes, Painter) {
        let mut l = Lanes::new(|| "Frames".into(), 200.0);
        let mut p = Painter::headless(834.0, 200.0);
        let rows = [
            Row::new(1, "Notifies", 28.0).add("Add"),
            Row::new(2, "Keys", 28.0).open(true),
        ];
        l.paint(&mut p, 2.0, 30.0, &rows, |_, _, _, _, _| {});
        (l, p)
    }

    #[test]
    fn time_and_pixels_round_trip_and_snap() {
        let (l, _) = painted();
        assert!((l.t(l.x(1.23)) - 1.23).abs() < 1e-4);
        assert!((l.snapped(1.01, &[]) - 1.0).abs() < 1e-4);
        assert_eq!(l.snapped(1.01, &[1.015]), 1.015);
    }

    #[test]
    fn zooming_keeps_the_time_under_the_pointer() {
        let (mut l, _) = painted();
        let before = l.t(500.0);
        let mods = gpui::Modifiers {
            control: true,
            ..Default::default()
        };
        let e = Pointer {
            at: (500.0, 50.0),
            mods,
            ..Default::default()
        };
        l.event(HitKey::BACK, Ev::Wheel(0.0, 80.0), e);
        assert!((l.t(500.0) - before).abs() < 1e-3);
        assert!(l.pps > 300.0);
    }

    #[test]
    fn rows_answer_where_they_are_drawn() {
        let (mut l, p) = painted();
        assert_eq!(p.at((50.0, 40.0)), Some(HitKey::new("row", 1, 0)));
        assert_eq!(p.at((183.0, 38.0)), Some(HitKey::new("add", 1, 0)));
        assert_eq!(p.at((14.0, 66.0)), Some(HitKey::new("twist", 2, 0)));
        let key = p.at((l.x(1.0), 66.0)).unwrap();
        let e = Pointer {
            at: (l.x(1.0), 66.0),
            ..Default::default()
        };
        assert_eq!(l.event(key, Ev::Double, e), Some(LaneEv::Double(2, 1.0)));
    }
}
