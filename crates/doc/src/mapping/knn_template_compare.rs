//! Compare template objects without changing duplicate-key or array priority.

use super::json::Json;

pub(super) fn comparison_bytes(members: &[(String, Json)]) -> usize {
    members
        .len()
        .saturating_mul(size_of::<(usize, &(String, Json))>())
        .saturating_add(
            members
                .iter()
                .map(|(_, v)| value_bytes(v))
                .fold(0, usize::saturating_add),
        )
}

fn value_bytes(value: &Json) -> usize {
    match value {
        Json::Obj(members) => comparison_bytes(members),
        Json::Arr(values) => values
            .iter()
            .map(value_bytes)
            .fold(0, usize::saturating_add),
        _ => 0,
    }
}

pub(super) fn equivalent(a: &[(String, Json)], b: &[(String, Json)]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    // ALLOC: indexed borrowed members across live recursion frames, charged
    // by comparison_bytes before entering. Original indices preserve the
    // relative order of duplicate keys without a stable-sort scratch buffer.
    let mut left: Vec<_> = a.iter().enumerate().collect();
    let mut right: Vec<_> = b.iter().enumerate().collect();
    left.sort_unstable_by(|(ai, (ak, _)), (bi, (bk, _))| ak.cmp(bk).then_with(|| ai.cmp(bi)));
    right.sort_unstable_by(|(ai, (ak, _)), (bi, (bk, _))| ak.cmp(bk).then_with(|| ai.cmp(bi)));
    left.iter()
        .zip(&right)
        .all(|((_, (ak, av)), (_, (bk, bv)))| ak == bk && value_eq(av, bv))
}

fn value_eq(a: &Json, b: &Json) -> bool {
    match (a, b) {
        (Json::Obj(a), Json::Obj(b)) => equivalent(a, b),
        (Json::Arr(a), Json::Arr(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| value_eq(a, b))
        }
        _ => a == b,
    }
}
