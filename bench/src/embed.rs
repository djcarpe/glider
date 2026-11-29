//! A stand-in for a text model, for measuring `embed` on the manufacturing
//! graph without one: a hashed bag of words. It is not a language model
//! and is not meant to be good; it only gives every node with text, and
//! every question, a vector that needs no model, so that what structure
//! adds to text can be measured.
//!
//! **Tokens.** A node's text is the values of its text properties, in key
//! order, joined by spaces. Lowercased, it is cut at every character that
//! is not a letter, a digit or `-`; a piece that holds `-` (a code such as
//! `p01-s3-l1-st090`) gives each of its prefixes at a `-` (`p01`,
//! `p01-s3`, `p01-s3-l1`, `p01-s3-l1-st090`), so a code shares a token
//! with the codes of everything above it; any other piece is a word.
//! Pieces of one character are dropped.
//!
//! **Weights.** A token's weight in a text is (1 + ln tf) * idf, with tf
//! its count there and idf = ln((1 + N) / (1 + df)) + 1, N the texts and
//! df the texts holding it, counted over 2^20 hashed buckets (so two
//! tokens in a bucket share a count). Each token adds its weight, with a
//! sign, to one of `dims` elements (both chosen by a 64-bit FNV-1a hash of
//! the token); the vector is then brought to unit length. Std only.

use glider::graph::Graph;
use glider::value::Value;

const BUCKETS: usize = 1 << 20;

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// The tokens of a text, as described in the module documentation.
pub fn tokens(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut out = Vec::new();
    for piece in lower.split(|c: char| !(c.is_alphanumeric() || c == '-')) {
        let piece = piece.trim_matches('-');
        if piece.len() < 2 {
            continue;
        }
        if piece.contains('-') {
            let mut at = 0;
            for (i, c) in piece.char_indices() {
                if c == '-' {
                    if i > at {
                        out.push(piece[..i].to_string());
                    }
                    at = i + 1;
                }
            }
            out.push(piece.to_string());
        } else {
            out.push(piece.to_string());
        }
    }
    out
}

/// A node's text: its text properties' values in key order.
pub fn node_text(g: &Graph, id: u64) -> String {
    let Some(n) = g.node(id) else {
        return String::new();
    };
    let mut props: Vec<(String, String)> = n
        .props()
        .iter()
        .filter_map(|(k, v)| match v {
            Value::Text(t) => Some((g.strings.name(*k).to_string(), t.clone())),
            _ => None,
        })
        .collect();
    props.sort();
    props
        .into_iter()
        .map(|(_, t)| t)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Document frequencies over a corpus, and the vectors they weigh.
pub struct Bow {
    pub dims: usize,
    df: Vec<u32>,
    docs: u64,
}

impl Bow {
    pub fn new(dims: usize) -> Bow {
        Bow {
            dims,
            df: vec![0; BUCKETS],
            docs: 0,
        }
    }

    /// Count one text of the corpus.
    pub fn count(&mut self, text: &str) {
        let mut toks = tokens(text);
        toks.sort();
        toks.dedup();
        if toks.is_empty() {
            return;
        }
        self.docs += 1;
        for t in toks {
            let b = (fnv(&t) as usize) & (BUCKETS - 1);
            self.df[b] = self.df[b].saturating_add(1);
        }
    }

    /// The vector of a text; None when it has no tokens.
    pub fn vector(&self, text: &str) -> Option<Vec<f64>> {
        let mut toks = tokens(text);
        if toks.is_empty() {
            return None;
        }
        toks.sort();
        let mut v = vec![0.0f64; self.dims];
        let mut i = 0;
        while i < toks.len() {
            let mut j = i;
            while j < toks.len() && toks[j] == toks[i] {
                j += 1;
            }
            let tf = (j - i) as f64;
            let h = fnv(&toks[i]);
            let df = self.df[(h as usize) & (BUCKETS - 1)] as f64;
            let idf = ((1.0 + self.docs as f64) / (1.0 + df)).ln() + 1.0;
            let w = (1.0 + tf.ln()) * idf;
            let at = ((h >> 20) % self.dims as u64) as usize;
            if h >> 63 == 0 {
                v[at] += w;
            } else {
                v[at] -= w;
            }
            i = j;
        }
        let mut n = 0.0f64;
        for x in &v {
            n += x * x;
        }
        if n == 0.0 {
            return None;
        }
        let n = n.sqrt();
        for x in v.iter_mut() {
            *x /= n;
        }
        Some(v)
    }
}

/// Recall and precision of `expected` among `found`.
pub fn recall_precision(expected: &std::collections::BTreeSet<u64>, found: &[u64]) -> (f64, f64) {
    if expected.is_empty() {
        return (0.0, 0.0);
    }
    let hit = found.iter().filter(|f| expected.contains(f)).count() as f64;
    let p = if found.is_empty() {
        0.0
    } else {
        hit / found.len() as f64
    };
    (hit / expected.len() as f64, p)
}
