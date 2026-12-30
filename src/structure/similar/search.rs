//! The pairs of functions with similar profiles.
//!
//! Each step and each word gets a weight: a name that few functions use has
//! more weight than a name that most functions use. The similarity of two
//! functions is the cosine of their weighted counts, one for the shape and one
//! for the words. Two functions that share no rare word cannot reach the limit,
//! so only functions with a shared rare word become a pair.

use std::collections::{BTreeMap, BTreeSet};

use rustc_hash::FxHashMap;

use super::profile::Profile;

/// A word in more functions than this makes no pair by itself.
const COMMON_WORD: usize = 200;
/// The smallest number of different words that both functions must use. Two
/// functions with fewer have too little in common to compare.
const MIN_SHARED_WORDS: usize = 4;
/// The smallest similarity of each of the two parts.
const MIN_PART: f64 = 0.6;

/// Two similar functions, by their index in the profiles.
#[derive(Debug, Clone, PartialEq)]
pub struct Pair {
    /// The two functions, in the order of the profiles.
    pub functions: (usize, usize),
    /// The mean of the two parts, from 0 to 1.
    pub score: f64,
    /// The similarity of the control flow and the operations.
    pub shape: f64,
    /// The similarity of the names from other code.
    pub words: f64,
}

/// The weighted counts of one function, sorted by the number of the feature,
/// with a length of 1.
type Vector = Vec<(u32, f64)>;

/// Finds the pairs with a score of at least `min_score`, in profile order.
/// `skips` is true for a pair that the caller does not want.
pub fn pairs(
    profiles: &[&Profile],
    min_score: f64,
    skips: &dyn Fn(usize, usize) -> bool,
) -> Vec<Pair> {
    let (shapes, _) = vectors(profiles.len(), &|at| {
        profiles[at]
            .shape
            .iter()
            .map(|(step, count)| (*step, *count))
            .collect()
    });
    let (words, users) = vectors(profiles.len(), &|at| {
        profiles[at]
            .words
            .iter()
            .map(|(word, count)| (word.as_str(), *count))
            .collect()
    });
    let mut found = Vec::new();
    for (second, vector) in words.iter().enumerate() {
        let candidates: BTreeSet<usize> = vector
            .iter()
            .map(|(word, _)| &users[*word as usize])
            .filter(|users| users.len() <= COMMON_WORD)
            .flat_map(|users| users.iter().copied().take_while(|first| *first < second))
            .collect();
        for first in candidates {
            let (word_score, shared) = cosine(&words[first], vector);
            if word_score < MIN_PART || shared < MIN_SHARED_WORDS {
                continue;
            }
            let (shape_score, _) = cosine(&shapes[first], &shapes[second]);
            let score = f64::midpoint(word_score, shape_score);
            if shape_score >= MIN_PART && score >= min_score && !skips(first, second) {
                found.push(Pair {
                    functions: (first, second),
                    score,
                    shape: shape_score,
                    words: word_score,
                });
            }
        }
    }
    found
}

/// The vector of each function, and the functions that use each feature.
fn vectors<K: Ord + std::hash::Hash + Eq>(
    count: usize,
    features: &dyn Fn(usize) -> BTreeMap<K, u32>,
) -> (Vec<Vector>, Vec<Vec<usize>>) {
    let mut numbers: FxHashMap<K, u32> = FxHashMap::default();
    let mut users: Vec<Vec<usize>> = Vec::new();
    let mut raw: Vec<Vec<(u32, u32)>> = Vec::with_capacity(count);
    for at in 0..count {
        let mut row = Vec::new();
        for (feature, uses) in features(at) {
            let next = u32::try_from(users.len()).unwrap_or(u32::MAX);
            let number = *numbers.entry(feature).or_insert(next);
            if number == next {
                users.push(Vec::new());
            }
            users[number as usize].push(at);
            row.push((number, uses));
        }
        row.sort_unstable();
        raw.push(row);
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "a function count never approaches the f64 integer limit"
    )]
    let rarity: Vec<f64> = users
        .iter()
        .map(|users| (count as f64 / users.len() as f64).ln_1p())
        .collect();
    let vectors = raw
        .into_iter()
        .map(|row| {
            let mut vector: Vector = row
                .into_iter()
                .map(|(number, uses)| {
                    // The tenth use of a name tells less than the first one.
                    (
                        number,
                        (1.0 + f64::from(uses).ln()) * rarity[number as usize],
                    )
                })
                .collect();
            let length = vector
                .iter()
                .map(|(_, weight)| weight * weight)
                .sum::<f64>()
                .sqrt();
            for (_, weight) in &mut vector {
                *weight /= length;
            }
            vector
        })
        .collect();
    (vectors, users)
}

/// The cosine of two vectors, and the number of features that both have.
fn cosine(left: &Vector, right: &Vector) -> (f64, usize) {
    let (mut sum, mut shared) = (0.0, 0);
    let mut right = right.iter().peekable();
    for (number, weight) in left {
        while right.next_if(|(other, _)| other < number).is_some() {}
        if let Some((_, other)) = right.next_if(|(other, _)| other == number) {
            sum += weight * other;
            shared += 1;
        }
    }
    (sum, shared)
}
