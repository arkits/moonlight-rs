//! Reed-Solomon erasure coding over GF(2^8), wire-compatible with `nanors`
//! (used by Sunshine and moonlight-common-c).
//!
//! The code is systematic: shards `0..ds` are data, `ds..ds+ps` parity, with
//! parity row `j` = Σ_i P[j][i]·data[i] where `P[j][i] = inv((ps + i) ^ j)`
//! (a Cauchy matrix, so every square submatrix is invertible).
//!
//! Nearly all the time goes into `dst ^= c · src` over whole packets, so that
//! one loop is vectorised: a GF(2^8) product is the XOR of two 16-entry table
//! lookups (one per nibble), which NEON / SSSE3 / AVX2 do 16–32 bytes at a time.

const POLY: u16 = 0x11d;

struct Tables {
    exp: [u8; 512],
    log: [u8; 256],
    inv: [u8; 256],
    /// `nibbles[c]`: `c·x` for `x` in `0..16`, then `c·(x << 4)` for `x` in `0..16`.
    nibbles: Box<[[u8; 32]; 256]>,
}

static TABLES: std::sync::LazyLock<Tables> = std::sync::LazyLock::new(|| {
    let mut exp = [0u8; 512];
    let mut log = [0u8; 256];
    let mut x: u16 = 1;
    for i in 0..255 {
        exp[i] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if x & 0x100 != 0 {
            x ^= POLY;
        }
    }
    for i in 255..512 {
        exp[i] = exp[i - 255];
    }
    let mut inv = [0u8; 256];
    for a in 1..256usize {
        inv[a] = exp[255 - log[a] as usize];
    }
    let product = |a: usize, b: usize| if a == 0 || b == 0 { 0 } else { exp[log[a] as usize + log[b] as usize] };
    let mut nibbles = Box::new([[0u8; 32]; 256]);
    for (c, row) in nibbles.iter_mut().enumerate() {
        for x in 0..16 {
            row[x] = product(c, x);
            row[16 + x] = product(c, x << 4);
        }
    }
    Tables { exp, log, inv, nibbles }
});

#[inline]
fn mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        return 0;
    }
    let t = &*TABLES;
    t.exp[t.log[a as usize] as usize + t.log[b as usize] as usize]
}

#[inline]
fn inv(a: u8) -> u8 {
    TABLES.inv[a as usize]
}

/// `dst ^= c · src`
#[inline]
fn mul_add(dst: &mut [u8], src: &[u8], c: u8) {
    let n = dst.len().min(src.len());
    let (dst, src) = (&mut dst[..n], &src[..n]);
    match c {
        0 => {}
        1 => dst.iter_mut().zip(src).for_each(|(d, s)| *d ^= s),
        _ => kernel::mul_add(dst, src, &TABLES.nibbles[c as usize]),
    }
}

/// `dst = c · dst`
fn mul_assign(dst: &mut [u8], c: u8) {
    if c != 1 {
        let t = &TABLES.nibbles[c as usize];
        dst.iter_mut().for_each(|d| *d = t[(*d & 15) as usize] ^ t[16 + (*d >> 4) as usize]);
    }
}

/// The inner loop, per CPU. `t` is a row of [`Tables::nibbles`].
mod kernel {
    /// Portable version; also finishes the bytes left over by the vector loops.
    #[inline]
    pub fn scalar(dst: &mut [u8], src: &[u8], t: &[u8; 32]) {
        for (d, s) in dst.iter_mut().zip(src) {
            *d ^= t[(*s & 15) as usize] ^ t[16 + (*s >> 4) as usize];
        }
    }

    #[cfg(target_arch = "aarch64")]
    #[inline]
    pub fn mul_add(dst: &mut [u8], src: &[u8], t: &[u8; 32]) {
        use std::arch::aarch64::*;
        let mut d = dst.chunks_exact_mut(16);
        let mut s = src.chunks_exact(16);
        // SAFETY: NEON is part of the aarch64 baseline; every load and store is
        // within a 16-byte chunk or the 32-byte table.
        unsafe {
            let lo = vld1q_u8(t.as_ptr());
            let hi = vld1q_u8(t.as_ptr().add(16));
            let mask = vdupq_n_u8(0x0f);
            for (d, s) in (&mut d).zip(&mut s) {
                let v = vld1q_u8(s.as_ptr());
                let product = veorq_u8(vqtbl1q_u8(lo, vandq_u8(v, mask)), vqtbl1q_u8(hi, vshrq_n_u8::<4>(v)));
                vst1q_u8(d.as_mut_ptr(), veorq_u8(vld1q_u8(d.as_ptr()), product));
            }
        }
        scalar(d.into_remainder(), s.remainder(), t);
    }

    #[cfg(target_arch = "x86_64")]
    #[inline]
    pub fn mul_add(dst: &mut [u8], src: &[u8], t: &[u8; 32]) {
        // The detection macro caches its answer, so this is two predictable branches.
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 was just detected.
            unsafe { avx2(dst, src, t) }
        } else if std::arch::is_x86_feature_detected!("ssse3") {
            // SAFETY: SSSE3 was just detected.
            unsafe { ssse3(dst, src, t) }
        } else {
            scalar(dst, src, t)
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn avx2(dst: &mut [u8], src: &[u8], t: &[u8; 32]) {
        use std::arch::x86_64::*;
        let mut d = dst.chunks_exact_mut(32);
        let mut s = src.chunks_exact(32);
        // SAFETY: every load and store is within a 32-byte chunk or the 32-byte table.
        unsafe {
            let lo = _mm256_broadcastsi128_si256(_mm_loadu_si128(t.as_ptr().cast()));
            let hi = _mm256_broadcastsi128_si256(_mm_loadu_si128(t.as_ptr().add(16).cast()));
            let mask = _mm256_set1_epi8(0x0f);
            for (d, s) in (&mut d).zip(&mut s) {
                let v = _mm256_loadu_si256(s.as_ptr().cast());
                let low = _mm256_shuffle_epi8(lo, _mm256_and_si256(v, mask));
                let high = _mm256_shuffle_epi8(hi, _mm256_and_si256(_mm256_srli_epi64::<4>(v), mask));
                let out = _mm256_xor_si256(_mm256_loadu_si256(d.as_ptr().cast()), _mm256_xor_si256(low, high));
                _mm256_storeu_si256(d.as_mut_ptr().cast(), out);
            }
        }
        scalar(d.into_remainder(), s.remainder(), t);
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "ssse3")]
    unsafe fn ssse3(dst: &mut [u8], src: &[u8], t: &[u8; 32]) {
        use std::arch::x86_64::*;
        let mut d = dst.chunks_exact_mut(16);
        let mut s = src.chunks_exact(16);
        // SAFETY: every load and store is within a 16-byte chunk or the 32-byte table.
        unsafe {
            let lo = _mm_loadu_si128(t.as_ptr().cast());
            let hi = _mm_loadu_si128(t.as_ptr().add(16).cast());
            let mask = _mm_set1_epi8(0x0f);
            for (d, s) in (&mut d).zip(&mut s) {
                let v = _mm_loadu_si128(s.as_ptr().cast());
                let low = _mm_shuffle_epi8(lo, _mm_and_si128(v, mask));
                let high = _mm_shuffle_epi8(hi, _mm_and_si128(_mm_srli_epi64::<4>(v), mask));
                let out = _mm_xor_si128(_mm_loadu_si128(d.as_ptr().cast()), _mm_xor_si128(low, high));
                _mm_storeu_si128(d.as_mut_ptr().cast(), out);
            }
        }
        scalar(d.into_remainder(), s.remainder(), t);
    }

    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    pub use scalar as mul_add;

    /// Each x86 kernel this CPU supports, against the portable one. (The dispatcher
    /// only ever picks the best, so the others would otherwise go untested.)
    #[cfg(all(test, target_arch = "x86_64"))]
    #[test]
    fn x86_kernels_match_scalar() {
        let src: Vec<u8> = (0..1411u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        let base: Vec<u8> = src.iter().rev().map(|b| b.wrapping_mul(3)).collect();
        for len in [0, 1, 15, 16, 17, 31, 32, 33, 64, 1408, 1411] {
            for c in [2usize, 3, 0x1d, 0x80, 0xff] {
                let t = &super::TABLES.nibbles[c];
                let mut want = base[..len].to_vec();
                scalar(&mut want, &src[..len], t);
                if std::arch::is_x86_feature_detected!("ssse3") {
                    let mut got = base[..len].to_vec();
                    unsafe { ssse3(&mut got, &src[..len], t) };
                    assert_eq!(got, want, "ssse3 len={len} c={c}");
                }
                if std::arch::is_x86_feature_detected!("avx2") {
                    let mut got = base[..len].to_vec();
                    unsafe { avx2(&mut got, &src[..len], t) };
                    assert_eq!(got, want, "avx2 len={len} c={c}");
                }
            }
        }
    }
}

fn parity_coef(ps: usize, j: usize, i: usize) -> u8 {
    inv(((ps + i) ^ j) as u8)
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FecError {
    #[error("invalid shard counts")]
    BadParams,
    #[error("not enough shards to recover ({have} of {need})")]
    TooFewShards { have: usize, need: usize },
}

/// Parity matrix used for audio by GFE/Sunshine (and moonlight-common-c): it
/// replaces nanors' Cauchy rows for the fixed 4 data + 2 parity layout.
pub const AUDIO_PARITY: [[u8; 4]; 2] = [[0x77, 0x40, 0x38, 0x0e], [0xc7, 0xa7, 0x0d, 0x6c]];

/// Parity coefficient source: the nanors Cauchy matrix, or a fixed table.
#[derive(Debug, Clone, Copy)]
pub enum Matrix<'a> {
    Cauchy,
    Fixed(&'a [[u8; 4]]),
}

impl Matrix<'_> {
    fn coef(&self, ps: usize, j: usize, i: usize) -> u8 {
        match self {
            Matrix::Cauchy => parity_coef(ps, j, i),
            Matrix::Fixed(rows) => rows[j][i],
        }
    }
}

/// Compute parity shards. `shards.len() == ds + ps`; all shards same length.
pub fn encode(shards: &mut [Vec<u8>], ds: usize, ps: usize) -> Result<(), FecError> {
    encode_with(Matrix::Cauchy, shards, ds, ps)
}

/// [`encode`] for shards laid end to end: `data` holds `ds` shards of `shard_len`
/// bytes, and `parity` receives `ps` more. No per-shard allocations.
pub fn encode_flat(data: &[u8], parity: &mut [u8], shard_len: usize) -> Result<(), FecError> {
    if shard_len == 0 || data.is_empty() || !data.len().is_multiple_of(shard_len) || !parity.len().is_multiple_of(shard_len) {
        return Err(FecError::BadParams);
    }
    let (ds, ps) = (data.len() / shard_len, parity.len() / shard_len);
    if ds + ps > 255 {
        return Err(FecError::BadParams);
    }
    parity.fill(0);
    for (j, p) in parity.chunks_exact_mut(shard_len).enumerate() {
        for (i, d) in data.chunks_exact(shard_len).enumerate() {
            mul_add(p, d, parity_coef(ps, j, i));
        }
    }
    Ok(())
}

/// Recover missing data shards (nanors Cauchy matrix). See [`decode_with`].
pub fn decode(
    shards: &mut [Vec<u8>],
    present: &[bool],
    ds: usize,
    ps: usize,
) -> Result<(), FecError> {
    decode_with(Matrix::Cauchy, shards, present, ds, ps)
}

/// [`encode`] with an explicit parity matrix.
pub fn encode_with(
    m: Matrix,
    shards: &mut [Vec<u8>],
    ds: usize,
    ps: usize,
) -> Result<(), FecError> {
    if ds == 0 || ps == 0 || ds + ps > 255 || shards.len() != ds + ps {
        return Err(FecError::BadParams);
    }
    let (data, parity) = shards.split_at_mut(ds);
    for (j, p) in parity.iter_mut().enumerate() {
        p.fill(0);
        for (i, d) in data.iter().enumerate() {
            mul_add(p, d, m.coef(ps, j, i));
        }
    }
    Ok(())
}

/// Recover missing data shards in place. `present[i]` says whether shard `i`
/// holds valid data. Missing shards must be allocated (any contents) with the
/// same length as the others. Parity shards are not reconstructed, and the
/// ones used for the recovery are left with unspecified contents (their
/// buffers are reused as scratch space).
pub fn decode_with(
    m: Matrix,
    shards: &mut [Vec<u8>],
    present: &[bool],
    ds: usize,
    ps: usize,
) -> Result<(), FecError> {
    if ds == 0 || ds + ps > 255 || shards.len() != ds + ps || present.len() != ds + ps {
        return Err(FecError::BadParams);
    }
    let missing: Vec<usize> = (0..ds).filter(|&i| !present[i]).collect();
    if missing.is_empty() {
        return Ok(());
    }
    let parity_rows: Vec<usize> = (0..ps)
        .filter(|&j| present[ds + j])
        .take(missing.len())
        .collect();
    if parity_rows.len() < missing.len() {
        let have = (0..ds + ps).filter(|&i| present[i]).count();
        return Err(FecError::TooFewShards { have, need: ds });
    }
    let n = missing.len();

    // For each used parity row j: p_j - Σ_{known i} P[j][i]·d_i = Σ_{missing m} P[j][m]·d_m.
    // The parity shards themselves become the right-hand sides.
    let (data, parity) = shards.split_at_mut(ds);
    let mut rhs: Vec<Vec<u8>> = parity_rows.iter().map(|&j| std::mem::take(&mut parity[j])).collect();
    for (acc, &j) in rhs.iter_mut().zip(&parity_rows) {
        for i in (0..ds).filter(|&i| present[i]) {
            mul_add(acc, &data[i], m.coef(ps, j, i));
        }
    }
    // n×n system A·x = rhs with A[r][c] = P[parity_rows[r]][missing[c]]. Gauss-Jordan.
    let mut a: Vec<Vec<u8>> = parity_rows
        .iter()
        .map(|&j| missing.iter().map(|&x| m.coef(ps, j, x)).collect())
        .collect();
    for col in 0..n {
        let pivot = (col..n)
            .find(|&r| a[r][col] != 0)
            .expect("Cauchy submatrix is invertible");
        a.swap(col, pivot);
        rhs.swap(col, pivot);
        let f = inv(a[col][col]);
        for c in 0..n {
            a[col][c] = mul(a[col][c], f);
        }
        mul_assign(&mut rhs[col], f);
        for r in 0..n {
            if r != col && a[r][col] != 0 {
                let f = a[r][col];
                let pivot_row = a[col].clone();
                for c in 0..n {
                    a[r][c] ^= mul(f, pivot_row[c]);
                }
                let (src, dst) = if r < col {
                    let (lo, hi) = rhs.split_at_mut(col);
                    (&hi[0], &mut lo[r])
                } else {
                    let (lo, hi) = rhs.split_at_mut(r);
                    (&lo[col], &mut hi[0])
                };
                mul_add(dst, src, f);
            }
        }
    }
    // The solved rows are the missing shards: trade buffers instead of copying.
    for ((solved, &m), &j) in rhs.iter_mut().zip(&missing).zip(&parity_rows) {
        std::mem::swap(&mut data[m], solved);
        parity[j] = std::mem::take(solved);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng};

    #[test]
    fn gf_tables_match_nanors() {
        // First entries of nanors' GF2_8_INV / GF2_8_EXP tables.
        assert_eq!(&TABLES.inv[..8], &[0, 1, 142, 244, 71, 167, 122, 186]);
        assert_eq!(&TABLES.exp[..10], &[1, 2, 4, 8, 16, 32, 64, 128, 29, 58]);
    }

    #[test]
    fn recovers_any_erasures() {
        let mut rng = rand::rngs::StdRng::seed_from_u64(42);
        for &(ds, ps) in &[(1usize, 1usize), (4, 2), (10, 3), (40, 8), (100, 20)] {
            let len = 64;
            let mut shards: Vec<Vec<u8>> = (0..ds + ps)
                .map(|_| (0..len).map(|_| rng.r#gen()).collect())
                .collect();
            encode(&mut shards, ds, ps).unwrap();
            let original = shards.clone();
            let mut present = vec![true; ds + ps];
            // Drop `ps` random shards.
            let mut dropped = 0;
            while dropped < ps {
                let i = rng.gen_range(0..ds + ps);
                if present[i] {
                    present[i] = false;
                    shards[i].iter_mut().for_each(|b| *b = 0xAA);
                    dropped += 1;
                }
            }
            decode(&mut shards, &present, ds, ps).unwrap();
            for i in 0..ds {
                assert_eq!(shards[i], original[i], "ds={ds} ps={ps} shard {i}");
            }
        }
    }

    #[test]
    fn audio_matrix_recovers_any_two_losses() {
        let data: Vec<Vec<u8>> = (0..4u8)
            .map(|i| vec![i.wrapping_mul(37).wrapping_add(5); 16])
            .collect();
        let mut shards = data.clone();
        shards.resize(6, vec![0; 16]);
        encode_with(Matrix::Fixed(&AUDIO_PARITY), &mut shards, 4, 2).unwrap();
        for a in 0..4 {
            for b in a + 1..6 {
                let mut s = shards.clone();
                let mut present = [true; 6];
                present[a] = false;
                present[b] = false;
                s[a].fill(0);
                s[b].fill(0);
                decode_with(Matrix::Fixed(&AUDIO_PARITY), &mut s, &present, 4, 2).unwrap();
                assert_eq!(&s[..4], &data[..], "lost {a},{b}");
            }
        }
    }

    #[test]
    fn vector_kernel_matches_scalar_reference() {
        // Odd lengths exercise the leftover bytes after the vector loop.
        let mut rng = rand::rngs::StdRng::seed_from_u64(7);
        for len in [0usize, 1, 15, 16, 17, 31, 32, 33, 63, 64, 1408, 1411] {
            let src: Vec<u8> = (0..len).map(|_| rng.r#gen()).collect();
            let base: Vec<u8> = (0..len).map(|_| rng.r#gen()).collect();
            for c in [0u8, 1, 2, 3, 0x1d, 0x80, 0xff] {
                let mut fast = base.clone();
                mul_add(&mut fast, &src, c);
                let slow: Vec<u8> = base.iter().zip(&src).map(|(d, s)| d ^ mul(c, *s)).collect();
                assert_eq!(fast, slow, "mul_add len={len} c={c}");
                let mut scaled = base.clone();
                mul_assign(&mut scaled, c.max(1));
                let slow: Vec<u8> = base.iter().map(|d| mul(c.max(1), *d)).collect();
                assert_eq!(scaled, slow, "mul_assign len={len} c={c}");
            }
        }
    }

    #[test]
    fn flat_encode_matches_per_shard_encode() {
        let mut rng = rand::rngs::StdRng::seed_from_u64(9);
        for &(ds, ps, len) in &[(1usize, 2usize, 40usize), (30, 6, 1408), (200, 40, 100)] {
            let mut shards: Vec<Vec<u8>> = (0..ds + ps).map(|_| (0..len).map(|_| rng.r#gen()).collect()).collect();
            let data: Vec<u8> = shards[..ds].concat();
            encode(&mut shards, ds, ps).unwrap();
            let mut parity = vec![0xAAu8; ps * len];
            encode_flat(&data, &mut parity, len).unwrap();
            assert_eq!(parity, shards[ds..].concat(), "ds={ds} ps={ps}");
        }
        assert_eq!(encode_flat(&[0; 10], &mut [0; 8], 4), Err(FecError::BadParams));
    }

    #[test]
    fn too_many_erasures() {
        let mut shards = vec![vec![1u8; 8]; 6];
        encode(&mut shards, 4, 2).unwrap();
        let present = [false, false, false, true, true, true];
        assert!(matches!(
            decode(&mut shards, &present, 4, 2),
            Err(FecError::TooFewShards { .. })
        ));
    }
}
