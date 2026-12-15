//! A small lossless FLAC encoder for MP4 audio tracks (`fLaC` sample entry, Xiph's
//! "Encapsulation of FLAC in ISO Base Media File Format"). Fixed blocks of 4096 frames, fixed
//! linear predictors of order 0 to 4, partitioned Rice residuals and, for stereo, the best of
//! independent, left/side, side/right and mid/side channels. Every block is decoded back to
//! the same integers by any FLAC decoder; there is no priming and no padding, so a track holds
//! exactly the frames it was given.

use super::mp4::Kind;
use super::mux::{self, OutSample, OutTrack, Src};
use anyhow::{bail, Result};
use rayon::prelude::*;

/// Frames per FLAC frame (the last one can be shorter).
pub const BLOCK: usize = 4096;

struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn new(capacity: usize) -> Bits {
        Bits { out: Vec::with_capacity(capacity), acc: 0, n: 0 }
    }
    /// The low `bits` (at most 32) bits of `v`, most significant first.
    fn put(&mut self, v: u64, bits: u32) {
        debug_assert!(bits <= 32);
        if bits == 0 {
            return;
        }
        self.acc = (self.acc << bits) | (v & ((1u64 << bits) - 1));
        self.n += bits;
        while self.n >= 8 {
            self.n -= 8;
            self.out.push((self.acc >> self.n) as u8);
        }
        self.acc &= (1u64 << self.n) - 1;
    }
    fn signed(&mut self, v: i64, bits: u32) {
        self.put(v as u64, bits);
    }
    fn unary(&mut self, mut zeros: u64) {
        while zeros >= 32 {
            self.put(0, 32);
            zeros -= 32;
        }
        self.put(1, zeros as u32 + 1);
    }
    /// Append everything written to `o` (bit for bit).
    fn append(&mut self, o: &Bits) {
        for &b in &o.out {
            self.put(b as u64, 8);
        }
        self.put(o.acc, o.n);
    }
    fn align(&mut self) {
        if self.n > 0 {
            self.put(0, 8 - self.n);
        }
    }
}

fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 { (crc << 1) ^ 0x07 } else { crc << 1 };
        }
    }
    crc
}

fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x8005 } else { crc << 1 };
        }
    }
    crc
}

/// FLAC's "UTF-8" coding of a frame number.
fn utf8(v: u64, w: &mut Bits) {
    if v < 0x80 {
        w.put(v, 8);
        return;
    }
    let bytes = match v {
        0..=0x7FF => 2,
        0x800..=0xFFFF => 3,
        0x1_0000..=0x1F_FFFF => 4,
        0x20_0000..=0x3FF_FFFF => 5,
        _ => 6,
    };
    let lead = (0xFF00u16 >> bytes) as u8;
    w.put((lead as u64) | (v >> (6 * (bytes - 1))), 8);
    for i in (0..bytes - 1).rev() {
        w.put(0x80 | ((v >> (6 * i)) & 0x3F), 8);
    }
}

fn zigzag(r: i64) -> u64 {
    ((r << 1) ^ (r >> 63)) as u64
}

fn residuals(x: &[i64], order: usize, out: &mut Vec<i64>) {
    out.clear();
    for i in order..x.len() {
        out.push(match order {
            0 => x[i],
            1 => x[i] - x[i - 1],
            2 => x[i] - 2 * x[i - 1] + x[i - 2],
            3 => x[i] - 3 * x[i - 1] + 3 * x[i - 2] - x[i - 3],
            _ => x[i] - 4 * x[i - 1] + 6 * x[i - 2] - 4 * x[i - 3] + x[i - 4],
        });
    }
}

/// The best partitioned Rice coding of `res` (the residual of a block of `n` frames after
/// `order` warm-up samples): (estimated bits, partition order, parameters).
/// The finest partition order for a block of `n` frames after `order` warm-up samples.
fn max_partition(n: usize, order: usize) -> u32 {
    let mut max_p = 0u32;
    while max_p < 8 && n % (1 << (max_p + 1)) == 0 && (n >> (max_p + 1)) > order {
        max_p += 1;
    }
    max_p
}

/// Zigzag sums of the residual of every fixed order (0 to 4) over its finest partitioning, in
/// one pass over `x` (the same sums `rice_plan` takes, without the residuals in memory).
fn order_sums(x: &[i64]) -> Vec<(u32, Vec<u64>, Vec<u64>)> {
    let n = x.len();
    let orders = 5.min(n);
    let mut out: Vec<(u32, Vec<u64>, Vec<u64>)> = (0..orders)
        .map(|k| {
            let mp = max_partition(n, k);
            let parts = 1usize << mp;
            let size = n >> mp;
            let counts = (0..parts).map(|p| if p == 0 { (size - k) as u64 } else { size as u64 }).collect();
            (mp, vec![0u64; parts], counts)
        })
        .collect();
    let shifts: Vec<u32> = out.iter().map(|o| (n >> o.0).trailing_zeros()).collect();
    let pow2: Vec<bool> = out.iter().map(|o| (n >> o.0).is_power_of_two()).collect();
    for i in 0..n {
        let r = [
            x[i],
            if i >= 1 { x[i] - x[i - 1] } else { 0 },
            if i >= 2 { x[i] - 2 * x[i - 1] + x[i - 2] } else { 0 },
            if i >= 3 { x[i] - 3 * x[i - 1] + 3 * x[i - 2] - x[i - 3] } else { 0 },
            if i >= 4 { x[i] - 4 * x[i - 1] + 6 * x[i - 2] - 4 * x[i - 3] + x[i - 4] } else { 0 },
        ];
        for k in 0..orders.min(i + 1) {
            let o = &mut out[k];
            let size = n >> o.0;
            let p = if pow2[k] { i >> shifts[k] } else { i / size };
            o.1[p] += zigzag(r[k]);
        }
    }
    out
}

/// The plan from materialised residuals (the reference `order_sums` must agree with).
#[cfg(test)]
fn rice_plan(res: &[i64], n: usize, order: usize) -> (u64, u32, Vec<u32>) {
    let max_p = max_partition(n, order);
    // Sums for the finest partitioning; coarser ones add neighbours.
    let parts = 1usize << max_p;
    let size = n >> max_p;
    let mut sums = Vec::with_capacity(parts);
    let mut counts = Vec::with_capacity(parts);
    let mut at = 0;
    for p in 0..parts {
        let cnt = if p == 0 { size - order } else { size };
        sums.push(res[at..at + cnt].iter().map(|&r| zigzag(r)).sum::<u64>());
        counts.push(cnt as u64);
        at += cnt;
    }
    plan_from_sums(sums, counts, max_p)
}

/// The best partitioned Rice coding given the finest partition sums: (bits, order, params).
fn plan_from_sums(mut sums: Vec<u64>, mut counts: Vec<u64>, max_p: u32) -> (u64, u32, Vec<u32>) {
    let mut best: Option<(u64, u32, Vec<u32>)> = None;
    let mut p = max_p;
    loop {
        let mut bits = 0u64;
        let mut params = Vec::with_capacity(sums.len());
        for (&s, &c) in sums.iter().zip(&counts) {
            let (k, cost) = best_k(s, c);
            params.push(k);
            bits += cost;
        }
        let wide = params.iter().any(|&k| k > 14);
        bits += params.len() as u64 * if wide { 5 } else { 4 };
        if best.as_ref().is_none_or(|b| bits < b.0) {
            best = Some((bits, p, params));
        }
        if p == 0 {
            break;
        }
        p -= 1;
        sums = sums.chunks(2).map(|c| c.iter().sum()).collect();
        counts = counts.chunks(2).map(|c| c.iter().sum()).collect();
    }
    best.unwrap()
}

/// Rice parameter for `count` values summing to `sum`, and the bits it costs (estimate).
fn best_k(sum: u64, count: u64) -> (u32, u64) {
    if count == 0 {
        return (0, 0);
    }
    let mean = sum / count;
    let est = if mean == 0 { 0 } else { 63 - mean.leading_zeros() };
    let mut best = (0, u64::MAX);
    for k in est.saturating_sub(1)..=(est + 1).min(30) {
        let cost = count * (k as u64 + 1) + (sum >> k);
        if cost < best.1 {
            best = (k, cost);
        }
    }
    best
}

/// One subframe of `x` at `bps` bits per sample, written to `w`.
fn subframe(x: &[i64], bps: u32, w: &mut Bits) {
    let n = x.len();
    if x.iter().all(|&v| v == x[0]) {
        w.put(0, 8);
        w.signed(x[0], bps);
        return;
    }
    let verbatim = n as u64 * bps as u64;
    let mut res = Vec::with_capacity(n);
    let mut best: Option<(u64, usize, u32, Vec<u32>)> = None;
    for (order, (mp, sums, counts)) in order_sums(x).into_iter().enumerate() {
        let (bits, p, params) = plan_from_sums(sums, counts, mp);
        let total = bits + order as u64 * bps as u64 + 6;
        if best.as_ref().is_none_or(|b| total < b.0) {
            best = Some((total, order, p, params));
        }
    }
    let (total, order, p, params) = best.unwrap();
    if total >= verbatim {
        w.put(0b0000_0010, 8);
        for &v in x {
            w.signed(v, bps);
        }
        return;
    }
    w.put(0b0001_0000 | (order as u64) << 1, 8);
    for &v in &x[..order] {
        w.signed(v, bps);
    }
    residuals(x, order, &mut res);
    let wide = params.iter().any(|&k| k > 14);
    w.put(wide as u64, 2);
    w.put(p as u64, 4);
    let size = n >> p;
    let mut at = 0;
    for (i, &k) in params.iter().enumerate() {
        let cnt = if i == 0 { size - order } else { size };
        w.put(k as u64, if wide { 5 } else { 4 });
        for &r in &res[at..at + cnt] {
            let v = zigzag(r);
            w.unary(v >> k);
            w.put(v, k);
        }
        at += cnt;
    }
}

fn rate_code(rate: u32) -> (u64, Option<(u64, u32)>) {
    match rate {
        88_200 => (1, None),
        176_400 => (2, None),
        192_000 => (3, None),
        8_000 => (4, None),
        16_000 => (5, None),
        22_050 => (6, None),
        24_000 => (7, None),
        32_000 => (8, None),
        44_100 => (9, None),
        48_000 => (10, None),
        96_000 => (11, None),
        r if r % 1000 == 0 && r / 1000 < 256 => (12, Some((r as u64 / 1000, 8))),
        r if r < 65_536 => (13, Some((r as u64, 16))),
        r if r % 10 == 0 && r / 10 < 65_536 => (14, Some((r as u64 / 10, 16))),
        _ => (0, None),
    }
}

/// One FLAC frame: `block` holds `n` interleaved frames of `channels` channels.
fn frame(number: u64, block: &[i32], channels: usize, bps: u32, rate: u32) -> Vec<u8> {
    let n = block.len() / channels;
    let chan = |c: usize| -> Vec<i64> { block.iter().skip(c).step_by(channels).map(|&v| v as i64).collect() };
    let mut w = Bits::new(n * channels * bps as usize / 8 + 64);
    w.put(0xFFF8, 16);
    let size_code = if n == BLOCK {
        12
    } else if n <= 256 {
        6
    } else {
        7
    };
    let (rcode, rextra) = rate_code(rate);
    w.put(size_code, 4);
    w.put(rcode, 4);
    let ch: Vec<Vec<i64>> = (0..channels).map(chan).collect();
    // Stereo decorrelation: the cheapest of the four layouts, judged by coding each subframe.
    let (assignment, subs): (u64, Vec<Bits>) = if channels == 2 {
        let side: Vec<i64> = ch[0].iter().zip(&ch[1]).map(|(l, r)| l - r).collect();
        let mid: Vec<i64> = ch[0].iter().zip(&ch[1]).map(|(l, r)| (l + r) >> 1).collect();
        // Each candidate coded once; the chosen two are copied into the frame.
        let code = |x: &[i64], b: u32| {
            let mut t = Bits::new(x.len() * b as usize / 8 + 16);
            subframe(x, b, &mut t);
            t
        };
        let (bl, br, bs, bm) = (code(&ch[0], bps), code(&ch[1], bps), code(&side, bps + 1), code(&mid, bps));
        let bytes = |t: &Bits| t.out.len();
        let (l, r, s, m) = (bytes(&bl), bytes(&br), bytes(&bs), bytes(&bm));
        let options = [(l + r, 1u64), (l + s, 8), (s + r, 9), (m + s, 10)];
        let pick = options.iter().min_by_key(|o| o.0).unwrap().1;
        let subs = match pick {
            8 => vec![bl, bs],
            9 => vec![bs, br],
            10 => vec![bm, bs],
            _ => vec![bl, br],
        };
        (pick, subs)
    } else {
        (
            (channels - 1) as u64,
            ch.iter()
                .map(|c| {
                    let mut t = Bits::new(c.len() * bps as usize / 8 + 16);
                    subframe(c, bps, &mut t);
                    t
                })
                .collect(),
        )
    };
    w.put(assignment, 4);
    w.put(if bps == 24 { 0b110 } else { 0b100 }, 3);
    w.put(0, 1);
    utf8(number, &mut w);
    match size_code {
        6 => w.put(n as u64 - 1, 8),
        7 => w.put(n as u64 - 1, 16),
        _ => {}
    }
    if let Some((v, bits)) = rextra {
        w.put(v, bits);
    }
    debug_assert_eq!(w.n, 0);
    let crc = crc8(&w.out);
    w.put(crc as u64, 8);
    for t in &subs {
        w.append(t);
    }
    w.align();
    let crc = crc16(&w.out);
    w.put(crc as u64, 16);
    w.out
}

/// MD5 (RFC 1321), fed in pieces: the checksum STREAMINFO states for the decoded audio.
pub struct Md5 {
    state: [u32; 4],
    buf: [u8; 64],
    len: usize,
    total: u64,
}

impl Default for Md5 {
    fn default() -> Self {
        Md5 { state: [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476], buf: [0; 64], len: 0, total: 0 }
    }
}

impl Md5 {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4,
        11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];

    fn block(&mut self, b: &[u8; 64]) {
        let m: [u32; 16] = std::array::from_fn(|i| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap()));
        let [mut a, mut bb, mut c, mut d] = self.state;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((bb & c) | (!bb & d), i),
                1 => ((d & bb) | (!d & c), (5 * i + 1) % 16),
                2 => (bb ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (bb | !d), (7 * i) % 16),
            };
            let k = ((i as f64 + 1.).sin().abs() * 4_294_967_296.) as u32;
            let x = a.wrapping_add(f).wrapping_add(k).wrapping_add(m[g]).rotate_left(Self::S[i]);
            (a, d, c) = (d, c, bb);
            bb = bb.wrapping_add(x);
        }
        for (s, v) in self.state.iter_mut().zip([a, bb, c, d]) {
            *s = s.wrapping_add(v);
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total += data.len() as u64;
        while !data.is_empty() {
            let take = (64 - self.len).min(data.len());
            self.buf[self.len..self.len + take].copy_from_slice(&data[..take]);
            self.len += take;
            data = &data[take..];
            if self.len == 64 {
                let b = self.buf;
                self.block(&b);
                self.len = 0;
            }
        }
    }

    pub fn finish(mut self) -> [u8; 16] {
        let bits = self.total.wrapping_mul(8);
        self.update(&[0x80]);
        while self.len != 56 {
            self.update(&[0]);
        }
        self.update(&bits.to_le_bytes());
        let mut out = [0u8; 16];
        for (i, s) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&s.to_le_bytes());
        }
        out
    }
}

/// The `dfLa` body (version and flags, then the last and only metadata block, STREAMINFO).
fn dfla(rate: u32, channels: usize, bps: u32, total: u64, min_frame: u32, max_frame: u32, md5: [u8; 16]) -> Vec<u8> {
    let mut w = Bits::new(42);
    w.put(0, 32);
    w.put(0x80, 8);
    w.put(34, 24);
    w.put(BLOCK as u64, 16);
    w.put(BLOCK as u64, 16);
    w.put(min_frame as u64, 24);
    w.put(max_frame as u64, 24);
    w.put(rate as u64, 20);
    w.put(channels as u64 - 1, 3);
    w.put(bps as u64 - 1, 5);
    w.put(total >> 32, 4);
    w.put(total & 0xFFFF_FFFF, 32);
    for b in md5 {
        w.put(b as u64, 8);
    }
    w.out
}

/// Interleaved samples in [-1, 1] as `bps`-bit integers (16 or 24), appended to `out`.
/// Values from 16- and 24-bit sources come back exactly; louder lossy overshoot is clipped.
pub fn quantize_into(samples: &[f32], bps: u32, out: &mut Vec<i32>) {
    let scale = (1i64 << (bps - 1)) as f64;
    let (lo, hi) = (-scale, scale - 1.0);
    out.extend(samples.iter().map(|&x| (x as f64 * scale).round().clamp(lo, hi) as i32));
}

/// [`quantize_into`] a new vector.
pub fn quantize(samples: &[f32], bps: u32) -> Vec<i32> {
    let mut v = Vec::with_capacity(samples.len());
    quantize_into(samples, bps, &mut v);
    v
}

/// A FLAC track of `samples` (interleaved, `channels` channels at `rate` Hz, `bps` 16 or 24),
/// presented for `len` movie ticks from its first frame.
pub fn track(samples: &[i32], channels: usize, rate: u32, bps: u32, len: u64) -> Result<OutTrack> {
    let frames = samples.len() / channels.max(1);
    encode(frames, channels, rate, bps, len, &|first, n, out| {
        out.extend_from_slice(&samples[first * channels..(first + n) * channels]);
    })
}

/// A FLAC track of `frames` frames whose float samples `fill(first, n, buf)` writes, block
/// by block (interleaved, in [-1, 1], `n * channels` values into `buf`, which is empty): the
/// whole timeline is never held as integers. Quantized as [`quantize`] does.
pub fn track_from(frames: usize, channels: usize, rate: u32, bps: u32, len: u64, fill: &(dyn Fn(usize, usize, &mut Vec<f32>) + Sync)) -> Result<OutTrack> {
    encode(frames, channels, rate, bps, len, &|first, n, out| {
        let mut f = Vec::with_capacity(n * channels);
        fill(first, n, &mut f);
        debug_assert_eq!(f.len(), n * channels);
        quantize_into(&f, bps, out);
    })
}

fn encode(frames: usize, channels: usize, rate: u32, bps: u32, len: u64, ints: &(dyn Fn(usize, usize, &mut Vec<i32>) + Sync)) -> Result<OutTrack> {
    if !(1..=8).contains(&channels) {
        bail!("FLAC holds 1 to 8 channels, not {channels}");
    }
    if !(1..=655_350).contains(&rate) {
        bail!("FLAC cannot hold a sample rate of {rate} Hz");
    }
    if bps != 16 && bps != 24 {
        bail!("FLAC is written at 16 or 24 bits, not {bps}");
    }
    let blocks = frames.div_ceil(BLOCK);
    let block = |i: usize| {
        let first = i * BLOCK;
        let n = (frames - first).min(BLOCK);
        let mut v = Vec::with_capacity(n * channels);
        ints(first, n, &mut v);
        v
    };
    let encoded: Vec<Vec<u8>> = (0..blocks).into_par_iter().map(|i| frame(i as u64, &block(i), channels, bps, rate)).collect();
    // STREAMINFO's MD5: the decoded samples, interleaved, signed little endian at the stream's
    // byte width (what `flac -t` checks).
    let mut md5 = Md5::default();
    let width = bps as usize / 8;
    let mut bytes = Vec::with_capacity(BLOCK * channels * width);
    for i in 0..blocks {
        bytes.clear();
        for v in block(i) {
            bytes.extend_from_slice(&v.to_le_bytes()[..width]);
        }
        md5.update(&bytes);
    }
    let total = frames as u64;
    let min_frame = encoded.iter().map(|f| f.len()).min().unwrap_or(0) as u32;
    let max_frame = encoded.iter().map(|f| f.len()).max().unwrap_or(0) as u32;
    let mut out = Vec::new();
    out.try_reserve_exact(encoded.len()).map_err(|_| anyhow::anyhow!("not enough memory for the FLAC track"))?;
    let mut left = total;
    for f in encoded {
        let d = left.min(BLOCK as u64);
        left -= d;
        out.push(OutSample { size: f.len() as u32, src: Src::Mem(f), duration: d as u32, cto: 0, sync: true });
    }
    let config = dfla(rate, channels, bps, total, min_frame, max_frame, md5.finish());
    Ok(OutTrack {
        kind: Kind::Audio,
        timescale: rate,
        entry: mux::audio_entry(b"fLaC", channels as u16, rate, bps as u16, &[(b"dfLa", &config)]),
        samples: out,
        edits: if len > 0 { vec![(len, 0)] } else { vec![] },
        width: 0,
        height: 0,
        rotation: 0,
        mirror: false,
        language: *b"und",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use symphonia::core::audio::SampleBuffer;
    use symphonia::core::codecs::{CodecParameters, DecoderOptions, CODEC_TYPE_FLAC};
    use symphonia::core::formats::Packet;

    fn roundtrip(samples: &[i32], channels: usize, rate: u32, bps: u32) {
        let t = track(samples, channels, rate, bps, 0).unwrap();
        // The entry ends with the dfLa box: 8 bytes of box header, 4 of version and flags, 4 of
        // block header, then STREAMINFO.
        let streaminfo = t.entry[t.entry.len() - 34..].to_vec();
        let mut params = CodecParameters::new();
        params.for_codec(CODEC_TYPE_FLAC).with_sample_rate(rate).with_extra_data(streaminfo.into_boxed_slice());
        let mut dec = symphonia::default::get_codecs().make(&params, &DecoderOptions::default()).unwrap();
        let mut got: Vec<i32> = vec![];
        for s in &t.samples {
            let Src::Mem(d) = &s.src else { unreachable!() };
            let buf = dec.decode(&Packet::new_from_slice(0, 0, s.duration as u64, d)).unwrap();
            assert_eq!(buf.frames(), s.duration as usize);
            assert_eq!(buf.spec().rate, rate);
            let mut sb = SampleBuffer::<i32>::new(buf.capacity() as u64, *buf.spec());
            sb.copy_interleaved_ref(buf);
            // Symphonia scales every depth to the full i32 range.
            got.extend(sb.samples().iter().map(|&v| v >> (32 - bps)));
        }
        assert_eq!(got.len(), samples.len());
        assert!(got == samples, "FLAC round trip differs");
    }

    #[test]
    fn md5_matches_rfc_1321() {
        let hex = |d: [u8; 16]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        for (input, want) in [
            ("", "d41d8cd98f00b204e9800998ecf8427e"),
            ("abc", "900150983cd24fb0d6963f7d28e17f72"),
            ("12345678901234567890123456789012345678901234567890123456789012345678901234567890", "57edf4a22be3c955ac49da2e2107b67a"),
        ] {
            let mut m = Md5::default();
            // In uneven pieces, across the 64-byte blocks.
            for c in input.as_bytes().chunks(7) {
                m.update(c);
            }
            assert_eq!(hex(m.finish()), want, "{input}");
        }
    }

    #[test]
    fn order_sums_match_the_residual_plans() {
        for n in [1usize, 3, 5, 17, 256, 1000, 4096] {
            let x: Vec<i64> = (0..n).map(|i| ((i * 7919 % 1013) as i64 - 500) * if i % 3 == 0 { -3 } else { 2 }).collect();
            let mut res = vec![];
            for (order, (mp, sums, counts)) in order_sums(&x).into_iter().enumerate() {
                residuals(&x, order, &mut res);
                assert_eq!(plan_from_sums(sums, counts, mp), rice_plan(&res, n, order), "n={n} order={order}");
            }
        }
    }

    #[test]
    fn flac_round_trips_exactly() {
        let mut seed = 12345u64;
        let mut noise = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for &(channels, rate, bps, n) in
            &[(1, 48_000, 16, 10_000), (2, 44_100, 16, 4096 * 3 + 7), (2, 96_000, 24, 9000), (6, 48_000, 24, 5000), (2, 12_345, 16, 1), (1, 8_000, 16, 17)]
        {
            let mut x = vec![];
            for i in 0..n {
                for c in 0..channels {
                    let t = i as f64 / rate as f64;
                    let tone = (2.0 * std::f64::consts::PI * (440.0 + 100.0 * c as f64) * t).sin() * 0.5;
                    let full = (1i64 << (bps - 1)) as f64;
                    let v = match i % 9000 {
                        0..=999 => 0.0,
                        1000..=1999 => (noise() % 2000) as f64 / 1000.0 - 1.0,
                        2000..=2099 => {
                            if i % 2 == 0 {
                                1.0
                            } else {
                                -1.0
                            }
                        }
                        _ => tone,
                    };
                    x.push((v * full).round().clamp(-full, full - 1.0) as i32);
                }
            }
            roundtrip(&x, channels, rate, bps);
        }
    }
}
