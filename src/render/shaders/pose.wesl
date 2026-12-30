// Bone posing on the GPU (`render/frame_compute.rs`, after the mesh
// passes): one invocation per entry of the mesh order whose mesh some list
// shows and which has pose ops evaluates them into the entity's run of the
// bone palette, one skinning matrix (three rows) per bone.
//
// The twin of `render_pose::evaluate` over `render_pose::interpolate`d ops
// (which effects still use, on the CPU, for the bones they sit on): each
// bone starts at rest, clips replace the poses of the bones they name,
// then rotators, aims and sliders compose on top in op order, a placed
// bone ignores its parent, and bones compose parents first; the skinning
// matrix is the posed world times the inverse rest world, a hidden bone's
// shrunk onto the bone. `gpu_poses_match_the_cpu_evaluator` holds the two
// together.
//
// An op record holds both ticks' values (`render_pose::OpRecord`; the tick
// job pairs them), blended here by the frame's fraction; `a.x` is the kind
// with the bone above it:
//   CLIP       a = (kind | looping << 8, clip, time before, time now),
//              b.x = duration
//   ROTATE     a.yzw = axis, b.xy = radians before and now
//   TRANSLATE  a.yzw = offset before, b.xyz = now
//   HIDE
//   PLACE      a.yzw = position before, b.xyz = now; the record after it:
//              a = rotation before, b = now
import package::table::{Row, Frame, CullView, Family, OpRecord, VIEWS, MESH_LISTS, LEVELS, ALIVE, LAUNCHED, NONE};

@group(0) @binding(0) var<uniform> frame: Frame;
@group(0) @binding(1) var<uniform> views: array<CullView, VIEWS>;

@group(1) @binding(0) var<storage, read> rows: array<Row>;
@group(1) @binding(1) var<storage, read> mesh_order: array<u32>;
@group(1) @binding(2) var<storage, read> ops: array<OpRecord>;
@group(1) @binding(3) var<storage, read> families: array<Family>;
@group(1) @binding(4) var<storage, read> family_ticks: array<vec4<u32>>;
// Skeletons, clips and clip bindings (`models::PoseStore`):
// - a skeleton at s: [s].x = bones; bone b at s + 1 + 5b: (rest position,
//   parent), rest rotation, the inverse rest world's three rows;
// - a clip at c: [c].xy = frames, bones; its frame times packed four to a
//   word from c + 1; then per frame and clip bone: position, rotation;
// - a binding at b: per skeleton bone, its clip bone (NONE: not in the
//   clip), packed four to a word.
@group(1) @binding(5) var<storage, read> pose_data: array<vec4<f32>>;
// [0] = clips, [1] = the binding table's size (a power of two); each
// clip's place in the data (NONE: not loaded); then the table, open
// addressed: (family, clip, binding) (family NONE: empty).
@group(1) @binding(6) var<storage, read> pose_index: array<u32>;
// The mesh lists' bits (`mesh_compute.wesl`); the last list is the entries
// some list shows.
@group(1) @binding(7) var<storage, read> mesh_bits: array<u32>;

struct Bone {
    r0: vec4<f32>,
    r1: vec4<f32>,
    r2: vec4<f32>,
};
@group(2) @binding(0) var<storage, read_write> palette: array<Bone>;

const CLIP: u32 = 1u;
const ROTATE: u32 = 2u;
const TRANSLATE: u32 = 3u;
const HIDE: u32 = 4u;
const PLACE: u32 = 5u;

const PI: f32 = 3.14159265358979323846;
const TAU: f32 = 6.28318530717958647692;
// `render_pose::HIDDEN_SCALE`.
const HIDDEN_SCALE: f32 = 1e-6;

fn rem_euclid(x: f32, d: f32) -> f32 {
    let r = x - d * trunc(x / d);
    return select(r, r + d, r < 0.0);
}

// glam's `Quat::slerp`.
fn slerp(a: vec4<f32>, b_in: vec4<f32>, t: f32) -> vec4<f32> {
    var b = b_in;
    var d = dot(a, b);
    if (d < 0.0) {
        b = -b;
        d = -d;
    }
    if (d > 1.0 - 1.1920929e-7) {
        return normalize(a + (b - a) * t);
    }
    let theta = acos(d);
    return (a * sin(theta * (1.0 - t)) + b * sin(theta * t)) / sin(theta);
}

// Quaternions are (x, y, z, w).
fn quat_mul(a: vec4<f32>, b: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(a.w * b.xyz + b.w * a.xyz + cross(a.xyz, b.xyz), a.w * b.w - dot(a.xyz, b.xyz));
}

fn quat_rotate(q: vec4<f32>, v: vec3<f32>) -> vec3<f32> {
    let t = 2.0 * cross(q.xyz, v);
    return v + q.w * t + cross(q.xyz, t);
}

// A rigid transform's three rows.
fn bone_from(q: vec4<f32>, t: vec3<f32>) -> Bone {
    let x2 = q.x + q.x;
    let y2 = q.y + q.y;
    let z2 = q.z + q.z;
    var o: Bone;
    o.r0 = vec4<f32>(1.0 - (q.y * y2 + q.z * z2), q.x * y2 - q.w * z2, q.x * z2 + q.w * y2, t.x);
    o.r1 = vec4<f32>(q.x * y2 + q.w * z2, 1.0 - (q.x * x2 + q.z * z2), q.y * z2 - q.w * x2, t.y);
    o.r2 = vec4<f32>(q.x * z2 - q.w * y2, q.y * z2 + q.w * x2, 1.0 - (q.x * x2 + q.y * y2), t.z);
    return o;
}

fn row_mul(r: vec4<f32>, b: Bone) -> vec4<f32> {
    return r.x * b.r0 + r.y * b.r1 + r.z * b.r2 + vec4<f32>(0.0, 0.0, 0.0, r.w);
}

fn bone_mul(a: Bone, b: Bone) -> Bone {
    var o: Bone;
    o.r0 = row_mul(a.r0, b);
    o.r1 = row_mul(a.r1, b);
    o.r2 = row_mul(a.r2, b);
    return o;
}

// Clip `c`'s place in the data (NONE: not loaded).
fn clip_at(c: u32) -> u32 {
    if (c >= pose_index[0]) {
        return NONE;
    }
    return pose_index[2u + c];
}

// The binding of family `family`'s skeleton to clip `c` (NONE: not bound).
fn binding_at(family: u32, c: u32) -> u32 {
    let size = pose_index[1];
    let table = 2u + pose_index[0];
    var h = ((family * 0x9E3779B1u) ^ (c * 0x85EBCA6Bu)) & (size - 1u);
    for (var i = 0u; i < size; i++) {
        let e = table + h * 3u;
        let f = pose_index[e];
        if (f == NONE) {
            return NONE;
        }
        if (f == family && pose_index[e + 1u] == c) {
            return pose_index[e + 2u];
        }
        h = (h + 1u) & (size - 1u);
    }
    return NONE;
}

fn clip_time(c: u32, i: u32) -> f32 {
    return pose_data[c + 1u + (i >> 2u)][i & 3u];
}

struct Sample {
    position: vec3<f32>,
    rotation: vec4<f32>,
};

// The two frames of the clip at `c` around `time`: their places in the data
// and the blend between them.
struct Frames {
    prev: u32,
    next: u32,
    w: f32,
};

fn frames_at(c: u32, time: f32) -> Frames {
    let head = bitcast<vec4<u32>>(pose_data[c]);
    let frames = head.x;
    let bones = head.y;
    // The first frame after `time`.
    var lo = 0u;
    var hi = frames;
    for (var i = 0u; i < 32u && lo < hi; i++) {
        let mid = (lo + hi) / 2u;
        if (clip_time(c, mid) <= time) {
            lo = mid + 1u;
        } else {
            hi = mid;
        }
    }
    let next = min(lo, frames - 1u);
    let prev = max(next, 1u) - 1u;
    let t0 = clip_time(c, prev);
    let t1 = clip_time(c, next);
    var o: Frames;
    o.w = 0.0;
    if (t1 > t0) {
        o.w = clamp((time - t0) / (t1 - t0), 0.0, 1.0);
    }
    let poses = c + 1u + (frames + 3u) / 4u;
    o.prev = poses + prev * bones * 2u;
    o.next = poses + next * bones * 2u;
    return o;
}

// Clip bone `k`'s pose between the clip's two frames (`render_pose::sample`).
fn sample(at: Frames, k: u32) -> Sample {
    let a = at.prev + k * 2u;
    let b = at.next + k * 2u;
    var o: Sample;
    o.position = mix(pose_data[a].xyz, pose_data[b].xyz, at.w);
    o.rotation = slerp(pose_data[a + 1u], pose_data[b + 1u], at.w);
    return o;
}

@compute @workgroup_size(64) fn cs_pose(@builtin(global_invocation_id) id: vec3<u32>) {
    let entry = id.x;
    if (entry >= frame.meshes.x) {
        return;
    }
    let shown = frame.meshes.z * MESH_LISTS * LEVELS * frame.meshes.y + (entry >> 5u);
    if ((mesh_bits[shown] & (1u << (entry & 31u))) == 0u) {
        return;
    }
    let slot = mesh_order[entry];
    let row = rows[slot];
    let block = row.extra.z;
    if ((row.flags & ALIVE) == 0u || (row.flags & LAUNCHED) != 0u || block == NONE || row.mesh >= frame.tables.x) {
        return;
    }
    let fam = families[row.mesh];
    let n = fam.info.z;
    let skeleton = fam.info.y;
    let first = family_ticks[row.mesh].z;
    if (n == 0u || skeleton == NONE || first == NONE) {
        return;
    }
    // (Never past the ops' buffer, whatever the header says: a garbled
    // count would loop for seconds.)
    let records = arrayLength(&ops);
    if (block >= records) {
        return;
    }
    let header = ops[block];
    let count = min(header.a.x, records - block - 1u);
    let base = first + header.a.y * n;
    let alpha = frame.blend.x;
    // Every bone's local pose, kept in its run of the palette until its world
    // replaces it: r0 = rotation, r1.xyz = position, r1.w = 1 once placed.
    for (var b = 0u; b < n; b++) {
        let rest = pose_data[skeleton + 1u + b * 5u];
        palette[base + b].r0 = pose_data[skeleton + 2u + b * 5u];
        palette[base + b].r1 = vec4<f32>(rest.xyz, 0.0);
    }
    // Clips set the base pose first, whatever order the ops came in.
    var hides = false;
    for (var k = 0u; k < count; k++) {
        let op = ops[block + 1u + k];
        let kind = op.a.x & 0xffu;
        if (kind == PLACE) {
            k++;
            continue;
        }
        hides = hides || kind == HIDE;
        if (kind != CLIP) {
            continue;
        }
        let c = clip_at(op.a.y);
        if (c == NONE || bitcast<vec4<u32>>(pose_data[c]).x == 0u) {
            continue;
        }
        let binding = binding_at(row.mesh, op.a.y);
        if (binding == NONE) {
            continue;
        }
        let t0 = bitcast<f32>(op.a.z);
        var t1 = bitcast<f32>(op.a.w);
        let duration = bitcast<f32>(op.b.x);
        var time = 0.0;
        if (((op.a.x >> 8u) & 1u) != 0u && duration > 0.0) {
            // Wrapped past the end since the last tick.
            if (t1 < t0) {
                t1 += duration;
            }
            time = rem_euclid(t0 + (t1 - t0) * alpha, duration);
        } else {
            time = t0 + (t1 - t0) * alpha;
        }
        let at = frames_at(c, time);
        for (var b = 0u; b < n; b++) {
            let bound = bitcast<u32>(pose_data[binding + (b >> 2u)][b & 3u]);
            if (bound == NONE) {
                continue;
            }
            let s = sample(at, bound);
            palette[base + b].r0 = s.rotation;
            palette[base + b].r1 = vec4<f32>(s.position, 0.0);
        }
    }
    // Then the manipulators, each on its bone, in op order.
    for (var k = 0u; k < count; k++) {
        let op = ops[block + 1u + k];
        let kind = op.a.x & 0xffu;
        let b = op.a.x >> 8u;
        if (kind == PLACE) {
            k++;
            if (b < n) {
                let turn = ops[block + 1u + k];
                let p = mix(bitcast<vec3<f32>>(op.a.yzw), bitcast<vec3<f32>>(op.b.xyz), alpha);
                let r = slerp(bitcast<vec4<f32>>(turn.a), bitcast<vec4<f32>>(turn.b), alpha);
                palette[base + b].r0 = normalize(r);
                palette[base + b].r1 = vec4<f32>(p, 1.0);
            }
        } else if ((kind == ROTATE || kind == TRANSLATE) && b < n) {
            let rot = palette[base + b].r0;
            let at = palette[base + b].r1;
            if (at.w != 0.0) {
                continue;
            }
            if (kind == ROTATE) {
                // The shortest turn between the two ticks' angles.
                let a0 = bitcast<f32>(op.b.x);
                let a1 = bitcast<f32>(op.b.y);
                let angle = a0 + (rem_euclid(a1 - a0 + PI, TAU) - PI) * alpha;
                let axis = bitcast<vec3<f32>>(op.a.yzw);
                palette[base + b].r0 = normalize(quat_mul(rot, vec4<f32>(axis * sin(angle * 0.5), cos(angle * 0.5))));
            } else {
                // Along the bone's own axes.
                palette[base + b].r1 = vec4<f32>(at.xyz + quat_rotate(rot, mix(bitcast<vec3<f32>>(op.a.yzw), bitcast<vec3<f32>>(op.b.xyz), alpha)), 0.0);
            }
        }
    }
    // Their worlds, parents first.
    for (var b = 0u; b < n; b++) {
        let at = palette[base + b].r1;
        var world = bone_from(palette[base + b].r0, at.xyz);
        let parent = bitcast<u32>(pose_data[skeleton + 1u + b * 5u].w);
        if (at.w == 0.0 && parent < b) {
            world = bone_mul(palette[base + parent], world);
        }
        palette[base + b] = world;
    }
    // Hidden bones, once every child has read its parent's world: shrunk
    // onto the bone, which keeps its place and facing.
    if (hides) {
        for (var k = 0u; k < count; k++) {
            let op = ops[block + 1u + k];
            let kind = op.a.x & 0xffu;
            let b = op.a.x >> 8u;
            if (kind == PLACE) {
                k++;
            } else if (kind == HIDE && b < n) {
                let world = palette[base + b];
                palette[base + b].r0 = vec4<f32>(world.r0.xyz * HIDDEN_SCALE, world.r0.w);
                palette[base + b].r1 = vec4<f32>(world.r1.xyz * HIDDEN_SCALE, world.r1.w);
                palette[base + b].r2 = vec4<f32>(world.r2.xyz * HIDDEN_SCALE, world.r2.w);
            }
        }
    }
    // The skinning matrices.
    for (var b = 0u; b < n; b++) {
        var inverse: Bone;
        inverse.r0 = pose_data[skeleton + 3u + b * 5u];
        inverse.r1 = pose_data[skeleton + 4u + b * 5u];
        inverse.r2 = pose_data[skeleton + 5u + b * 5u];
        palette[base + b] = bone_mul(palette[base + b], inverse);
    }
}
