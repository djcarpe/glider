//! Persistent multi-probe angular locality-sensitive hashing. All writes to the
//! secondary buckets accompany the canonical vector in the same ExtWrite.
use super::*;
use std::cmp::Reverse;

const BITS: usize = 16;
pub(super) const VERSION: &[u8] = b"angular-lsh-v1";

pub(super) fn marker(s: &Space) -> Vec<u8> {
    [b"!i".as_slice(), &s.sid.to_be_bytes()].concat()
}
fn bucket(s: &Space, code: u16, target: &[u8]) -> Vec<u8> {
    let mut k = rec_key(b'b', s.sid, &code.to_be_bytes());
    k.extend_from_slice(target);
    k
}

pub(super) fn enabled(g: &Graph, s: &Space) -> bool {
    g.ext_get(NS, &marker(s)).as_deref() == Some(VERSION)
}

// Fixed sparse random hyperplanes. These constants and the PRNG are part
// of the on-disk format. Equal vectors always route to the same bucket.
struct Plan([[(usize, f64); 8]; BITS]);
impl Plan {
    fn new(dims: usize) -> Self {
        let mut state = 0x831a63bc418f97d3u64;
        Self(std::array::from_fn(|_| {
            std::array::from_fn(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (
                    (state % dims as u64) as usize,
                    if state >> 63 == 0 { 1.0 } else { -1.0 },
                )
            })
        }))
    }
    fn project(&self, get: impl Fn(usize) -> f64) -> (u16, [f64; BITS]) {
        let mut bits = 0;
        let margins = std::array::from_fn(|i| {
            let dot: f64 = self.0[i].iter().map(|&(j, w)| get(j) * w).sum();
            if dot >= 0.0 {
                bits |= 1 << i;
            }
            dot.abs()
        });
        (bits, margins)
    }
    fn code(&self, bytes: &[u8]) -> u16 {
        self.project(|j| f32::from_le_bytes(bytes[j * 4..j * 4 + 4].try_into().unwrap()) as f64)
            .0
    }
}

// Quantize each vector independently. The inverse norm and signed bytes
// suffice to compare cosine similarity; exact scores use the original row.
fn quantize(xs: impl Iterator<Item = f64> + Clone) -> Vec<u8> {
    let max = xs.clone().fold(0.0_f64, |m, x| m.max(x.abs()));
    let scale = if max == 0.0 { 0.0 } else { 127.0 / max };
    let mut out = vec![0; 4];
    let mut sum = 0i32;
    for x in xs {
        let q = (x * scale).round().clamp(-127.0, 127.0) as i8;
        out.push(q as u8);
        sum += i32::from(q) * i32::from(q);
    }
    let inv = if sum == 0 {
        0.0
    } else {
        (sum as f32).sqrt().recip()
    };
    out[..4].copy_from_slice(&inv.to_le_bytes());
    out
}
pub(super) fn compact(bytes: &[u8]) -> Vec<u8> {
    quantize(
        bytes
            .chunks_exact(4)
            .map(|c| f64::from(f32::from_le_bytes(c.try_into().unwrap()))),
    )
}
fn rough(q: &[u8], row: &[u8]) -> f64 {
    let sum: i32 = q[4..]
        .iter()
        .zip(&row[4..])
        .map(|(&a, &b)| i32::from(a as i8) * i32::from(b as i8))
        .sum();
    // The query norm is constant for all rows.
    f64::from(sum) * f64::from(f32::from_le_bytes(row[..4].try_into().unwrap()))
}

pub(super) fn posting(s: &Space, packed: &[u8], target: &[u8]) -> Result<Vec<u8>> {
    if packed.len() != s.dims * 4 {
        return Err(Error::Msg("invalid stored vector length".into()));
    }
    Ok(bucket(s, Plan::new(s.dims).code(packed), target))
}

// Index existing spaces in bounded read batches. The Cypher statement owns
// the transaction. The marker is published after the last row.
pub(super) fn build(g: &mut Graph, s: &Space) -> Result<QueryResult> {
    if s.metric != Metric::Cosine {
        return Err(Error::Msg("angular index requires a cosine space".into()));
    }
    if enabled(g, s) {
        return Ok(QueryResult::message("angular index already built"));
    }
    let mut after = None;
    loop {
        let mut rows = Vec::new();
        g.ext_scan_after(
            NS,
            &rec_key(b'v', s.sid, &[]),
            after.as_deref(),
            &mut |k, v| {
                rows.push((k.to_vec(), v.to_vec()));
                rows.len() < 64
            },
        );
        if rows.is_empty() {
            break;
        }
        step(rows.len() as u64)?;
        after = rows.last().map(|(k, _)| k.clone());
        let mut puts = Vec::with_capacity(rows.len());
        for (k, v) in rows {
            puts.push((posting(s, &v, &k[5..])?, compact(&v)));
        }
        g.ext_write(NS, puts, vec![])?;
    }
    g.ext_write(NS, vec![(marker(s), VERSION.to_vec())], vec![])?;
    let mut r = QueryResult::message("built angular vector index");
    r.touched = 1;
    Ok(r)
}

/// Visit nearby buckets in order of total projection margin. Each bit set
/// has two successors: append the next bit, or replace its largest bit.
fn nearby(code: u16, margins: [f64; BITS], probes: usize) -> Vec<u16> {
    let mut bits = std::array::from_fn::<_, BITS, _>(|i| i);
    bits.sort_by(|&a, &b| margins[a].total_cmp(&margins[b]));
    let mut out = Vec::with_capacity(probes);
    out.push(code);
    let mut heap = BinaryHeap::new();
    heap.push(Reverse((margins[bits[0]].to_bits(), 1u16 << bits[0], 0)));
    while out.len() < probes {
        let Some(Reverse((cost, mask, i))) = heap.pop() else {
            break;
        };
        out.push(code ^ mask);
        if i + 1 < BITS {
            let new = 1 << bits[i + 1];
            let sum = f64::from_bits(cost);
            heap.push(Reverse((
                (sum + margins[bits[i + 1]]).to_bits(),
                mask | new,
                i + 1,
            )));
            heap.push(Reverse((
                ((sum - margins[bits[i]]).max(0.0) + margins[bits[i + 1]]).to_bits(),
                (mask ^ (1 << bits[i])) | new,
                i + 1,
            )));
        }
    }
    out
}

/// Search a local index. The supplied predicate can further narrow eligible
/// targets, e.g. to an application's authorized IDs, before they enter top-k.
pub fn search(
    g: &Graph,
    s: &Space,
    q: &[f64],
    opts: &Search,
    probes: usize,
    mut allowed: impl FnMut(&Target) -> bool,
) -> Result<Found> {
    search_ranked(g, s, q, opts, probes, &mut allowed, None)
}

/// Context can order equal scores by stable identity. The rank key is
/// evaluated only for admitted targets, before either shortlist is ranked.
pub(crate) fn search_ranked(
    g: &Graph,
    s: &Space,
    q: &[f64],
    opts: &Search,
    probes: usize,
    mut allowed: impl FnMut(&Target) -> bool,
    mut rank: Option<&mut dyn FnMut(&Target) -> Vec<u8>>,
) -> Result<Found> {
    if !(1..=65536).contains(&probes) || q.len() != s.dims || !q.iter().all(|x| x.is_finite()) {
        return Err(Error::Msg(
            "indexed search requires a prepared query and 1..65536 probes".into(),
        ));
    }
    if !enabled(g, s) {
        return Err(Error::Msg(
            "build the space with CALL vector.index first".into(),
        ));
    }
    if !opts.labels.is_empty() && s.of != Of::Node {
        return Err(Error::Msg("labels require a node space".into()));
    }
    let labels: Vec<_> = opts
        .labels
        .iter()
        .filter_map(|l| g.strings.lookup(l))
        .collect();
    let top = opts.top.min(MAX_ROWS);
    let query_bytes = quantize(q.iter().copied());
    let mut best = Best {
        top: (top * 2 + 16).min(MAX_ROWS),
        min: None,
        heap: BinaryHeap::new(),
        scored: 0,
        nonfinite: false,
    };
    let (code, margins) = Plan::new(s.dims).project(|i| q[i]);
    for code in nearby(code, margins, probes) {
        step(1)?;
        let mut result = Ok(());
        g.ext_scan(NS, &bucket(s, code, &[]), &mut |k, v| {
            result = (|| {
                step(1)?;
                let raw = &k[7..];
                let t = Target::from_bytes(s.of, raw)
                    .ok_or_else(|| Error::Msg("bad vector index key".into()))?;
                if v.len() != s.dims + 4 {
                    return Err(Error::Msg("bad vector index row".into()));
                }
                if opts.exclude.as_ref() == Some(&t) {
                    return Ok(());
                }
                let score = rough(&query_bytes, v);
                // The threshold contains only admitted targets. A worse row
                // cannot change the shortlist, whatever its access scope.
                // Every row that can enter still needs the live checks below.
                if rank.is_none() && !best.competitive(score, raw) {
                    return Ok(());
                }
                if !opts.labels.is_empty() {
                    let Target::Id(id) = t else {
                        return Ok(());
                    };
                    if !labels.iter().any(|&l| g.has_label(id, l)) {
                        return Ok(());
                    }
                }
                if allowed(&t) {
                    if let Some(rank) = rank.as_mut() {
                        let key = rank(&t);
                        best.offer_ranked(score, raw, &key);
                    } else {
                        best.offer(score, raw);
                    }
                }
                Ok(())
            })();
            result.is_ok()
        });
        result?;
    }
    let scored = best.scored;
    let mut exact = Best {
        top,
        min: opts.min_score,
        heap: BinaryHeap::new(),
        scored: 0,
        nonfinite: false,
    };
    for candidate in best.heap {
        step(1)?;
        let packed = g
            .ext_get(NS, &rec_key(b'v', s.sid, &candidate.target))
            .ok_or_else(|| Error::Msg("orphan angular index entry".into()))?;
        if packed.len() != s.dims * 4 {
            return Err(Error::Msg("bad vector length in angular index".into()));
        }
        exact.offer_ranked(
            score(s.metric, s.normalized, q, &packed),
            &candidate.target,
            &candidate.rank,
        );
    }
    if exact.nonfinite || best.nonfinite {
        return Err(Error::Msg("nonfinite indexed score".into()));
    }
    Ok(Found {
        scored,
        rows: exact
            .heap
            .into_sorted_vec()
            .into_iter()
            .map(|c| (Target::from_bytes(s.of, &c.target).unwrap(), c.score))
            .collect(),
    })
}
