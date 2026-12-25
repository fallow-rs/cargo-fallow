//! The suffix array, the LCP array and the repeat intervals of a sequence.
//!
//! The suffix array uses SA-IS (induced sorting), so it takes `O(n)` time.
//! The LCP array uses the Kasai algorithm. The intervals come from one pass
//! over the LCP array with a stack.

/// Sentinel for an unfilled slot in the suffix array during induced sorting.
const EMPTY: u32 = u32::MAX;

/// The start of each suffix of `text`, in sorted order. Each value of `text`
/// must be less than `alphabet`.
pub fn suffix_array(text: &[u32], alphabet: usize) -> Vec<u32> {
    let n = text.len();
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![0];
    }
    // Shift every symbol by 1 and append a unique minimum sentinel `0`, so
    // suffix comparison matches slice comparison on `text`.
    let mut padded = Vec::with_capacity(n + 1);
    padded.extend(text.iter().map(|&value| value + 1));
    padded.push(0);
    let mut sa = sa_is(&padded, alphabet + 1);
    // `sa[0]` is always `n` (the sentinel suffix); remove it in place.
    sa.remove(0);
    sa
}

/// Computes the suffix array of `s`, where `s` ends with a unique minimum
/// sentinel `0` and every symbol is less than `alphabet`.
fn sa_is(s: &[u32], alphabet: usize) -> Vec<u32> {
    let n = s.len();
    if n <= 2 {
        return if n == 2 { vec![1, 0] } else { vec![0] };
    }
    let is_s = classify_s_types(s);
    let sizes = bucket_sizes(s, alphabet);
    let mut cursors = vec![0_u32; alphabet];
    let mut sa = vec![EMPTY; n];

    // Step 1: place all LMS suffixes at the ends of their buckets and induce.
    fill_tails(&sizes, &mut cursors);
    let mut lms_count = 0_usize;
    for (index, &symbol) in s.iter().enumerate().skip(1) {
        if is_lms(&is_s, index) {
            let bucket = symbol as usize;
            cursors[bucket] -= 1;
            sa[cursors[bucket] as usize] = to_u32(index);
            lms_count += 1;
        }
    }
    induce_sort(s, &mut sa, &is_s, &sizes, &mut cursors);

    // Step 2: compact sorted LMS suffixes and assign names to LMS substrings.
    let (reduced_s, reduced_alphabet) = name_lms(s, &is_s, &mut sa, lms_count);

    // Step 3: sort the reduced string (directly if all names are unique).
    let reduced_sa = if reduced_alphabet == lms_count {
        let mut order = vec![0_u32; lms_count];
        for (index, &name) in reduced_s.iter().enumerate() {
            order[name as usize] = to_u32(index);
        }
        order
    } else {
        sa_is(&reduced_s, reduced_alphabet)
    };

    // Step 4: map sorted LMS suffixes back to `s` and run the final induction.
    let lms_positions: Vec<u32> = (1..n)
        .filter(|&index| is_lms(&is_s, index))
        .map(to_u32)
        .collect();
    sa.fill(EMPTY);
    fill_tails(&sizes, &mut cursors);
    for &lms_index in reduced_sa.iter().rev() {
        let pos = lms_positions[lms_index as usize];
        let bucket = s[pos as usize] as usize;
        cursors[bucket] -= 1;
        sa[cursors[bucket] as usize] = pos;
    }
    induce_sort(s, &mut sa, &is_s, &sizes, &mut cursors);
    sa
}

/// Classifies each position of `s` as S-type (`true`) or L-type (`false`).
fn classify_s_types(s: &[u32]) -> Vec<bool> {
    let n = s.len();
    let mut is_s = vec![false; n];
    is_s[n - 1] = true;
    for index in (0..n - 1).rev() {
        is_s[index] = s[index] < s[index + 1] || (s[index] == s[index + 1] && is_s[index + 1]);
    }
    is_s
}

/// True when `index` is a left-most S-type position.
fn is_lms(is_s: &[bool], index: usize) -> bool {
    index > 0 && is_s[index] && !is_s[index - 1]
}

fn bucket_sizes(s: &[u32], alphabet: usize) -> Vec<u32> {
    let mut sizes = vec![0_u32; alphabet];
    for &symbol in s {
        sizes[symbol as usize] += 1;
    }
    sizes
}

fn fill_heads(sizes: &[u32], cursors: &mut [u32]) {
    let mut offset = 0_u32;
    for (cursor, &size) in cursors.iter_mut().zip(sizes) {
        *cursor = offset;
        offset += size;
    }
}

fn fill_tails(sizes: &[u32], cursors: &mut [u32]) {
    let mut offset = 0_u32;
    for (cursor, &size) in cursors.iter_mut().zip(sizes) {
        offset += size;
        *cursor = offset;
    }
}

/// Induces L-type suffixes left-to-right, then S-type suffixes right-to-left.
fn induce_sort(s: &[u32], sa: &mut [u32], is_s: &[bool], sizes: &[u32], cursors: &mut [u32]) {
    let n = s.len();
    fill_heads(sizes, cursors);
    for index in 0..n {
        let pos = sa[index];
        if pos != EMPTY && pos > 0 {
            let prev = pos as usize - 1;
            if !is_s[prev] {
                let bucket = s[prev] as usize;
                sa[cursors[bucket] as usize] = to_u32(prev);
                cursors[bucket] += 1;
            }
        }
    }
    fill_tails(sizes, cursors);
    for index in (0..n).rev() {
        let pos = sa[index];
        if pos != EMPTY && pos > 0 {
            let prev = pos as usize - 1;
            if is_s[prev] {
                let bucket = s[prev] as usize;
                cursors[bucket] -= 1;
                sa[cursors[bucket] as usize] = to_u32(prev);
            }
        }
    }
}

/// True when the LMS substrings starting at `a` and `b` are identical.
fn lms_equal(s: &[u32], is_s: &[bool], a: usize, b: usize) -> bool {
    let n = s.len();
    let mut offset = 0_usize;
    while a + offset < n && b + offset < n {
        if s[a + offset] != s[b + offset] || is_s[a + offset] != is_s[b + offset] {
            return false;
        }
        if offset > 0 && (is_lms(is_s, a + offset) || is_lms(is_s, b + offset)) {
            return is_lms(is_s, a + offset) && is_lms(is_s, b + offset);
        }
        offset += 1;
    }
    false
}

/// Compacts sorted LMS positions into `sa[..lms_count]` and builds the reduced
/// string of LMS substring names in text order.
fn name_lms(s: &[u32], is_s: &[bool], sa: &mut [u32], lms_count: usize) -> (Vec<u32>, usize) {
    let n = s.len();
    let mut write = 0_usize;
    for read in 0..n {
        let pos = sa[read];
        if is_lms(is_s, pos as usize) {
            sa[write] = pos;
            write += 1;
        }
    }
    sa[lms_count..].fill(EMPTY);
    let mut name = 0_u32;
    let mut prev = sa[0] as usize;
    sa[lms_count + (prev / 2)] = 0;
    for index in 1..lms_count {
        let curr = sa[index] as usize;
        if !lms_equal(s, is_s, prev, curr) {
            name += 1;
        }
        sa[lms_count + (curr / 2)] = name;
        prev = curr;
    }
    let mut reduced_s = Vec::with_capacity(lms_count);
    for &entry in &sa[lms_count..] {
        if entry != EMPTY {
            reduced_s.push(entry);
        }
    }
    (reduced_s, name as usize + 1)
}

fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// The LCP array: `lcp[i]` is the length of the common prefix of the suffixes
/// at `order[i - 1]` and `order[i]`. `lcp[0]` is 0.
pub fn lcp_array(text: &[u32], order: &[u32]) -> Vec<u32> {
    let n = text.len();
    let mut rank = vec![0_u32; n];
    for (index, &start) in order.iter().enumerate() {
        rank[start as usize] = to_u32(index);
    }
    let mut lcp = vec![0_u32; n];
    let mut common = 0_usize;
    for start in 0..n {
        let pos = rank[start] as usize;
        if pos == 0 {
            common = 0;
            continue;
        }
        let other = order[pos - 1] as usize;
        while start + common < n
            && other + common < n
            && text[start + common] == text[other + common]
        {
            common += 1;
        }
        lcp[pos] = to_u32(common);
        common = common.saturating_sub(1);
    }
    lcp
}

/// A repeat: the length of the common prefix and the suffix array range of the
/// suffixes that share it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interval {
    /// The length of the repeat.
    pub length: u32,
    /// The first index in the suffix array.
    pub first: usize,
    /// The last index in the suffix array.
    pub last: usize,
}

/// Each LCP interval with a length of at least `min_length`. An interval whose
/// suffixes all follow the same value is left out: the interval one value
/// earlier holds the same repeat with one more value. A repeat comes before
/// each shorter repeat that it starts with.
pub fn intervals(text: &[u32], order: &[u32], lcp: &[u32], min_length: u32) -> Vec<Interval> {
    let n = order.len();
    let changes = left_changes(text, order);
    let mut found = Vec::new();
    let mut stack: Vec<(u32, usize)> = vec![(0, 0)];
    for index in 1..=n {
        let current = if index < n { lcp[index] } else { 0 };
        let mut first = index - 1;
        while let Some(&(length, start)) = stack.last() {
            if current >= length {
                break;
            }
            stack.pop();
            // The suffixes do not all follow the same value.
            if length >= min_length && changes[index - 1] > changes[start] {
                found.push(Interval {
                    length,
                    first: start,
                    last: index - 1,
                });
            }
            first = start;
        }
        if stack.last().is_none_or(|&(length, _)| current > length) {
            stack.push((current, first));
        }
    }
    found
}

/// For each index `i` of the suffix array, the number of indexes `j` in
/// `1..=i` where the value before suffix `j` differs from the value before
/// suffix `j - 1`. The start of the text has no value before it, which differs
/// from each value. So the suffixes of `first..=last` all follow the same value
/// exactly when `changes[last] == changes[first]`, and the check takes constant
/// time for each interval.
fn left_changes(text: &[u32], order: &[u32]) -> Vec<u32> {
    let before = |index: usize| (order[index] as usize).checked_sub(1).map(|at| text[at]);
    let mut changes = vec![0_u32; order.len()];
    for index in 1..order.len() {
        changes[index] = changes[index - 1] + u32::from(before(index) != before(index - 1));
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn naive(text: &[u32]) -> Vec<u32> {
        let mut order: Vec<u32> = (0..to_u32(text.len())).collect();
        order.sort_by(|&a, &b| text[a as usize..].cmp(&text[b as usize..]));
        order
    }

    #[test]
    fn suffix_array_matches_a_plain_sort() {
        let cases: [&[u32]; 8] = [
            &[],
            &[0],
            &[1, 0],
            &[1, 0, 2, 1, 0, 2, 1, 0],
            &[0, 0, 0, 0, 0],
            &[3, 2, 1, 0],
            &[0, 1, 2, 3, 4],
            &[2, 1, 2, 1, 2, 1, 3, 2, 1, 2, 1, 0],
        ];
        for text in cases {
            assert_eq!(suffix_array(text, 5), naive(text), "{text:?}");
        }
        let long: Vec<u32> = (0..500).map(|i| (i * 7 + i / 13) % 5).collect();
        assert_eq!(suffix_array(&long, 5), naive(&long));
        // Deterministic pseudo-random sequences across alphabet sizes and lengths.
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        for (len, alphabet) in [(17, 2), (64, 3), (200, 4), (350, 16), (400, 100)] {
            let mut text = Vec::with_capacity(len);
            for _ in 0..len {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1);
                text.push(((state >> 32) as u32) % alphabet);
            }
            assert_eq!(
                suffix_array(&text, alphabet as usize),
                naive(&text),
                "len={len} alphabet={alphabet}"
            );
        }
    }

    #[test]
    fn lcp_is_the_common_prefix_of_neighbors() {
        let text = [1, 0, 2, 1, 0, 2, 3];
        let order = suffix_array(&text, 4);
        let lcp = lcp_array(&text, &order);
        for index in 1..order.len() {
            let a = &text[order[index - 1] as usize..];
            let b = &text[order[index] as usize..];
            let common = a.iter().zip(b).take_while(|(x, y)| x == y).count();
            assert_eq!(lcp[index] as usize, common);
        }
    }

    #[test]
    fn intervals_give_the_maximal_repeats_only() {
        // `1 2 3 4` repeats twice, with unique values around it.
        let text = [5, 1, 2, 3, 4, 6, 1, 2, 3, 4, 7];
        let order = suffix_array(&text, 8);
        let lcp = lcp_array(&text, &order);
        let found = intervals(&text, &order, &lcp, 2);
        assert_eq!(found.len(), 1, "{found:?}");
        let mut starts: Vec<u32> = order[found[0].first..=found[0].last].to_vec();
        starts.sort_unstable();
        assert_eq!((found[0].length, starts), (4, vec![1, 6]));
    }
}
