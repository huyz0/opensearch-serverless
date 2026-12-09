//! Field-name patterns shared by the node that checks a request and the
//! reader that checks it against a mapping: `*` any run, `?` one character,
//! dotted paths.

/// Whether `pattern` matches all of `text`. Iterative, at most
/// pattern x text steps, no recursion.
// ARITH: indices into the two slices, each stepped by one and bounded by their lengths.
#[allow(clippy::arithmetic_side_effects)]
#[must_use]
pub fn glob(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(&c) if c == b'?' || c == text[t] => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    p = sp + 1;
                    t = st + 1;
                    star = Some((sp, st + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

/// Whether some text longer than `prefix` and starting with it matches
/// `pattern`: the pattern's states are followed over `prefix`, and any state
/// before its end can take one more character.
// ARITH: positions in the pattern, bounded by its length; at most pattern x prefix steps.
#[allow(clippy::arithmetic_side_effects)]
#[must_use]
pub fn extends(pattern: &[u8], prefix: &[u8]) -> bool {
    // ALLOC: one flag a pattern position, at most the pattern's length.
    let mut now = vec![false; pattern.len() + 1];
    let close = |states: &mut Vec<bool>| {
        for p in 0..pattern.len() {
            if states[p] && pattern[p] == b'*' {
                states[p + 1] = true;
            }
        }
    };
    now[0] = true;
    close(&mut now);
    for &c in prefix {
        // ALLOC: as above.
        let mut next = vec![false; pattern.len() + 1];
        for p in 0..pattern.len() {
            if !now[p] {
                continue;
            }
            match pattern[p] {
                b'*' => next[p] = true,
                b'?' => next[p + 1] = true,
                lit if lit == c => next[p + 1] = true,
                _ => {}
            }
        }
        close(&mut next);
        now = next;
    }
    now.iter().take(pattern.len()).any(|s| *s)
}

/// Whether a field pattern `field` (plain or with wildcards) covers `path`:
/// matches it or a parent path of it.
#[must_use]
pub fn covers(field: &str, path: &str) -> bool {
    glob(field.as_bytes(), path.as_bytes())
        || path.match_indices('.').any(|(i, _)| {
            path.get(..i)
                .is_some_and(|parent| glob(field.as_bytes(), parent.as_bytes()))
        })
}

/// Whether `name` is `field`, a parent path of it, a child path of it, or a
/// wildcard that could stand for any of those. `field` may hold wildcards
/// (then a wildcard `name` is always a hit: two patterns are refused).
#[must_use]
pub fn names(field: &str, name: &str) -> bool {
    let wild = name.contains(['*', '?']);
    if field.contains(['*', '?']) {
        return wild
            || glob(field.as_bytes(), name.as_bytes())
            || extends(field.as_bytes(), format!("{name}.").as_bytes())
            || covers(field, name);
    }
    name == field
        || name.strip_prefix(field).is_some_and(|r| r.starts_with('.'))
        || field.strip_prefix(name).is_some_and(|r| r.starts_with('.'))
        || (wild
            && (glob(name.as_bytes(), field.as_bytes())
                || glob(name.as_bytes(), format!("{field}.x").as_bytes())))
}

/// Whether the path `path` is shown by an include list (`include` empty: all)
/// less an exclude list.
#[must_use]
pub fn visible(include: &[String], exclude: &[String], path: &str) -> bool {
    (include.is_empty() || include.iter().any(|i| covers(i, path)))
        && !exclude.iter().any(|e| covers(e, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_matches_runs_and_single_characters() {
        assert!(glob(b"a*c", b"abbc"));
        assert!(glob(b"a?c", b"abc"));
        assert!(!glob(b"a?c", b"ac"));
        assert!(glob(b"*", b""));
    }

    #[test]
    fn extends_finds_a_path_below_a_prefix() {
        assert!(extends(b"a.*.c", b"a."));
        assert!(extends(b"a.*.c", b"a.b."));
        assert!(!extends(b"a?", b"a."));
        assert!(!extends(b"a.*.c", b"b."));
    }

    #[test]
    fn an_include_covers_its_children_and_an_exclude_its_children_too() {
        let inc = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(visible(&inc(&["addr"]), &[], "addr.city"));
        assert!(visible(&inc(&["a*"]), &[], "abc.d"));
        assert!(!visible(&inc(&["addr"]), &[], "name"));
        assert!(visible(&[], &inc(&["secret"]), "name"));
        assert!(!visible(&[], &inc(&["secret"]), "secret.x"));
        assert!(!visible(&inc(&["addr"]), &inc(&["addr.zip"]), "addr.zip"));
        assert!(visible(&inc(&["addr"]), &inc(&["addr.zip"]), "addr.city"));
    }

    #[test]
    fn names_links_parents_children_and_patterns() {
        assert!(names("a.b", "a"));
        assert!(names("a.b", "a.b.c"));
        assert!(!names("a.b", "a.c"));
        assert!(names("a.*.c", "a.b"));
        assert!(!names("a?", "a"));
    }
}
