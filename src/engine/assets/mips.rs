//! Filling in a texture's missing mip levels.
//!
//! The real game loads every texture with `D3DXCreateTextureFromFileInMemoryEx`
//! and `MipLevels = D3DX_DEFAULT` (gpggal.dll), so D3DX builds whatever part
//! of the chain the file lacks. Hundreds of FA's own textures ship without
//! one (unit normal maps, decals, effects, the map's strata masks), and
//! without mips a texture drawn small shimmers.
//!
//! Each new level is a 2x2 box filter of the one above, kept in `f32` from
//! the last stored level down (so rounding doesn't build up), in linear
//! light for sRGB textures (else in the stored values, as D3DX does). BC
//! textures are decoded, filtered and compressed again.

use super::dds::{Format, Texture};

/// Levels in a full chain, as [`super::dds::read`] keeps them: down to 1x1,
/// or for BC to the last level at least one block (4x4) in both dimensions.
pub fn full_chain(format: Format, width: u32, height: u32) -> usize {
    let below = |l: u32| ((width >> l).max(1), (height >> l).max(1));
    1 + (1..32).take_while(|&l| width.max(height) >> l > 0 && (!format.is_compressed() || { let (w, h) = below(l); w >= 4 && h >= 4 })).count()
}

/// Adds the levels `t` lacks below its last one. Returns how many it added.
pub fn complete(t: &mut Texture, srgb: bool) -> usize {
    let (have, want) = (t.levels.len(), full_chain(t.format, t.width, t.height));
    if have == 0 || have >= want {
        return 0;
    }
    let last = have as u32 - 1;
    let (mut w, mut h) = ((t.width >> last).max(1), (t.height >> last).max(1));
    let to_linear = srgb_to_linear();
    // Channels 0..3 are colour in both RGBA and BGRA; 3 is alpha.
    let mut px: Vec<[f32; 4]> = decode(t.format, &t.levels[have - 1], w, h)
        .chunks_exact(4)
        .map(|p| {
            let c = |v: u8| if srgb { to_linear[v as usize] } else { v as f32 / 255.0 };
            [c(p[0]), c(p[1]), c(p[2]), p[3] as f32 / 255.0]
        })
        .collect();
    for _ in have..want {
        let (nw, nh) = ((w >> 1).max(1), (h >> 1).max(1));
        px = halve(&px, w, h, nw, nh);
        (w, h) = (nw, nh);
        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let c = |v: f32| if srgb { q(linear_to_srgb(v)) } else { q(v) };
        let bytes: Vec<u8> = px.iter().flat_map(|p| [c(p[0]), c(p[1]), c(p[2]), q(p[3])]).collect();
        t.levels.push(encode(t.format, &bytes, w, h));
    }
    want - have
}

/// One level down: each texel the mean of the (up to) 2x2 above it.
fn halve(src: &[[f32; 4]], w: u32, h: u32, nw: u32, nh: u32) -> Vec<[f32; 4]> {
    let (w, h) = (w as usize, h as usize);
    let mut out = Vec::with_capacity((nw * nh) as usize);
    for y in 0..nh as usize {
        let ys = [(2 * y).min(h - 1), (2 * y + 1).min(h - 1)];
        for x in 0..nw as usize {
            let xs = [(2 * x).min(w - 1), (2 * x + 1).min(w - 1)];
            let mut sum = [0.0f32; 4];
            for &sy in &ys {
                for &sx in &xs {
                    let p = src[sy * w + sx];
                    for c in 0..4 {
                        sum[c] += p[c];
                    }
                }
            }
            out.push(sum.map(|v| v * 0.25));
        }
    }
    out
}

fn texpresso_format(f: Format) -> Option<texpresso::Format> {
    match f {
        Format::Bc1 => Some(texpresso::Format::Bc1),
        Format::Bc2 => Some(texpresso::Format::Bc2),
        Format::Bc3 => Some(texpresso::Format::Bc3),
        Format::Bc7 | Format::Rgba8 | Format::Bgra8 => None,
    }
}

fn decode(f: Format, level: &[u8], w: u32, h: u32) -> Vec<u8> {
    super::dds::decode_level(f, level, w, h)
}

fn encode(f: Format, rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    if f == Format::Bc7 {
        return encode_bc7(rgba, w, h);
    }
    match texpresso_format(f) {
        Some(tf) => {
            let mut out = vec![0u8; tf.compressed_size(w as usize, h as usize)];
            let params = texpresso::Params { algorithm: texpresso::Algorithm::ClusterFit, ..Default::default() };
            tf.compress(rgba, w as usize, h as usize, params, &mut out);
            out
        }
        None => rgba.to_vec(),
    }
}

/// BC7's 4-bit index weights (of 64).
const BC7_WEIGHTS: [u32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

/// `rgba` (`w` x `h`) as BC7, every block in mode 6 (one subset, RGBA
/// endpoints of 7 bits and a p-bit, 4-bit indices): only generated mip
/// levels are encoded, the small ones, where a bounding-box fit is plenty.
/// Texels past the edge of a level smaller than a block repeat the last.
pub fn encode_bc7(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut out = Vec::with_capacity(w.div_ceil(4) * h.div_ceil(4) * 16);
    for by in (0..h).step_by(4) {
        for bx in (0..w).step_by(4) {
            let px: [[u8; 4]; 16] = std::array::from_fn(|i| {
                let (x, y) = ((bx + i % 4).min(w - 1), (by + i / 4).min(h - 1));
                let at = (y * w + x) * 4;
                [rgba[at], rgba[at + 1], rgba[at + 2], rgba[at + 3]]
            });
            out.extend_from_slice(&bc7_mode6_block(&px));
        }
    }
    out
}

fn bc7_mode6_block(px: &[[u8; 4]; 16]) -> [u8; 16] {
    let lo: [u8; 4] = std::array::from_fn(|c| px.iter().map(|p| p[c]).min().unwrap_or(0));
    let hi: [u8; 4] = std::array::from_fn(|c| px.iter().map(|p| p[c]).max().unwrap_or(0));
    // Each endpoint: 7 bits a channel and one p-bit shared by all four
    // (the 8-bit value is `q << 1 | p`); the p-bit closest overall.
    let quantise = |e: [u8; 4]| -> ([u32; 4], u32) {
        (0..2u32)
            .map(|p| {
                let q: [u32; 4] = std::array::from_fn(|c| u32::from(e[c]).saturating_sub(p).div_ceil(2).min(127));
                let err: u32 = (0..4).map(|c| u32::from(e[c]).abs_diff(q[c] << 1 | p)).sum();
                (err, q, p)
            })
            .min_by_key(|&(err, _, _)| err)
            .map(|(_, q, p)| (q, p))
            .unwrap_or_default()
    };
    let colour = |(q, p): ([u32; 4], u32)| q.map(|v| v << 1 | p);
    // Endpoints at opposite corners of the bounding box: of its four
    // diagonals (green, blue, alpha each with or against red, and only
    // where a channel varies), the one that fits best.
    let (mut e0, mut e1, mut idx, _) = (0..8u32)
        .filter(|&flip| (1..4).all(|c| flip & (1 << (c - 1)) == 0 || lo[c] != hi[c]))
        .map(|flip| {
            let pick = |a: bool| -> [u8; 4] { std::array::from_fn(|c| if (c > 0 && flip & (1 << (c - 1)) != 0) == a { hi[c] } else { lo[c] }) };
            let (e0, e1) = (quantise(pick(false)), quantise(pick(true)));
            let (c0, c1) = (colour(e0), colour(e1));
            let mut err = 0;
            let idx: [u32; 16] = std::array::from_fn(|i| {
                let (k, e) = (0..16u32)
                    .map(|k| {
                        let wt = BC7_WEIGHTS[k as usize];
                        (k, (0..4).map(|c| ((64 - wt) * c0[c] + wt * c1[c] + 32) >> 6).zip(px[i]).map(|(v, p)| v.abs_diff(u32::from(p)).pow(2)).sum::<u32>())
                    })
                    .min_by_key(|&(_, e)| e)
                    .unwrap_or((0, 0));
                err += e;
                k
            });
            (e0, e1, idx, err)
        })
        .min_by_key(|&(.., err)| err)
        .unwrap_or_default();
    // The first texel's index has an implied 0 top bit: if it's set, swap
    // the endpoints and mirror the indices (the weights are symmetric).
    if idx[0] >= 8 {
        std::mem::swap(&mut e0, &mut e1);
        idx = idx.map(|i| 15 - i);
    }
    let mut bits: u128 = 1 << 6;
    let mut at = 7;
    let mut put = |v: u32, n: u32| {
        bits |= u128::from(v) << at;
        at += n;
    };
    for c in 0..4 {
        put(e0.0[c], 7);
        put(e1.0[c], 7);
    }
    put(e0.1, 1);
    put(e1.1, 1);
    for (i, &v) in idx.iter().enumerate() {
        put(v, if i == 0 { 3 } else { 4 });
    }
    bits.to_le_bytes()
}

fn srgb_to_linear() -> &'static [f32; 256] {
    static LUT: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        std::array::from_fn(|i| {
            let v = i as f32 / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        })
    })
}

fn linear_to_srgb(v: f32) -> f32 {
    if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_chain_stops_at_one_texel_or_one_block() {
        assert_eq!(full_chain(Format::Rgba8, 256, 256), 9);
        assert_eq!(full_chain(Format::Rgba8, 256, 64), 9);
        assert_eq!(full_chain(Format::Rgba8, 1, 1), 1);
        assert_eq!(full_chain(Format::Bc1, 256, 256), 7);
        assert_eq!(full_chain(Format::Bc3, 256, 512), 7);
        assert_eq!(full_chain(Format::Bc3, 4, 4), 1);
        // BC7 as the other BC formats: to 4x4, as BC7 writers stop.
        assert_eq!(full_chain(Format::Bc7, 1024, 1024), 9);
        assert_eq!(full_chain(Format::Bc7, 2048, 2048), 10);
    }

    /// The BC7 encoder (generated levels) decodes back close to its input,
    /// for blocks a line through colour space fits: flat, a gradient with
    /// opposed channels, a level under a block (two colours).
    #[test]
    fn bc7_encodes_close_to_its_input() {
        // Red up and green down along the diagonal (opposed channels: not
        // the bounding box's main diagonal), alpha a step lower in the
        // bottom half.
        let gradient: Vec<u8> = (0..64u32).flat_map(|i| { let d = (i % 8 + i / 8) * 18; [d as u8, 255 - d as u8, 40, if i < 32 { 255 } else { 128 }] }).collect();
        for (w, h, rgba) in [(4, 4, [90u8, 30, 200, 255].repeat(16)), (8, 8, gradient), (2, 2, vec![10, 250, 10, 0, 250, 10, 10, 255, 250, 10, 10, 255, 10, 250, 10, 0])] {
            let bc = encode_bc7(&rgba, w, h);
            assert_eq!(bc.len(), Format::Bc7.level_size(w, h));
            let back = super::super::dds::decode_level(Format::Bc7, &bc, w, h);
            let worst = rgba.iter().zip(&back).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(worst <= 12, "{w}x{h}: off by {worst}\n{rgba:?}\n{back:?}");
        }
        // A flat block is exact up to the 7-bit + p-bit endpoints.
        let flat = super::super::dds::decode_level(Format::Bc7, &encode_bc7(&[90, 30, 200, 255].repeat(16), 4, 4), 4, 4);
        assert!(flat.chunks_exact(4).all(|p| p.iter().zip([90u8, 30, 200, 255]).all(|(a, b)| a.abs_diff(b) <= 1)), "{flat:?}");
    }

    #[test]
    fn rgba_chain_is_box_filtered_to_one_texel() {
        // 2x2: black, white, black, white (alpha 255, 0, 255, 0).
        let level = [0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 0, 255, 255, 255, 255, 0].to_vec();
        let mut t = Texture { width: 2, height: 2, format: Format::Rgba8, levels: vec![level] };
        assert_eq!(complete(&mut t, false), 1);
        assert_eq!(t.levels[1], vec![128, 128, 128, 128]);
        // In linear light, half white is brighter than value 128.
        let mut t = Texture { levels: vec![t.levels[0].clone()], ..t };
        complete(&mut t, true);
        assert_eq!(t.levels[1], vec![188, 188, 188, 128]);
    }

    #[test]
    fn complete_chains_are_left_alone_and_partial_ones_extended() {
        let mut t = Texture { width: 2, height: 1, format: Format::Rgba8, levels: vec![vec![0; 8], vec![0; 4]] };
        assert_eq!(complete(&mut t, false), 0);
        let mut t = Texture { width: 4, height: 4, format: Format::Rgba8, levels: vec![vec![200; 64], vec![100; 16]] };
        assert_eq!(complete(&mut t, false), 1);
        assert_eq!(t.levels[2], vec![100; 4]);
    }

    #[test]
    fn bc_levels_are_recompressed_at_the_right_size() {
        let mut t = Texture { width: 16, height: 8, format: Format::Bc3, levels: vec![vec![0; Format::Bc3.level_size(16, 8)]] };
        assert_eq!(complete(&mut t, false), 1);
        assert_eq!(t.levels[1].len(), Format::Bc3.level_size(8, 4));
        // BC7: decoded, filtered and encoded as BC7 again, down to 4x4.
        let top = encode_bc7(&[200u8, 100, 50, 255].repeat(16 * 8), 16, 8);
        let mut t = Texture { width: 16, height: 8, format: Format::Bc7, levels: vec![top] };
        assert_eq!(complete(&mut t, false), 1);
        assert_eq!(t.levels[1].len(), Format::Bc7.level_size(8, 4));
        let px = super::super::dds::decode_level(Format::Bc7, &t.levels[1], 8, 4);
        assert!(px.chunks_exact(4).all(|p| p.iter().zip([200u8, 100, 50, 255]).all(|(a, b)| a.abs_diff(b) <= 1)), "{px:?}");
    }
}
