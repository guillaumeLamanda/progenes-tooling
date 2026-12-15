//! Fuzzy filter over row search texts (`nucleo-matcher`).

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

/// Indices of `haystacks` matching `query`.
///
/// A blank query keeps every index in its original order. Otherwise only
/// matching indices are kept, best score first, ties in original order.
/// Case is smart (an uppercase letter makes the query case-sensitive) and
/// the fzf-like syntax of `nucleo` applies (`^prefix`, `suffix$`, `'exact`,
/// `!negation`, space-separated atoms all required).
#[must_use]
pub fn filter_indices<S: AsRef<str>>(query: &str, haystacks: &[S]) -> Vec<usize> {
    if query.trim().is_empty() {
        return (0..haystacks.len()).collect();
    }
    let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut buf = Vec::new();
    let mut scored: Vec<(u32, usize)> = haystacks
        .iter()
        .enumerate()
        .filter_map(|(i, text)| {
            pattern
                .score(Utf32Str::new(text.as_ref(), &mut buf), &mut matcher)
                .map(|score| (score, i))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, i)| i).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: [&str; 5] = [
        "feature/login-page",
        "fix/logout",
        "main",
        "feature/billing",
        "chore/deps",
    ];

    #[test]
    fn blank_query_keeps_everything_in_order() {
        assert_eq!(filter_indices("", &NAMES), vec![0, 1, 2, 3, 4]);
        assert_eq!(filter_indices("   ", &NAMES), vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn keeps_matches_only() {
        let got = filter_indices("feature", &NAMES);
        assert_eq!(got, vec![0, 3]);
        assert_eq!(filter_indices("zzz", &NAMES), Vec::<usize>::new());
    }

    #[test]
    fn sorts_by_score_then_original_order() {
        // "log" is contiguous in both "login" and "logout"; equal scores keep
        // the original order.
        let got = filter_indices("log", &NAMES);
        assert_eq!(got, vec![0, 1]);
        // An exact contiguous match ranks above a scattered one.
        let haystacks = ["m-a-i-n-x", "main"];
        assert_eq!(filter_indices("main", &haystacks), vec![1, 0]);
    }

    #[test]
    fn is_fuzzy_and_smart_case() {
        assert_eq!(filter_indices("fblg", &NAMES), vec![3]);
        assert_eq!(filter_indices("MAIN", &NAMES), Vec::<usize>::new());
        assert_eq!(filter_indices("main", &["MAIN"]), vec![0]);
    }
}
