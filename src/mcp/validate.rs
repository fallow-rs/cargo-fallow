//! Actionable validation, blank-scope stripping, and nearest-name suggestions
//! for MCP tools and resources.

use serde_json::{Map, Value};

/// Optional scope parameters whose blank or whitespace-only string values are
/// stripped before building CLI flags.
const BLANK_SCOPE_PARAMS: [&str; 4] = ["changed_since", "base", "baseline", "in_diff"];

/// Word-affinity scoring constants.
const WORD_WEIGHT: i64 = 8;
const PARTIAL_WORD_WEIGHT: i64 = 5;
const MIN_PARTIAL_PREFIX: usize = 3;
const SUBSTRING_WEIGHT: i64 = 4;
const EXTRA_WORD_PENALTY: i64 = 4;
const MIN_AFFINITY: usize = WORD_WEIGHT as usize;

/// Removes blank or whitespace-only string values for optional scope
/// parameters (`changed_since`, `base`, `baseline`, `in_diff`).
pub fn strip_blank_scopes(arguments: &Map<String, Value>) -> Map<String, Value> {
    let mut cleaned = Map::with_capacity(arguments.len());
    for (key, value) in arguments {
        let is_blank_scope = BLANK_SCOPE_PARAMS.contains(&key.as_str())
            && value.as_str().is_some_and(|text| text.trim().is_empty());
        if !is_blank_scope {
            cleaned.insert(key.clone(), value.clone());
        }
    }
    cleaned
}

/// Computes the Levenshtein edit distance between two ASCII or UTF-8 strings.
pub fn levenshtein(left: &str, right: &str) -> usize {
    let right_chars: Vec<char> = right.chars().collect();
    let mut prev: Vec<usize> = (0..=right_chars.len()).collect();
    let mut curr = vec![0; right_chars.len() + 1];

    for (i, left_ch) in left.chars().enumerate() {
        curr[0] = i + 1;
        for (j, &right_ch) in right_chars.iter().enumerate() {
            let cost = usize::from(left_ch != right_ch);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[right_chars.len()]
}

/// Returns up to `max` candidate names closest to `token`, ranked best first.
///
/// Combines word-aligned affinity (catching abbreviations and hyphen/underscore
/// variants) with a Levenshtein typo fallback.
pub fn nearest_names<'a, I>(token: &str, candidates: I, max: usize) -> Vec<&'a str>
where
    I: IntoIterator<Item = &'a str> + Clone,
{
    let normalized = token.trim().to_ascii_lowercase();
    if normalized.is_empty() || max == 0 {
        return Vec::new();
    }

    let mut scored: Vec<(usize, &'a str)> = candidates
        .clone()
        .into_iter()
        .filter_map(|candidate| {
            let score = name_affinity(candidate, &normalized);
            (score >= MIN_AFFINITY).then_some((score, candidate))
        })
        .collect();

    if !scored.is_empty() {
        scored.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(right.1)));
        return scored
            .into_iter()
            .take(max)
            .map(|(_, candidate)| candidate)
            .collect();
    }

    let max_distance = if normalized.chars().count() >= 6 {
        3
    } else {
        2
    };
    let mut by_edit: Vec<(usize, &'a str)> = candidates
        .into_iter()
        .filter_map(|candidate| {
            let distance = levenshtein(&normalized, &candidate.to_ascii_lowercase());
            (distance > 0 && distance <= max_distance).then_some((distance, candidate))
        })
        .collect();
    by_edit.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(right.1)));
    by_edit
        .into_iter()
        .take(max)
        .map(|(_, candidate)| candidate)
        .collect()
}

/// Formats a `" Did you mean ...?"` suffix when suggestions exist.
pub fn did_you_mean(token: &str, candidates: &[&str], max: usize) -> String {
    let suggestions = nearest_names(token, candidates.iter().copied(), max);
    if suggestions.is_empty() {
        return String::new();
    }
    let joined = suggestions
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(" Did you mean {joined}?")
}

fn name_affinity(known: &str, normalized_token: &str) -> usize {
    let known_lower = known.to_ascii_lowercase();
    let token_words: Vec<&str> = split_name(normalized_token).collect();
    let mut score = 0_i64;
    for word in split_name(&known_lower) {
        score += if token_words.contains(&word) {
            WORD_WEIGHT
        } else if token_words
            .iter()
            .any(|candidate| shared_prefix(word, candidate) >= MIN_PARTIAL_PREFIX)
        {
            PARTIAL_WORD_WEIGHT
        } else {
            -EXTRA_WORD_PENALTY
        };
    }
    if known_lower.contains(normalized_token) || normalized_token.contains(&known_lower) {
        score += SUBSTRING_WEIGHT;
    }
    usize::try_from(score.max(0)).unwrap_or(0)
}

fn split_name(name: &str) -> impl Iterator<Item = &str> {
    name.split(['-', '_', '/', ':'])
        .filter(|word| !word.is_empty())
}

fn shared_prefix(left: &str, right: &str) -> usize {
    left.bytes()
        .zip(right.bytes())
        .take_while(|(left, right)| left == right)
        .count()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn blank_scope_values_are_stripped() {
        let input = json!({
            "changed_since": "   ",
            "base": "",
            "baseline": "\t",
            "in_diff": " \n ",
            "packages": ["demo"],
        });
        let empty = Map::new();
        let cleaned = strip_blank_scopes(input.as_object().unwrap_or(&empty));
        assert_eq!(cleaned.len(), 1);
        assert!(cleaned.contains_key("packages"));
    }

    #[test]
    fn nearest_names_handles_typos_and_word_matches() {
        let tools = [
            "analyze",
            "audit",
            "inspect",
            "trace",
            "guard",
            "explain",
            "security",
            "mutation",
            "similar_code",
            "project",
            "fix_preview",
            "fix_apply",
        ];
        assert_eq!(nearest_names("analyz", tools, 2), vec!["analyze"]);
        assert_eq!(nearest_names("fix_prev", tools, 2), vec!["fix_preview"]);
        assert_eq!(nearest_names("similar", tools, 2), vec!["similar_code"]);
        assert_eq!(nearest_names("zzzzzz", tools, 2), Vec::<&str>::new());
    }

    #[test]
    fn levenshtein_computes_expected_distances() {
        assert_eq!(levenshtein("audit", "audit"), 0);
        assert_eq!(levenshtein("audtx", "audit"), 2);
        assert_eq!(levenshtein("plan", "plain"), 1);
    }
}
