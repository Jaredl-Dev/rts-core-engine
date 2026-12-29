// The range overlays' outline rule (`render/ranges.rs`), shared by the world
// views' pass (`ranges.wesl`) and the minimap's (`minimap.wesl`): a ground
// point is on a group's line when it is inside one of its rings' radius but
// not inside any ring's radius less its line (so overlapping rings show one
// outline), or on a minimum range's line. The rings tested are the ones the
// point's grid cell lists (`ranges_grid`, binned by `ranges_bin`). Bindings
// 2 to 5 of group 0, wherever this is imported.
import package::ranges_grid::{Ring, Grid, OVERFLOW, cell_word};

// A group of rings in one colour: rgb, a = glow; x = its grid.
struct Group {
    color: vec4<f32>,
    index: vec4<u32>,
};
@group(0) @binding(2) var<storage, read> rings: array<Ring>;
@group(0) @binding(3) var<storage, read> grids: array<Grid>;
@group(0) @binding(4) var<storage, read> cells: array<u32>;
@group(0) @binding(5) var<storage, read> lists: array<u32>;

// Ring `r` at ground distance `d`, ORed into `m`: x = inside its radius,
// y = inside its radius less its line, z = on its minimum range's line.
fn test_ring(m: vec3<bool>, r: vec4<f32>, d: f32) -> vec3<bool> {
    return m | vec3<bool>(d <= r.x, d <= r.x - r.y, r.z > 0.0 && d <= r.z && d >= r.z - r.w);
}

// Is ground point `xz` on the line of group `group`?
fn on_ring_line(group: u32, xz: vec2<f32>) -> bool {
    let g = grids[group];
    let at = floor((xz - g.origin_cell.xy) / g.origin_cell.z);
    if (any(at < vec2<f32>(0.0)) || any(at >= vec2<f32>(g.dims.xy))) {
        return false;
    }
    let cell = u32(at.y) * g.dims.x + u32(at.x);
    let n = cells[cell_word(g, cell, 1u)];
    if (n == 0u) {
        return false;
    }
    // A covered cell is inside some ring less its line throughout.
    var m = vec3<bool>(false, cells[cell_word(g, cell, 0u)] != 0u, false);
    let start = cells[cell_word(g, cell, 2u)];
    // Stop at a minimum range line, or inside a ring less its line when no
    // ring has one.
    if (start == OVERFLOW) {
        for (var k = g.rings.x; k < g.rings.x + g.rings.y && !m.z && !(m.y && g.dims.w == 0u); k++) {
            m = test_ring(m, rings[k].radii, distance(xz, rings[k].center_band.xy));
        }
    } else {
        // (Never past the lists, whatever the counts say.)
        let end = min(start + min(n, g.rings.y), arrayLength(&lists));
        for (var k = start; k < end && !m.z && !(m.y && g.dims.w == 0u); k++) {
            let r = rings[lists[k]];
            m = test_ring(m, r.radii, distance(xz, r.center_band.xy));
        }
    }
    return (m.x && !m.y) || m.z;
}
