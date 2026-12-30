//! One GPU surface for an editor's 2D canvases: timelines, curve views, blend
//! maps and cost lanes.
//!
//! An editor paints with a [`Painter`] (shapes, text and hit areas) and answers
//! pointer events by [`HitKey`]. [`Canvas2d`] owns the surface, keeps the base
//! layer until something it shows changes, and draws the overlay every frame.

use std::rc::Rc;

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::menu::context_menu::ContextMenu;
use crate::menu::popup_menu::PopupMenu;
use crate::{ActiveTheme, Theme};

pub type Pt = (f32, f32);
pub type Rgba4 = [f32; 4];

/// What the pointer is on. Plain data, so canvases can be tested headless.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HitKey {
    pub kind: &'static str,
    pub a: u32,
    pub b: u32,
}

impl HitKey {
    pub const BACK: Self = Self::new("", 0, 0);
    pub const fn new(kind: &'static str, a: u32, b: u32) -> Self {
        Self { kind, a, b }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Area {
    Rect([f32; 4]),
    Along(Pt, Pt, f32),
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub key: HitKey,
    pub area: Area,
    pub clip: [f32; 4],
    pub cursor: CursorStyle,
    pub tip: Option<SharedString>,
}

impl Hit {
    pub fn contains(&self, p: Pt) -> bool {
        let c = self.clip;
        if p.0 < c[0] || p.1 < c[1] || p.0 > c[2] || p.1 > c[3] {
            return false;
        }
        match self.area {
            Area::Rect([x, y, w, h]) => p.0 >= x && p.0 <= x + w && p.1 >= y && p.1 <= y + h,
            Area::Along(a, b, r) => segment_distance(p, a, b) <= r,
        }
    }
}

pub fn segment_distance(p: Pt, a: Pt, b: Pt) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let l2 = dx * dx + dy * dy;
    let t = if l2 > 1e-6 {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / l2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p.0 - a.0 - t * dx).hypot(p.1 - a.1 - t * dy)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ev {
    Down,
    Click,
    Double,
    Drag,
    /// The drag ended.
    Drop,
    /// Middle-button drag.
    Pan,
    Wheel(f32, f32),
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Pointer {
    pub at: Pt,
    pub delta: Pt,
    pub start: Pt,
    pub mods: Modifiers,
    /// The first move of a drag.
    pub first: bool,
}

/// The theme's colours in the form shapes take, plus the canvases' own accents.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    pub bg: Rgba4,
    pub panel: Rgba4,
    pub raised: Rgba4,
    pub border: Rgba4,
    pub fg: Rgba4,
    pub dim: Rgba4,
    pub blue: Rgba4,
    pub green: Rgba4,
    pub yellow: Rgba4,
    pub red: Rgba4,
    /// Selected, active or live.
    pub orange: Rgba4,
    pub axes: [Rgba4; 3],
}

pub const ORANGE: u32 = 0xf97316;

pub fn hex(rgb: u32) -> Rgba4 {
    [
        ((rgb >> 16) & 255) as f32 / 255.0,
        ((rgb >> 8) & 255) as f32 / 255.0,
        (rgb & 255) as f32 / 255.0,
        1.0,
    ]
}
pub fn alpha(mut c: Rgba4, a: f32) -> Rgba4 {
    c[3] *= a;
    c
}
pub fn mix(a: Rgba4, b: Rgba4, t: f32) -> Rgba4 {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}
pub fn to_hsla(c: Rgba4) -> Hsla {
    Hsla::from(Rgba {
        r: c[0],
        g: c[1],
        b: c[2],
        a: c[3],
    })
}

impl Look {
    pub fn new(theme: &Theme) -> Self {
        let c = |h: Hsla| {
            let c = Rgba::from(h);
            [c.r, c.g, c.b, c.a]
        };
        Self {
            bg: c(theme.background),
            panel: mix(c(theme.background), c(theme.foreground), 0.025),
            raised: c(theme.secondary),
            border: c(theme.border),
            fg: c(theme.foreground),
            dim: c(theme.muted_foreground),
            blue: c(theme.blue),
            green: c(theme.green),
            yellow: c(theme.yellow),
            red: c(theme.red),
            orange: hex(ORANGE),
            axes: [hex(0xef4444), hex(0x22c55e), hex(0x3b82f6)],
        }
    }

    /// Fixed dark colours, for tests without a theme.
    pub fn headless() -> Self {
        let (k, w) = (hex(0x0a0a0a), hex(0xfafafa));
        Self {
            bg: k,
            panel: k,
            raised: hex(0x171717),
            border: hex(0x262626),
            fg: w,
            dim: hex(0xa3a3a3),
            blue: hex(0x3b82f6),
            green: hex(0x22c55e),
            yellow: hex(0xeab308),
            red: hex(0xef4444),
            orange: hex(ORANGE),
            axes: [w; 3],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Shape {
    a: [f32; 4],
    b: [f32; 4],
    fill: Rgba4,
    stroke: Rgba4,
    clip: [f32; 4],
    p: [f32; 4],
}

const RECT: f32 = 0.0;
const DIAMOND: f32 = 1.0;
const LINE: f32 = 3.0;
const TRIANGLE: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug)]
pub struct Label {
    pub text: SharedString,
    /// The anchor: vertically the middle of the line.
    pub at: Pt,
    pub size: f32,
    pub color: Rgba4,
    pub bold: bool,
    pub align: Align,
    pub max: Option<f32>,
    pub clip: [f32; 4],
}

/// Collects one layer of a canvas.
pub struct Painter {
    pub w: f32,
    pub h: f32,
    pub look: Look,
    pub hover: Option<HitKey>,
    pub shapes: Vec<Shape>,
    pub labels: Vec<Label>,
    pub hits: Vec<Hit>,
    /// Places where the overlay hides the base layer's text.
    pub covers: Vec<[f32; 4]>,
    clip: [f32; 4],
    measure: Rc<dyn Fn(&str, f32, bool) -> f32>,
}

impl Painter {
    pub fn new(
        size: Pt,
        look: Look,
        hover: Option<HitKey>,
        measure: Rc<dyn Fn(&str, f32, bool) -> f32>,
    ) -> Self {
        Self {
            w: size.0,
            h: size.1,
            look,
            hover,
            shapes: Vec::new(),
            labels: Vec::new(),
            hits: Vec::new(),
            covers: Vec::new(),
            clip: [0.0, 0.0, size.0, size.1],
            measure,
        }
    }

    /// A painter without a window, for tests of what a canvas draws and where
    /// it reacts.
    pub fn headless(w: f32, h: f32) -> Self {
        Self::new(
            (w, h),
            Look::headless(),
            None,
            Rc::new(|t, s, _| t.chars().count() as f32 * s * 0.5),
        )
    }

    pub fn text_width(&self, text: &str, size: f32) -> f32 {
        (self.measure)(text, size, false)
    }

    /// Run `f` with everything it draws and hits kept inside the rectangle.
    pub fn clipped(&mut self, x: f32, y: f32, w: f32, h: f32, f: impl FnOnce(&mut Self)) {
        let was = self.clip;
        self.clip = [
            was[0].max(x),
            was[1].max(y),
            was[2].min(x + w),
            was[3].min(y + h),
        ];
        if self.clip[0] < self.clip[2] && self.clip[1] < self.clip[3] {
            f(self);
        }
        self.clip = was;
    }

    pub fn is_hovered(&self, key: HitKey) -> bool {
        self.hover == Some(key)
    }

    fn push(
        &mut self,
        kind: f32,
        a: [f32; 4],
        b: [f32; 4],
        fill: Rgba4,
        stroke: Rgba4,
        r: f32,
        w: f32,
    ) {
        self.shapes.push(Shape {
            a,
            b,
            fill,
            stroke,
            clip: self.clip,
            p: [r, w, kind, 0.0],
        });
    }

    pub fn fill(&mut self, x: f32, y: f32, w: f32, h: f32, color: Rgba4) {
        self.push(
            RECT,
            [x, y, w.max(0.0), h.max(0.0)],
            [0.0; 4],
            color,
            [0.0; 4],
            0.0,
            0.0,
        );
    }
    pub fn round(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: Rgba4) {
        self.push(
            RECT,
            [x, y, w.max(0.0), h.max(0.0)],
            [0.0; 4],
            color,
            [0.0; 4],
            r,
            0.0,
        );
    }
    #[allow(clippy::too_many_arguments)]
    pub fn card(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        color: Rgba4,
        stroke: Rgba4,
        width: f32,
    ) {
        self.push(
            RECT,
            [x, y, w.max(0.0), h.max(0.0)],
            [0.0; 4],
            color,
            stroke,
            r,
            width,
        );
    }
    pub fn dot(&mut self, at: Pt, r: f32, color: Rgba4) {
        self.round(at.0 - r, at.1 - r, r * 2.0, r * 2.0, r, color);
    }
    pub fn ring(&mut self, at: Pt, r: f32, color: Rgba4, stroke: Rgba4, width: f32) {
        self.card(
            at.0 - r,
            at.1 - r,
            r * 2.0,
            r * 2.0,
            r,
            color,
            stroke,
            width,
        );
    }
    pub fn diamond(&mut self, at: Pt, r: f32, color: Rgba4, stroke: Rgba4, width: f32) {
        self.push(
            DIAMOND,
            [at.0 - r, at.1 - r, r * 2.0, r * 2.0],
            [0.0; 4],
            color,
            stroke,
            1.0,
            width,
        );
    }
    pub fn line(&mut self, a: Pt, b: Pt, color: Rgba4, width: f32) {
        self.push(
            LINE,
            [a.0, a.1, b.0, b.1],
            [0.0; 4],
            color,
            [0.0; 4],
            0.0,
            width,
        );
    }
    pub fn dashed(&mut self, a: Pt, b: Pt, color: Rgba4, width: f32) {
        self.push(
            LINE,
            [a.0, a.1, b.0, b.1],
            [4.0, 4.0, 0.0, 0.0],
            color,
            [0.0; 4],
            0.0,
            width,
        );
    }
    pub fn path(&mut self, points: &[Pt], color: Rgba4, width: f32) {
        for pair in points.windows(2) {
            self.line(pair[0], pair[1], color, width);
        }
    }
    pub fn triangle(&mut self, a: Pt, b: Pt, c: Pt, color: Rgba4) {
        self.push(
            TRIANGLE,
            [a.0, a.1, b.0, b.1],
            [c.0, c.1, 0.0, 0.0],
            color,
            [0.0; 4],
            0.0,
            0.0,
        );
    }

    /// Text cut with an ellipsis at `max` pixels; nothing if there is no room.
    pub fn text_in(
        &mut self,
        text: impl Into<SharedString>,
        x: f32,
        y: f32,
        color: Rgba4,
        max: f32,
    ) {
        if max >= 12.0 {
            self.label(text, (x, y), 12.0, color, false, Align::Left, Some(max));
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub fn label(
        &mut self,
        text: impl Into<SharedString>,
        at: Pt,
        size: f32,
        color: Rgba4,
        bold: bool,
        align: Align,
        max: Option<f32>,
    ) {
        self.labels.push(Label {
            text: text.into(),
            at,
            size,
            color,
            bold,
            align,
            max,
            clip: self.clip,
        });
    }

    /// Make a rectangle react. Returns whether the pointer is on it.
    pub fn hit(
        &mut self,
        key: HitKey,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        cursor: CursorStyle,
    ) -> bool {
        self.hit_area(key, Area::Rect([x, y, w, h]), cursor, None)
    }
    pub fn hit_area(
        &mut self,
        key: HitKey,
        area: Area,
        cursor: CursorStyle,
        tip: Option<SharedString>,
    ) -> bool {
        self.hits.push(Hit {
            key,
            area,
            clip: self.clip,
            cursor,
            tip,
        });
        self.is_hovered(key)
    }
    /// Name what the last hit area is.
    pub fn tip(&mut self, text: impl Into<SharedString>) {
        if let Some(hit) = self.hits.last_mut() {
            hit.tip = Some(text.into());
        }
    }

    /// What is drawn last at `p`.
    pub fn at(&self, p: Pt) -> Option<HitKey> {
        self.hits
            .iter()
            .rev()
            .find(|h| h.contains(p))
            .map(|h| h.key)
    }
}

// ---- renderer --------------------------------------------------------------

struct Buffer {
    buf: wgpu::Buffer,
    cap: u64,
    count: u32,
}

impl Buffer {
    fn new(device: &wgpu::Device) -> Self {
        Self {
            buf: Self::alloc(device, 64 * 1024),
            cap: 64 * 1024,
            count: 0,
        }
    }
    fn alloc(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("studio_shapes"),
            size,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }
    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, shapes: &[Shape]) {
        let bytes: &[u8] = bytemuck::cast_slice(shapes);
        if bytes.len() as u64 > self.cap {
            self.cap = (bytes.len() as u64).next_power_of_two();
            self.buf = Self::alloc(device, self.cap);
        }
        if !bytes.is_empty() {
            queue.write_buffer(&self.buf, 0, bytes);
        }
        self.count = shapes.len() as u32;
    }
}

pub struct ShapeRenderer {
    pipeline: wgpu::RenderPipeline,
    uniforms: wgpu::Buffer,
    bindings: wgpu::BindGroup,
    base: Buffer,
    over: Buffer,
}

pub const SHADER: &str = include_str!("surface.wgsl");

impl ShapeRenderer {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("studio_shapes"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("studio_shapes"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("studio_shapes_uniforms"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("studio_shapes"),
            layout: &layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniforms.as_entire_binding(),
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("studio_shapes"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let attributes = wgpu::vertex_attr_array![
            0 => Float32x4, 1 => Float32x4, 2 => Float32x4,
            3 => Float32x4, 4 => Float32x4, 5 => Float32x4,
        ];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("studio_shapes"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Shape>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &attributes,
                })],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        Self {
            pipeline,
            uniforms,
            bindings,
            base: Buffer::new(device),
            over: Buffer::new(device),
        }
    }

    /// Draw both layers. `base` is `None` when it has not changed.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        view: &wgpu::TextureView,
        size: Pt,
        scale: f32,
        clear: Rgba4,
        base: Option<&[Shape]>,
        over: &[Shape],
    ) {
        queue.write_buffer(
            &self.uniforms,
            0,
            bytemuck::cast_slice(&[size.0, size.1, scale, 0.0]),
        );
        if let Some(base) = base {
            self.base.upload(device, queue, base);
        }
        self.over.upload(device, queue, over);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("studio_canvas"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("studio_canvas"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: clear[0].into(),
                            g: clear[1].into(),
                            b: clear[2].into(),
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bindings, &[]);
            for layer in [&self.base, &self.over] {
                if layer.count > 0 {
                    pass.set_vertex_buffer(0, layer.buf.slice(..));
                    pass.draw(0..6, 0..layer.count);
                }
            }
        }
        queue.submit([encoder.finish()]);
    }
}

// ---- the element -----------------------------------------------------------

type MenuFn<E> = fn(&mut E, HitKey, Pointer, PopupMenu, &mut Window, &mut Context<E>) -> PopupMenu;
type DropFn<E, D> = fn(&mut E, &D, Pt, bool, &mut Window, &mut Context<E>);

/// What a canvas shows and does, as functions over the editor. `D` is what can
/// be dragged onto it.
pub struct CanvasSpec<E, D = ()> {
    pub id: &'static str,
    pub base: fn(&mut E, &mut Painter),
    pub over: fn(&mut E, &mut Painter),
    pub event: fn(&mut E, HitKey, Ev, Pointer, &mut Window, &mut Context<E>),
    pub menu: Option<MenuFn<E>>,
    /// A `D` over the canvas (`false`) or let go on it (`true`).
    pub drop: Option<DropFn<E, D>>,
}

impl<E, D> Clone for CanvasSpec<E, D> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<E, D> std::marker::Copy for CanvasSpec<E, D> {}

struct Press {
    key: HitKey,
    pointer: Pointer,
    button: MouseButton,
    moved: bool,
    clicks: usize,
}

pub struct Canvas2d<E: 'static, D: 'static = ()> {
    editor: WeakEntity<E>,
    spec: CanvasSpec<E, D>,
    surface: Option<WgpuSurfaceHandle>,
    renderer: Option<ShapeRenderer>,
    base: Option<Painter>,
    over_hits: Vec<Hit>,
    dirty: bool,
    bounds: Bounds<Pixels>,
    hover: Option<HitKey>,
    mouse: Option<Pt>,
    press: Option<Press>,
    menu_at: (HitKey, Pointer),
    _observe: Subscription,
}

impl<E: 'static, D: 'static> Canvas2d<E, D> {
    pub fn new(editor: &Entity<E>, spec: CanvasSpec<E, D>, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            let observe = cx.observe(editor, |this: &mut Self, _, cx| {
                this.dirty = true;
                cx.notify();
            });
            Self {
                editor: editor.downgrade(),
                spec,
                surface: None,
                renderer: None,
                base: None,
                over_hits: Vec::new(),
                dirty: true,
                bounds: Bounds::default(),
                hover: None,
                mouse: None,
                press: None,
                menu_at: (HitKey::BACK, Pointer::default()),
                _observe: observe,
            }
        })
    }

    /// Where its corner was drawn, in the window.
    pub fn origin(&self) -> Point<Pixels> {
        self.bounds.origin
    }

    pub fn size(&self) -> Pt {
        (
            f32::from(self.bounds.size.width),
            f32::from(self.bounds.size.height),
        )
    }

    fn local(&self, p: Point<Pixels>) -> Pt {
        (
            f32::from(p.x - self.bounds.origin.x),
            f32::from(p.y - self.bounds.origin.y),
        )
    }

    fn find(&self, p: Pt) -> Option<&Hit> {
        self.over_hits
            .iter()
            .rev()
            .find(|h| h.contains(p))
            .or_else(|| {
                self.base
                    .as_ref()
                    .and_then(|b| b.hits.iter().rev().find(|h| h.contains(p)))
            })
    }

    fn key_at(&self, p: Pt) -> HitKey {
        self.find(p).map_or(HitKey::BACK, |h| h.key)
    }

    fn send(&mut self, key: HitKey, ev: Ev, pointer: Pointer, window: &mut Window, cx: &mut App) {
        self.dirty = true;
        let event = self.spec.event;
        let _ = self
            .editor
            .update(cx, |editor, cx| event(editor, key, ev, pointer, window, cx));
    }

    fn down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.local(e.position);
        let pointer = Pointer {
            at,
            start: at,
            mods: e.modifiers,
            ..Pointer::default()
        };
        let key = self.key_at(at);
        self.press = Some(Press {
            key,
            pointer,
            button: e.button,
            moved: false,
            clicks: e.click_count,
        });
        if e.button == MouseButton::Left {
            self.send(key, Ev::Down, pointer, window, cx);
        }
        cx.notify();
    }

    fn moved(
        &mut self,
        e: &MouseMoveEvent,
        inside: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = self.local(e.position);
        if let Some(press) = &mut self.press {
            if e.pressed_button.is_none() {
                self.press = None;
                cx.notify();
                return;
            }
            let start = press.pointer.start;
            if !press.moved && (at.0 - start.0).hypot(at.1 - start.1) < 3.0 {
                return;
            }
            let pointer = Pointer {
                at,
                delta: (at.0 - press.pointer.at.0, at.1 - press.pointer.at.1),
                start,
                mods: e.modifiers,
                first: !press.moved,
            };
            press.moved = true;
            press.pointer.at = at;
            let (key, ev) = match press.button {
                MouseButton::Middle => (press.key, Ev::Pan),
                MouseButton::Left => (press.key, Ev::Drag),
                _ => return,
            };
            self.mouse = Some(at);
            self.send(key, ev, pointer, window, cx);
            cx.notify();
            return;
        }
        let hover = inside.then(|| self.find(at).map(|h| h.key)).flatten();
        self.mouse = inside.then_some(at);
        if hover != self.hover {
            self.hover = hover;
            self.dirty = true;
            cx.notify();
        }
    }

    fn up(&mut self, e: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(press) = self.press.take_if(|p| p.button == e.button) else {
            return;
        };
        let mut pointer = press.pointer;
        pointer.at = self.local(e.position);
        pointer.mods = e.modifiers;
        if press.button == MouseButton::Left {
            let ev = match (press.moved, press.clicks) {
                (true, _) => Ev::Drop,
                (false, n) if n >= 2 => Ev::Double,
                _ => Ev::Click,
            };
            self.send(press.key, ev, pointer, window, cx);
        }
        cx.notify();
    }

    fn wheel(&mut self, e: &ScrollWheelEvent, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.local(e.position);
        let d = e.delta.pixel_delta(px(40.0));
        let pointer = Pointer {
            at,
            start: at,
            mods: e.modifiers,
            ..Pointer::default()
        };
        self.send(
            self.key_at(at),
            Ev::Wheel(f32::from(d.x), f32::from(d.y)),
            pointer,
            window,
            cx,
        );
        cx.notify();
        cx.stop_propagation();
    }

    /// Build what changed, draw it, and return the labels to print over it.
    fn draw(
        &mut self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Label> {
        if self.bounds.size != bounds.size {
            self.dirty = true;
        }
        self.bounds = bounds;
        let size = self.size();
        if size.0 < 4.0 || size.1 < 4.0 {
            return Vec::new();
        }
        let look = Look::new(cx.theme());
        let text = window.text_system().clone();
        let font = window.text_style().font();
        let measure: Rc<dyn Fn(&str, f32, bool) -> f32> = Rc::new(move |t, s, bold| {
            let run = text_run(&font, t.len(), [1.0; 4], bold);
            f32::from(
                text.shape_line(t.to_string().into(), px(s), &[run], None)
                    .width,
            )
        });
        let Some(editor) = self.editor.upgrade() else {
            return Vec::new();
        };
        let rebuilt = self.dirty || self.base.is_none();
        if rebuilt {
            let mut p = Painter::new(size, look, self.hover, measure.clone());
            let base = self.spec.base;
            editor.update(cx, |editor, _| base(editor, &mut p));
            self.base = Some(p);
            self.dirty = false;
        }
        let mut over = Painter::new(size, look, self.hover, measure);
        let paint = self.spec.over;
        editor.update(cx, |editor, _| paint(editor, &mut over));
        self.over_hits = std::mem::take(&mut over.hits);

        if self.surface.as_ref().is_some_and(|s| s.is_device_lost()) {
            self.surface = None;
            self.renderer = None;
        }
        if self.surface.is_none() {
            let scale = window.scale_factor();
            self.surface = window
                .create_wgpu_surface(
                    (size.0 * scale).max(8.0) as u32,
                    (size.1 * scale).max(8.0) as u32,
                    wgpu::TextureFormat::Bgra8UnormSrgb,
                )
                .filter(|s| !s.is_device_lost());
            self.dirty = true;
            let me = cx.entity().downgrade();
            window.on_next_frame(move |_, cx| {
                let _ = me.update(cx, |_, cx| cx.notify());
            });
        } else if let Some(surface) = self.surface.clone() {
            let fresh = self.renderer.is_none();
            let renderer = self
                .renderer
                .get_or_insert_with(|| ShapeRenderer::new(surface.device(), surface.format()));
            match (surface.is_resize_pending(), surface.back_view_with_size()) {
                (false, Some((view, _))) => {
                    let base = self.base.as_ref().map(|b| b.shapes.as_slice());
                    renderer.render(
                        surface.device(),
                        surface.queue(),
                        &view,
                        size,
                        window.scale_factor(),
                        look.bg,
                        base.filter(|_| rebuilt || fresh),
                        &over.shapes,
                    );
                    drop(view);
                    surface.swap_buffers();
                }
                _ => {
                    self.dirty = true;
                    let me = cx.entity().downgrade();
                    window.on_next_frame(move |_, cx| {
                        let _ = me.update(cx, |_, cx| cx.notify());
                    });
                }
            }
        }
        let covered = |l: &&Label| {
            over.covers.iter().any(|c| {
                l.at.0 > c[0] - 14.0
                    && l.at.0 < c[0] + c[2]
                    && l.at.1 > c[1]
                    && l.at.1 < c[1] + c[3]
            })
        };
        let mut labels: Vec<Label> = self
            .base
            .iter()
            .flat_map(|b| &b.labels)
            .filter(|l| !covered(l))
            .cloned()
            .collect();
        labels.append(&mut over.labels);
        labels
    }
}

fn text_run(font: &Font, len: usize, color: Rgba4, bold: bool) -> TextRun {
    let mut font = font.clone();
    if bold {
        font.weight = FontWeight::BOLD;
    }
    TextRun {
        len,
        font,
        color: to_hsla(color).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
        letter_spacing: None,
    }
}

fn paint_labels(labels: &[Label], origin: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let font = window.text_style().font();
    let text = window.text_system().clone();
    for label in labels {
        let shape = |t: SharedString| {
            let run = text_run(&font, t.len(), label.color, label.bold);
            text.shape_line(t, px(label.size), &[run], None)
        };
        let mut line = shape(label.text.clone());
        if let Some(max) = label.max.filter(|m| f32::from(line.width) > *m) {
            let cut = line.index_for_x(px(max - label.size * 0.8)).unwrap_or(0);
            let head = label.text.get(..cut).unwrap_or("").trim_end();
            line = shape(format!("{head}\u{2026}").into());
        }
        let width = f32::from(line.width);
        let x = match label.align {
            Align::Left => label.at.0,
            Align::Center => label.at.0 - width * 0.5,
            Align::Right => label.at.0 - width,
        };
        let height = label.size * 1.35;
        let clip = Bounds::from_corners(
            origin + point(px(label.clip[0]), px(label.clip[1])),
            origin + point(px(label.clip[2]), px(label.clip[3])),
        );
        window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
            let at = origin + point(px(x), px(label.at.1 - height * 0.5));
            let _ = line.paint(at, px(height), window, cx);
        });
    }
}

impl<E: 'static, D: Clone + 'static> Render for Canvas2d<E, D> {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let me = cx.entity();
        let layer = {
            let (pre, paint) = (me.clone(), me.clone());
            canvas(
                move |bounds, window, cx| {
                    let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
                    (
                        hitbox,
                        pre.update(cx, |this, cx| this.draw(bounds, window, cx)),
                    )
                },
                move |bounds, (hitbox, labels), window, cx| {
                    paint_labels(&labels, bounds.origin, window, cx);
                    let this = paint.read(cx);
                    let cursor = this
                        .mouse
                        .and_then(|p| this.find(p))
                        .map_or(CursorStyle::Arrow, |h| h.cursor);
                    window.set_cursor_style(cursor, &hitbox);
                    let moves = paint.clone();
                    window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble {
                            let inside = hitbox.is_hovered(window);
                            moves.update(cx, |this, cx| {
                                if inside || this.press.is_some() || this.hover.is_some() {
                                    this.moved(e, inside, window, cx)
                                }
                            });
                        }
                    });
                    let ups = paint.clone();
                    window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble {
                            ups.update(cx, |this, cx| this.up(e, window, cx));
                        }
                    });
                },
            )
            .absolute()
            .inset_0()
            .size_full()
        };
        let tip = self
            .mouse
            .filter(|_| self.press.is_none())
            .and_then(|p| self.find(p).and_then(|h| h.tip.clone()).map(|t| (p, t)));
        let menu = self.spec.menu.map(|menu| {
            let me = me.downgrade();
            move |popup: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>| {
                let Some(this) = me.upgrade() else {
                    return popup;
                };
                let (key, pointer) = this.read(cx).menu_at;
                let Some(editor) = this.read(cx).editor.upgrade() else {
                    return popup;
                };
                editor.update(cx, |editor, cx| {
                    menu(editor, key, pointer, popup, window, cx)
                })
            }
        });
        let drop = self.spec.drop;
        let theme = cx.theme().clone();
        div()
            .id(self.spec.id)
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(theme.background)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::down))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, e: &MouseDownEvent, _, _| {
                    let at = this.local(e.position);
                    let pointer = Pointer {
                        at,
                        start: at,
                        mods: e.modifiers,
                        ..Pointer::default()
                    };
                    this.menu_at = (this.key_at(at), pointer);
                }),
            )
            .on_scroll_wheel(cx.listener(Self::wheel))
            .when_some(drop, |el, drop| {
                el.on_drag_move(cx.listener(move |this, e: &DragMoveEvent<D>, window, cx| {
                    let at = this.local(e.event.position);
                    let inside = e.bounds.contains(&e.event.position);
                    if !inside && this.mouse.is_none() {
                        return;
                    }
                    // Leaving is told once, with a place outside.
                    let dragged = e.drag(cx).clone();
                    this.mouse = inside.then_some(at);
                    this.dirty = true;
                    let _ = this.editor.update(cx, |editor, cx| {
                        drop(editor, &dragged, at, false, window, cx)
                    });
                    cx.notify();
                }))
                .on_drop(cx.listener(move |this, dragged: &D, window, cx| {
                    let at = this.local(window.mouse_position());
                    this.dirty = true;
                    let _ = this
                        .editor
                        .update(cx, |editor, cx| drop(editor, dragged, at, true, window, cx));
                }))
            })
            .children(
                self.surface
                    .clone()
                    .map(|s| wgpu_surface(s).absolute().inset_0().size_full()),
            )
            .child(layer)
            .when_some(menu, |el, menu| {
                el.child(ContextMenu::new("canvas-menu").menu(menu))
            })
            .when_some(tip, |el, (at, tip)| {
                el.child(
                    deferred(
                        anchored()
                            .position(self.bounds.origin + point(px(at.0 + 12.0), px(at.1 + 18.0)))
                            .snap_to_window_with_margin(px(6.0))
                            .child(
                                div()
                                    .px_2()
                                    .py_1()
                                    .rounded(px(5.0))
                                    .bg(theme.popover)
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_xs()
                                    .text_color(theme.popover_foreground)
                                    .child(tip),
                            ),
                    )
                    .with_priority(2),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui::*` brings its own `test`.
    use core::prelude::v1::test;

    #[test]
    fn the_shader_is_valid_wgsl() {
        let module = naga::front::wgsl::parse_str(SHADER).expect("parses");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .expect("validates");
    }

    #[test]
    fn hits_respect_order_and_clip() {
        let mut p = Painter::headless(200.0, 100.0);
        p.hit(
            HitKey::new("row", 1, 0),
            0.0,
            0.0,
            200.0,
            100.0,
            CursorStyle::Arrow,
        );
        p.clipped(50.0, 0.0, 150.0, 100.0, |p| {
            p.hit(
                HitKey::new("key", 2, 0),
                40.0,
                10.0,
                30.0,
                10.0,
                CursorStyle::PointingHand,
            );
        });
        assert_eq!(p.at((60.0, 15.0)).map(|k| k.kind), Some("key"));
        assert_eq!(p.at((45.0, 15.0)).map(|k| k.kind), Some("row"));
        assert_eq!(p.at((60.0, 50.0)).map(|k| k.kind), Some("row"));
    }
}
