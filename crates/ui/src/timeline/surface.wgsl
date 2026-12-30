// 2D shapes for the animation canvases. Every instance is a quad shaded with a
// signed distance function; output is premultiplied, in display space.

struct Uniforms {
    viewport: vec2<f32>,
    scale: f32,
    pad: f32,
};
@group(0) @binding(0) var<uniform> u: Uniforms;

const RECT: u32 = 0u;
const DIAMOND: u32 = 1u;
const LINE: u32 = 3u;
const TRIANGLE: u32 = 4u;

struct In {
    @location(0) a: vec4<f32>,      // rect: x y w h; line: ax ay bx by; triangle: p0 p1
    @location(1) b: vec4<f32>,      // triangle: p2; line: dash, gap
    @location(2) fill: vec4<f32>,
    @location(3) stroke: vec4<f32>,
    @location(4) clip: vec4<f32>,   // x0 y0 x1 y1
    @location(5) p: vec4<f32>,      // radius, stroke or line width, kind, unused
};
struct Out {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) pos: vec2<f32>,
    @location(1) @interpolate(flat) a: vec4<f32>,
    @location(2) @interpolate(flat) b: vec4<f32>,
    @location(3) @interpolate(flat) fill: vec4<f32>,
    @location(4) @interpolate(flat) stroke: vec4<f32>,
    @location(5) @interpolate(flat) clip: vec4<f32>,
    @location(6) @interpolate(flat) p: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) i: u32, in: In) -> Out {
    var corners = array<vec2<f32>, 6>(
        vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
        vec2(0.0, 0.0), vec2(1.0, 1.0), vec2(0.0, 1.0));
    let kind = u32(in.p.z);
    var lo = in.a.xy;
    var hi = in.a.xy + in.a.zw;
    if kind == LINE {
        lo = min(in.a.xy, in.a.zw);
        hi = max(in.a.xy, in.a.zw);
    } else if kind == TRIANGLE {
        lo = min(min(in.a.xy, in.a.zw), in.b.xy);
        hi = max(max(in.a.xy, in.a.zw), in.b.xy);
    }
    let grow = vec2(in.p.y + 1.5);
    let pos = mix(lo - grow, hi + grow, corners[i]);
    var out: Out;
    out.clip_pos = vec4(pos.x / u.viewport.x * 2.0 - 1.0, 1.0 - pos.y / u.viewport.y * 2.0, 0.0, 1.0);
    out.pos = pos;
    out.a = in.a;
    out.b = in.b;
    out.fill = in.fill;
    out.stroke = in.stroke;
    out.clip = in.clip;
    out.p = in.p;
    return out;
}

fn sd_box(p: vec2<f32>, h: vec2<f32>, r: f32) -> f32 {
    let rr = min(r, min(h.x, h.y));
    let q = abs(p) - h + vec2(rr);
    return length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - rr;
}
fn sd_diamond(p: vec2<f32>, h: vec2<f32>, r: f32) -> f32 {
    return (abs(p.x) + abs(p.y) - max(min(h.x, h.y) - r * 1.4142, 0.0)) * 0.70710678 - r;
}
fn sd_segment(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> vec2<f32> {
    let ab = b - a;
    let l2 = max(dot(ab, ab), 1e-6);
    let t = clamp(dot(p - a, ab) / l2, 0.0, 1.0);
    return vec2(length(p - a - ab * t), t * sqrt(l2));
}
fn sd_triangle(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>, c: vec2<f32>) -> f32 {
    let e0 = b - a; let e1 = c - b; let e2 = a - c;
    let v0 = p - a; let v1 = p - b; let v2 = p - c;
    let q0 = v0 - e0 * clamp(dot(v0, e0) / max(dot(e0, e0), 1e-6), 0.0, 1.0);
    let q1 = v1 - e1 * clamp(dot(v1, e1) / max(dot(e1, e1), 1e-6), 0.0, 1.0);
    let q2 = v2 - e2 * clamp(dot(v2, e2) / max(dot(e2, e2), 1e-6), 0.0, 1.0);
    let s = sign(e0.x * e2.y - e0.y * e2.x);
    let d = min(min(vec2(dot(q0, q0), s * (v0.x * e0.y - v0.y * e0.x)),
                    vec2(dot(q1, q1), s * (v1.x * e1.y - v1.y * e1.x))),
                    vec2(dot(q2, q2), s * (v2.x * e2.y - v2.y * e2.x)));
    return -sqrt(d.x) * sign(d.y);
}
fn cover(d: f32) -> f32 { return clamp(0.5 - d * u.scale, 0.0, 1.0); }
fn premul(c: vec4<f32>, k: f32) -> vec4<f32> { return vec4(c.rgb, 1.0) * (c.a * k); }

@fragment
fn fs_main(in: Out) -> @location(0) vec4<f32> {
    if any(in.pos < in.clip.xy) || any(in.pos > in.clip.zw) { discard; }
    let kind = u32(in.p.z);
    if kind == LINE {
        let s = sd_segment(in.pos, in.a.xy, in.a.zw);
        var k = cover(s.x - in.p.y * 0.5);
        if in.b.x > 0.0 && fract(s.y / (in.b.x + in.b.y)) * (in.b.x + in.b.y) > in.b.x { k = 0.0; }
        return premul(in.fill, k);
    }
    if kind == TRIANGLE {
        return premul(in.fill, cover(sd_triangle(in.pos, in.a.xy, in.a.zw, in.b.xy)));
    }
    let half_size = in.a.zw * 0.5;
    let local = in.pos - in.a.xy - half_size;
    var d = sd_box(local, half_size, in.p.x);
    if kind == DIAMOND { d = sd_diamond(local, half_size, in.p.x); }
    let outer = cover(d);
    if in.p.y <= 0.0 { return premul(in.fill, outer); }
    let inner = cover(d + in.p.y);
    return premul(in.fill, inner) + premul(in.stroke, outer - inner);
}
