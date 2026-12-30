// What the minimap draws from the GPU's own data (`render/minimap_gpu.rs`),
// in the interface's pass over the terrain image: fog of war (the frame's
// vision circles, the test the world views make: `vision.wesl`), the range
// rings (the world views' outline rule: `ranges_walk.wesl`) and the main
// camera's outline. (Its units are the entity table's minimap view,
// `icons.wesl`.) Everything is in the bytes the interface blends
// (`ui.wesl`: sRGB, converted at the end when the target has no plain view).
import package::vision::{in_vision_at};
import package::ranges_walk::{on_ring_line, Group};

struct Minimap {
    // The part of the control the map covers (window pixels: left, top,
    // right, bottom): what is drawn here stays inside it.
    map: vec4<f32>,
    // The camera: xy = the pixel its focus is at, z = pixels per world
    // unit; w = the focus's world x.
    camera: vec4<f32>,
    // x = the focus's world z, y = the outline's width in pixels, z = 1
    // when results are converted to linear (`ui.wesl` `linear_target`).
    params: vec4<f32>,
    // The target's size in pixels.
    screen: vec4<f32>,
    // The vision grid (`Globals::vision`, `vision_dims`).
    vision: vec4<f32>,
    vision_dims: vec4<u32>,
    // The main view's corners on the ground, in order round it (window
    // pixels; two to a vector).
    outline: array<vec4<f32>, 2>,
};
@group(0) @binding(0) var<uniform> mm: Minimap;
// The ring group being drawn.
@group(1) @binding(0) var<uniform> grp: Group;

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}
fn result(c: vec4<f32>) -> vec4<f32> {
    if (mm.params.z > 0.0) {
        return vec4<f32>(srgb_to_linear(c.rgb), c.a);
    }
    return c;
}

fn clip_of(px: vec2<f32>) -> vec4<f32> {
    return vec4<f32>(px.x / mm.screen.x * 2.0 - 1.0, 1.0 - px.y / mm.screen.y * 2.0, 0.0, 1.0);
}

// The world point (x, z) at the centre of the pixel a fragment is in
// (`MinimapCamera::to_world`).
fn world_at(frag: vec4<f32>) -> vec2<f32> {
    return vec2<f32>(mm.camera.w, mm.params.x) + (frag.xy - mm.camera.xy) / mm.camera.z;
}

// The map's rectangle: two triangles.
@vertex fn vs_map(@builtin(vertex_index) k: u32) -> @builtin(position) vec4<f32> {
    let right = k == 1u || k == 4u || k == 5u;
    let bottom = k == 2u || k == 3u || k == 5u;
    return clip_of(vec2<f32>(select(mm.map.x, mm.map.z, right), select(mm.map.y, mm.map.w, bottom)));
}

// Fog of war: black at alpha 0.33 (84 of 255) on every pixel no vision
// circle of the side holds, a hard edge per pixel, as moho's vision pass
// leaves the minimap (`frame.fx` `VisionPS(0.33)`; FAF probe
// `probe_gfx_minimapfog`: 0.67 of the lit colour outside, a destroyer's 32
// radius exact).
@fragment fn fs_fog(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    if (in_vision_at(world_at(frag), mm.vision, mm.vision_dims)) {
        discard;
    }
    return vec4<f32>(0.0, 0.0, 0.0, 84.0 / 255.0);
}

// A group's range rings (`ren_MinimapRanges`): its line, opaque in its
// colour.
@fragment fn fs_rings(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    if (!on_ring_line(grp.index.x, world_at(frag))) {
        discard;
    }
    return result(vec4<f32>(grp.color.rgb, 1.0));
}

struct Edge {
    @builtin(position) pos: vec4<f32>,
    // The edge's two corners' pixels.
    @location(0) @interpolate(flat) a: vec2<f32>,
    @location(1) @interpolate(flat) b: vec2<f32>,
};

// Rust's `f32::round` (half away from zero).
fn rnd(x: f32) -> f32 {
    return sign(x) * floor(abs(x) + 0.5);
}

// The main camera's outline: each of the four edges a thin quad round the
// line from one corner's pixel to the next's (a pixel of room each way);
// the fragment stage picks the line's own pixels in it.
@vertex fn vs_outline(@builtin(vertex_index) i: u32) -> Edge {
    let edge = i / 6u;
    let k = i % 6u;
    let line = mm.params.y;
    let corners = array<vec2<f32>, 4>(mm.outline[0].xy, mm.outline[0].zw, mm.outline[1].xy, mm.outline[1].zw);
    var o: Edge;
    o.a = floor(corners[edge]);
    o.b = floor(corners[(edge + 1u) % 4u]);
    let d = o.b - o.a;
    let steps = max(abs(d.x), abs(d.y));
    // A step along the longer axis, and the reach across it.
    var along = vec2<f32>(1.0, 0.0);
    if (steps > 0.0) {
        along = d / steps;
    }
    let reach = 0.5 * line + 1.0;
    let across = select(vec2<f32>(reach, 0.0), vec2<f32>(0.0, reach), abs(d.x) >= abs(d.y));
    let from_b = k == 1u || k == 4u || k == 5u;
    let far = k == 2u || k == 3u || k == 5u;
    let p = select(o.a - along * reach, o.b + along * reach, from_b) + 0.5 * line + select(-across, across, far);
    o.pos = clip_of(p);
    return o;
}

// Yellow on the line's pixels: one step per pixel of the edge's longer
// axis, the other coordinate rounded, each a square `line` pixels across
// with its top left on the step (so a slanted edge is a run of whole
// pixels, a pixel wide at scale 1), those whose step is on the map.
@fragment fn fs_outline(e: Edge) -> @location(0) vec4<f32> {
    let p = floor(e.pos.xy);
    let line = mm.params.y;
    let d = e.b - e.a;
    let n = max(max(abs(d.x), abs(d.y)), 1.0);
    let wide = abs(d.x) >= abs(d.y);
    var hit = false;
    for (var j = 0.0; j < line; j += 1.0) {
        // The step whose square starts `j` pixels before this one.
        let k = select((p.y - j - e.a.y) * sign(d.y), (p.x - j - e.a.x) * sign(d.x), wide);
        if (k < 0.0 || k > n) {
            continue;
        }
        let t = k / n;
        let q = vec2<f32>(rnd(e.a.x + d.x * t), rnd(e.a.y + d.y * t));
        if (all(p >= q) && all(p < q + line) && q.x >= mm.map.x && q.y >= mm.map.y && q.x < mm.map.z && q.y < mm.map.w) {
            hit = true;
        }
    }
    if (!hit) {
        discard;
    }
    return result(vec4<f32>(1.0, 1.0, 0.0, 1.0));
}
