//! Edge speech protocol v2, ported from proto/edgetts/drm.go.
//! All operations in the wire checksum are modulo 2^32.
use std::num::Wrapping as W;

const INITIAL: [u32; 8] = [
    0x6A09E667, 0xBB67AE85, 0x3C6EF372, 0xA54FF53A, 0x510E527F, 0x9B05688C, 0x1F83D9AB, 0x5BE0CD19,
];
const PREFIX_STATE: [u32; 8] = [
    0xFD9FBEA2, 0x91243CE7, 0xBE499094, 0xCD2E1E0A, 0x6C006F49, 0x04BD35AB, 0xFEB0A7E4, 0x03EFFBD2,
];
const PREFIX_SCHEDULE: [u32; 14] = [
    0xEB24BF9E, 0x1558691F, 0xA0C09EE2, 0x0CFA32BA, 0xA622EE8C, 0xD1DD9491, 0xC0DD25A0, 0xF9E70AB6,
    0xF0C31573, 0x7058CE4E, 0x7188E606, 0x00E5AB33, 0xD258B060, 0x72766564,
];
const ROUNDS: [u32; 64] = [
    0x428A2F98, 0x71374491, 0xB5C0FBCF, 0xE9B5DBA5, 0x3956C25B, 0x59F111F1, 0x923F82A4, 0xAB1C5ED5,
    0xD807AA98, 0x12835B01, 0x243185BE, 0x550C7DC3, 0x72BE5D74, 0x80DEB1FE, 0x9BDC06A7, 0xC19BF174,
    0xE49B69C1, 0xEFBE4786, 0x0FC19DC6, 0x240CA1CC, 0x2DE92C6F, 0x4A7484AA, 0x5CB0A9DC, 0x76F988DA,
    0x983E5152, 0xA831C66D, 0xB00327C8, 0xBF597FC7, 0xC6E00BF3, 0xD5A79147, 0x06CA6351, 0x14292967,
    0x27B70A85, 0x2E1B2138, 0x4D2C6DFC, 0x53380D13, 0x650A7354, 0x766A0ABB, 0x81C2C92E, 0x92722C85,
    0xA2BFE8A1, 0xA81A664B, 0xC24B8B70, 0xC76C51A3, 0xD192E819, 0xD6990624, 0xF40E3585, 0x106AA070,
    0x19A4C116, 0x1E376C08, 0x2748774C, 0x34B0BCB5, 0x391C0CB3, 0x4ED8AA4A, 0x5B9CCA4F, 0x682E6FF3,
    0x748F82EE, 0x78A5636F, 0x84C87814, 0x8CC70208, 0x90BEFFFA, 0xA4506CEB, 0xBEF9A3F7, 0xC67178F2,
];
const CHECKSUM_PREFIX: [u32; 28] = [
    0xE82E91B1, 0xB32700D0, 0x44DE24C6, 0x88DFF51D, 0x3BEB65BC, 0x29514038, 0xC89C5933, 0xB328CBDF,
    0x8D1EC211, 0xD405B4D5, 0x314EF5D5, 0x26E55F3C, 0xE92491B1, 0x607801C6, 0xF0A5B9D5, 0x82B2C1FB,
    0x06064CF3, 0xFA51A3DA, 0xDA79FA60, 0x207CC464, 0xBED20560, 0x3C3C74F3, 0x89F9C9F8, 0xD2D14B61,
    0x35FA38C6, 0xBB04A2C1, 0xCB49E3C6, 0xC5626167,
];

fn small0(x: u32) -> u32 {
    x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3)
}
fn small1(x: u32) -> u32 {
    x.rotate_right(17) ^ x.rotate_right(19) ^ (x >> 10)
}

fn compress(hash: &mut [u32; 8], mut w: [u32; 64], first: bool) {
    let start = if first { 14 } else { 0 };
    for i in 16..64 {
        let mut x = small1(w[i - 2]);
        let mut y = small0(w[i - 15]);
        if first && i == 16 {
            x ^= 0x000B92C0
        }
        if first && i == 29 {
            y ^= 0x059C0B80
        }
        let base = if first && i < 30 {
            PREFIX_SCHEDULE[i - 16]
        } else {
            w[i - 16]
        };
        w[i] = base.wrapping_add(x).wrapping_add(w[i - 7]).wrapping_add(y);
        if first && i == 30 {
            w[i] = w[i].wrapping_add(0xC9DC06A7).wrapping_sub(ROUNDS[14])
        }
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] =
        if first { PREFIX_STATE } else { *hash };
    for i in start..64 {
        let k = if first && i == 14 {
            0xC9DC06A7
        } else {
            ROUNDS[i]
        };
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let t1 = W(h) + W(s1) + W((e & f) ^ (!e & g)) + W(k) + W(w[i]);
        let t2 = W(s0) + W((a & b) ^ (a & c) ^ (b & c));
        [a, b, c, d, e, f, g, h] = [(t1 + t2).0, a, b, c, (W(d) + t1).0, e, f, g];
    }
    for (dst, value) in hash.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *dst = dst.wrapping_add(value)
    }
}

fn digest(data: &[u8]) -> [u8; 32] {
    let mut hash = INITIAL;
    let mut w = [0; 64];
    w[14] = u32::from_be_bytes([0, data[0], data[1], data[2]]);
    w[15] = u32::from_be_bytes(data[3..7].try_into().unwrap());
    compress(&mut hash, w, true);
    let mut body = data[7..].to_vec();
    body.push(0x80);
    body.resize((body.len() + 8).div_ceil(64) * 64 - 8, 0);
    body.extend_from_slice(&((57 + data.len() as u64) * 8).to_be_bytes());
    for block in body.chunks_exact(64) {
        let mut w = [0; 64];
        for (dst, bytes) in w.iter_mut().zip(block.chunks_exact(4)) {
            *dst = u32::from_be_bytes(bytes.try_into().unwrap());
        }
        compress(&mut hash, w, false);
    }
    let mut out = [0; 32];
    for (dst, word) in out.chunks_exact_mut(4).zip(hash) {
        dst.copy_from_slice(&word.to_be_bytes())
    }
    out
}

fn checksum(data: &[u8], digest: &[u8; 32]) -> [u8; 8] {
    let key = [0, 4].map(|i| W(u32::from_le_bytes(digest[i..i + 4].try_into().unwrap()) | 1));
    let factor = key.map(|k| k * W(0x82893933));
    let rol = |v: W<u32>| W(v.0.rotate_left(16));
    let mut values = Vec::new();
    for (i, pair) in CHECKSUM_PREFIX.chunks_exact(2).enumerate() {
        values.push((W(pair[0]) * factor[i % 2], W(pair[1])));
    }
    let mut msg = vec![0; (data.len() + 1).div_ceil(8) * 8];
    msg[1..=data.len()].copy_from_slice(data);
    for (i, chunk) in msg.chunks_exact(4).enumerate() {
        let word = W(u32::from_le_bytes(chunk.try_into().unwrap()));
        let mut term = word * key[i % 2];
        let mut offset = rol(word) * W([0xEF0569FB, 0xC31713DB][i % 2]);
        if i == 0 {
            term += W(0xF2F90B1A) * factor[0];
            offset += W(0x0B1A0000)
        }
        values.push((term, offset));
    }
    let [mut state, mut sum, mut swap, mut swap_sum] = [W(0u32); 4];
    for pair in values.chunks_exact(2) {
        let (x, y) = (pair[0], pair[1]);
        let q = rol(x.0 + x.1) * W(0x76F50F34);
        swap_sum += rol(q) * W(0xC3EFEA97) + q;
        let q = rol(y.0 + y.1) * W(0x1881CE3C);
        swap = rol(q) * W(0x35BD1EC9) + q;
        swap_sum += swap;
        state = state * key[0] + x.0;
        for c in [0xCF98B111, 0x87085B9F, 0x12CEB96D, 0x257E1D83] {
            state = rol(state) * W(c)
        }
        sum += state;
        state = state * key[1] + y.0;
        for c in [0xA27416F5, 0xD38396FF, 0x7C932B89, 0xBFA49F69] {
            state = rol(state) * W(c)
        }
        sum += state;
    }
    let mut out = [0; 8];
    out[..4].copy_from_slice(&(swap ^ state).0.to_le_bytes());
    out[4..].copy_from_slice(&(swap_sum ^ sum).0.to_le_bytes());
    out
}

pub(super) fn signature(data: &[u8]) -> String {
    let hash = digest(data);
    format!(
        "{}-{}",
        hex::encode_upper(checksum(data, &hash)),
        hex::encode_upper(hash)
    )
}
