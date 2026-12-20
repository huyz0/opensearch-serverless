//! The order in which a call tells members that it could not reach some.

use oss_state::NodeId;

use crate::state_role::link::Unreached;

/// What a call says to member `id`: the members it could not reach
/// (`down`), and `id`'s place among the members it told so, `id` added
/// at the end of `told` when new. Nothing to say, nothing told.
pub(super) fn hint<'a>(told: &mut Vec<NodeId>, down: &'a [NodeId], id: NodeId) -> Unreached<'a> {
    if down.is_empty() {
        return Unreached::default();
    }
    let at = told.iter().position(|t| *t == id).unwrap_or_else(|| {
        // ALLOC: one entry a member, bounded by `max_hops`.
        told.push(id);
        told.len().saturating_sub(1)
    });
    Unreached {
        ids: down,
        place: u32::try_from(at).unwrap_or(u32::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::hint;

    #[test]
    fn members_are_placed_in_the_order_first_told_and_keep_their_place() {
        let mut told = Vec::new();
        assert_eq!(hint(&mut told, &[], 2).place, 0);
        assert!(told.is_empty());
        let down = [1];
        assert_eq!(hint(&mut told, &down, 3).place, 0);
        assert_eq!(hint(&mut told, &down, 2).place, 1);
        let again = hint(&mut told, &down, 3);
        assert_eq!((again.ids, again.place), (&down[..], 0));
        assert_eq!(told, vec![3, 2]);
    }
}
