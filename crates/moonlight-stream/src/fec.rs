//! Reed-Solomon erasure coding over GF(2^8), wire-compatible with `nanors`
//! (used by Sunshine and moonlight-common-c).
//!
//! The code is systematic: shards `0..ds` are data, `ds..ds+ps` parity, with
//! parity row `j` = Σ_i P[j][i]·data[i] where `P[j][i] = inv((ps + i) ^ j)`
//! (a Cauchy matrix, so every square submatrix is invertible).

const POLY: u16 = 0x11d;

struct Tables {
    exp: [u8; 512],
    log: [u8; 256],
    inv: [u8; 256],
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
    Tables { exp, log, inv }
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

/// dst ^= c * src
fn mul_add(dst: &mut [u8], src: &[u8], c: u8) {
    match c {
        0 => {}
        1 => dst.iter_mut().zip(src).for_each(|(d, s)| *d ^= s),
        _ => {
            // Row of the multiplication table for `c`: 256 lookups instead of log/exp per byte.
            let mut row = [0u8; 256];
            for (i, r) in row.iter_mut().enumerate() {
                *r = mul(c, i as u8);
            }
            dst.iter_mut()
                .zip(src)
                .for_each(|(d, s)| *d ^= row[*s as usize]);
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
        p.iter_mut().for_each(|b| *b = 0);
        for (i, d) in data.iter().enumerate() {
            mul_add(p, d, m.coef(ps, j, i));
        }
    }
    Ok(())
}

/// Recover missing data shards in place. `present[i]` says whether shard `i`
/// holds valid data. Missing shards must be allocated (any contents) with the
/// same length as the others. Parity shards are not reconstructed.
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
    let len = shards[0].len();

    // For each used parity row j: p_j - Σ_{known i} P[j][i]·d_i = Σ_{missing m} P[j][m]·d_m
    let mut rhs: Vec<Vec<u8>> = parity_rows
        .iter()
        .map(|&j| {
            let mut acc = shards[ds + j].clone();
            for i in (0..ds).filter(|&i| present[i]) {
                mul_add(&mut acc, &shards[i], m.coef(ps, j, i));
            }
            acc
        })
        .collect();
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
        let mut scaled = vec![0u8; len];
        mul_add(&mut scaled, &rhs[col], f);
        rhs[col] = scaled;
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
    for (k, &m) in missing.iter().enumerate() {
        shards[m].copy_from_slice(&rhs[k]);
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
