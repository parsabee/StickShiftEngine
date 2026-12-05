// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! Mip chains, built on the CPU at upload.
//!
//! WebGPU has no `generateMipmaps` (Metal's blit does it on the GPU), so each
//! level is a 2×2 box filter of the one above, averaged in **linear light**: an
//! sRGB texture is decoded before averaging and re-encoded after, as GPUs do
//! when they filter one, so a mip of a checkerboard is the mid grey a sampled
//! one would be, not a darker one. Alpha is always linear.

/// The number of levels in a full mip chain for a `width` × `height` image:
/// `floor(log2(max(width, height))) + 1`.
pub(crate) fn level_count(width: u32, height: u32) -> u32 {
    32 - width.max(height).max(1).leading_zeros()
}

/// Every level below the base of `rgba8` (`width` × `height`, 8-bit RGBA, rows
/// top first), largest first, each with its size. `srgb` says the colour
/// channels are sRGB-encoded.
pub(crate) fn lower_levels(
    width: u32,
    height: u32,
    rgba8: &[u8],
    srgb: bool,
) -> Vec<(u32, u32, Vec<u8>)> {
    let decode = decode_table(srgb);
    let mut level: Vec<[f32; 4]> = rgba8
        .chunks_exact(4)
        .take((width * height) as usize)
        .map(|p| {
            [
                decode[p[0] as usize],
                decode[p[1] as usize],
                decode[p[2] as usize],
                p[3] as f32 / 255.0,
            ]
        })
        .collect();
    let (mut w, mut h) = (width, height);
    let mut levels = Vec::new();
    for _ in 1..level_count(width, height) {
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let at = |x: u32, y: u32| level[(y.min(h - 1) * w + x.min(w - 1)) as usize];
        let mut next = Vec::with_capacity((nw * nh) as usize);
        for y in 0..nh {
            for x in 0..nw {
                let quad = [
                    at(2 * x, 2 * y),
                    at(2 * x + 1, 2 * y),
                    at(2 * x, 2 * y + 1),
                    at(2 * x + 1, 2 * y + 1),
                ];
                let mut sum = [0.0f32; 4];
                for texel in quad {
                    for (s, v) in sum.iter_mut().zip(texel) {
                        *s += v;
                    }
                }
                next.push(sum.map(|s| s * 0.25));
            }
        }
        let bytes = next
            .iter()
            .flat_map(|p| {
                let colour = |c: f32| if srgb { encode_srgb(c) } else { to_byte(c) };
                [colour(p[0]), colour(p[1]), colour(p[2]), to_byte(p[3])]
            })
            .collect();
        levels.push((nw, nh, bytes));
        level = next;
        (w, h) = (nw, nh);
    }
    levels
}

/// Each byte's value in linear light: sRGB-decoded, or divided by 255.
fn decode_table(srgb: bool) -> [f32; 256] {
    std::array::from_fn(|i| {
        let c = i as f32 / 255.0;
        if !srgb {
            c
        } else if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    })
}

/// A linear value sRGB-encoded to a byte.
fn encode_srgb(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let e = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    to_byte(e)
}

/// A `0..=1` value as the nearest byte.
fn to_byte(c: f32) -> u8 {
    (c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_runs_down_to_one_texel() {
        assert_eq!(level_count(1, 1), 1);
        assert_eq!(level_count(4, 4), 3);
        assert_eq!(level_count(5, 3), 3);
        assert_eq!(level_count(256, 16), 9);
        let levels = lower_levels(5, 3, &[0; 5 * 3 * 4], false);
        let sizes: Vec<_> = levels.iter().map(|(w, h, _)| (*w, *h)).collect();
        assert_eq!(sizes, vec![(2, 1), (1, 1)]);
        assert!(levels
            .iter()
            .all(|(w, h, bytes)| bytes.len() == (w * h * 4) as usize));
    }

    #[test]
    fn a_level_averages_four_texels() {
        // Linear: (0 + 100 + 200 + 255) / 4 = 138.75 -> 139.
        let rgba: Vec<u8> = [0u8, 100, 200, 255]
            .iter()
            .flat_map(|&v| [v, v, v, v])
            .collect();
        let levels = lower_levels(2, 2, &rgba, false);
        assert_eq!(levels, vec![(1, 1, vec![139, 139, 139, 139])]);
    }

    #[test]
    fn srgb_averages_in_linear_light() {
        // Black and white average to linear 0.5, which sRGB stores as 188, not
        // the 128 a byte average would give. Alpha averages as stored.
        let rgba = [
            0, 0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 0, 255, 255, 255, 255,
        ];
        let levels = lower_levels(2, 2, &rgba, true);
        assert_eq!(levels, vec![(1, 1, vec![188, 188, 188, 128])]);
    }

    #[test]
    fn decoding_and_encoding_round_trip() {
        let table = decode_table(true);
        assert!((0..=255u8).all(|b| encode_srgb(table[b as usize]) == b));
    }
}
