//! Turns "the field now holds this text" from the keyboard into the smallest edit.

use std::ops::Range;

/// The UTF-16 range of `old` to replace, and the range of `new` to put there. `None` if equal.
/// Never splits a surrogate pair.
pub fn diff(old: &[u16], new: &[u16]) -> Option<(Range<usize>, Range<usize>)> {
    if old == new {
        return None;
    }
    let mut prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    if prefix > 0 && is_high_surrogate(old[prefix - 1]) {
        prefix -= 1;
    }
    let mut suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    if suffix > 0 && is_low_surrogate(old[old.len() - suffix]) {
        suffix -= 1;
    }
    Some((prefix..old.len() - suffix, prefix..new.len() - suffix))
}

fn is_high_surrogate(unit: u16) -> bool {
    (0xD800..0xDC00).contains(&unit)
}

fn is_low_surrogate(unit: u16) -> bool {
    (0xDC00..0xE000).contains(&unit)
}

#[cfg(test)]
mod tests {
    use super::diff;

    fn check(old: &str, new: &str) -> Option<(std::ops::Range<usize>, String)> {
        let old: Vec<u16> = old.encode_utf16().collect();
        let new: Vec<u16> = new.encode_utf16().collect();
        diff(&old, &new).map(|(range, with)| {
            let mut result = old.clone();
            result.splice(range.clone(), new[with.clone()].iter().copied());
            assert_eq!(result, new);
            // a lone surrogate would panic here
            (range, String::from_utf16(&new[with]).unwrap())
        })
    }

    #[test]
    fn finds_the_smallest_edit() {
        assert_eq!(check("abc", "abc"), None);
        assert_eq!(check("", "é"), Some((0..0, "é".into())));
        assert_eq!(check("aa", "aaa"), Some((2..2, "a".into())));
        assert_eq!(
            check("hello world", "hello, world"),
            Some((5..5, ",".into()))
        );
        assert_eq!(check("bonjour", "bon"), Some((3..7, "".into())));
    }

    #[test]
    fn keeps_surrogate_pairs_whole() {
        // 😀 and 😁 share their high surrogate; 😀 and 🨀 share their low one
        assert_eq!(check("a😀", "a😁"), Some((1..3, "😁".into())));
        assert_eq!(check("😀b", "🨀b"), Some((0..2, "🨀".into())));
    }
}
