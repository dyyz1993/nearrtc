//! Two systematic parity shards per group of at most 14 encrypted fragments.
//! Interleave groups so adjacent losses usually affect different groups.
use super::Frame;
pub(super) const FLAG: usize = 1 << 31;
const WIDTH: usize = 14;

pub(super) fn groups(chunks: usize) -> usize {
    chunks.div_ceil(WIDTH)
}

// GF(256), primitive polynomial x^8+x^4+x^3+x^2+1.
fn mul(mut a: u8, mut b: u8) -> u8 {
    let mut out = 0;
    while b != 0 {
        if b & 1 == 1 {
            out ^= a;
        }
        a = (a << 1) ^ if a & 128 != 0 { 0x1d } else { 0 };
        b >>= 1;
    }
    out
}
fn inverse(a: u8) -> u8 {
    debug_assert_ne!(a, 0);
    (1..=255).find(|b| mul(a, *b) == 1).unwrap()
}

fn add(shards: &mut [Vec<u8>; 2], index: usize, input: &[u8]) {
    let [p, q] = shards;
    let weight = (index + 1) as u8;
    for (x, b) in p.iter_mut().zip(input) {
        *x ^= *b;
    }
    for (y, b) in q.iter_mut().zip(input) {
        *y ^= mul(weight, *b);
    }
}

pub(super) fn encode(frame: &[u8], stride: usize) -> Vec<Vec<u8>> {
    let count = groups(frame.len().div_ceil(stride));
    let size = stride.min(frame.len());
    let mut out = vec![[vec![0; size], vec![0; size]]; count];
    for (i, chunk) in frame.chunks(stride).enumerate() {
        add(&mut out[i % count], i / count, chunk);
    }
    out.into_iter().flatten().collect()
}

pub(super) fn repair(frame: &mut Frame, group: usize) -> usize {
    let n = groups(frame.seen.len());
    let Some(pair) = frame.parity.get(&group) else {
        return 0;
    };
    let mut missing = (group..frame.seen.len())
        .step_by(n)
        .filter(|&i| !frame.seen[i]);
    let Some(a) = missing.next() else { return 0 };
    let b = missing.next();
    if missing.next().is_some() || (b.is_some() && pair.iter().any(Vec::is_empty)) {
        return 0;
    }
    let size = frame.data.len().min(frame.stride);
    let mut residual = pair.clone();
    for (i, chunk) in frame
        .data
        .chunks(frame.stride)
        .enumerate()
        .skip(group)
        .step_by(n)
    {
        if frame.seen[i] {
            add(&mut residual, i / n, chunk);
        }
    }
    let [mut p, q] = residual;
    let wa = (a / n + 1) as u8;
    if let Some(b) = b {
        let wb = (b / n + 1) as u8;
        let inv = inverse(wa ^ wb);
        let mut second = vec![0; size];
        for j in 0..size {
            second[j] = mul(q[j] ^ mul(p[j], wa), inv);
            p[j] ^= second[j];
        }
        restore(frame, b, &second);
    } else if p.is_empty() {
        let inv = inverse(wa);
        p = q.into_iter().map(|v| mul(v, inv)).collect();
    }
    restore(frame, a, &p);
    frame.parity.remove(&group);
    1 + usize::from(b.is_some())
}

fn restore(frame: &mut Frame, i: usize, bytes: &[u8]) {
    let start = i * frame.stride;
    let len = frame.stride.min(frame.data.len() - start);
    frame.data[start..start + len].copy_from_slice(&bytes[..len]);
    frame.seen[i] = true;
    frame.remaining -= len;
}
