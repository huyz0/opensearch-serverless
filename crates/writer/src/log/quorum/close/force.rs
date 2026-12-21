//! When an epoch may close without a seal quorum
//! (docs/specs/ebs-quorum-force-close): only when no write quorum of it can
//! form again. Every write quorum holds the writer's own copy and one peer
//! (ADR 0901 Q2), so it cannot once the writer's own copy answered the seal,
//! or once every replica missing from the seal either answered with another
//! incarnation (its volume was rebuilt: it refuses the fragment's appends)
//! or is named as lost by whoever asked. Silence alone proves nothing: a
//! partition looks the same as a lost disk.

use oss_format::EnsembleFragment;

use super::{Answer, CloseError};

/// Why a close with no answer is refused.
const NO_ANSWER: &str = "no replica answered the seal with the fragment's incarnation, so no entry of the epoch can be read";

/// Why a forced close whose answers hold no entry of the epoch is refused.
pub(super) const HOLDS_NOTHING: &str =
    "the replicas that answered hold no entry of the epoch, so closing would drop it whole";

/// What a forced close is told beyond the seal's answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Force {
    /// Replicas whoever asked knows are gone for good, by node name: their
    /// silence then counts as lost.
    pub lost: Vec<String>,
    /// The writer's own close (docs/specs/ebs-own-force-close): only the
    /// own copy's proof counts, and only from a replica answering with
    /// this incarnation, the journal the writer's process holds; `lost`
    /// then names the replicas whose leases lapsed.
    pub own: Option<[u8; 16]>,
}

/// Why a writer's own close without a seal quorum is refused.
const NO_OWN_COPY: &str =
    "the writer's own copy did not answer the seal with its process's incarnation";

/// `Ok` when an epoch of `fragment`, sealed with `answers` (and `wrong`
/// answering with another incarnation), may close without a seal quorum.
pub(super) fn allowed(
    fragment: &EnsembleFragment,
    writer: &str,
    answers: &[Answer],
    wrong: &[String],
    force: &Force,
) -> Result<(), CloseError> {
    if let Some(own) = force.own {
        // Never a peer's word: a peer survivor's close can lose acked
        // entries, which only an operator may accept.
        if !answers
            .iter()
            .any(|a| a.node == writer && a.incarnation == own)
        {
            // ALLOC: one refusal's reason, once a refused close.
            return Err(CloseError::Refused(format!(
                "{NO_OWN_COPY} ({} answered)",
                answers.len()
            )));
        }
        // Safe already; a peer that is only away, its lease live, is
        // waited for rather than closed past (a rolling restart).
        let away = fragment.replicas.iter().find(|r| {
            let node = r.node_id.as_str();
            node != writer
                && !answers.iter().any(|a| a.node == node)
                && !wrong.iter().any(|w| w == node)
                && !force.lost.iter().any(|l| l == node)
        });
        if let Some(away) = away {
            // ALLOC: one refusal's reason, once a refused close.
            return Err(CloseError::Refused(format!(
                "replica {} did not answer the seal and its lease is live: the close waits for it",
                away.node_id
            )));
        }
        return Ok(());
    }
    if answers.is_empty() {
        // ALLOC: one refusal's reason, once a refused close.
        return Err(CloseError::Refused(NO_ANSWER.to_owned()));
    }
    let answered = |node: &str| answers.iter().any(|a| a.node == node);
    if let Some(named) = force.lost.iter().find(|n| answered(n)) {
        // ALLOC: one refusal's reason, once a refused close.
        return Err(CloseError::Refused(format!(
            "replica {named} was named lost but answered with the fragment's incarnation"
        )));
    }
    if answered(writer) {
        // The writer's own copy is sealed: no write quorum forms again.
        return Ok(());
    }
    for replica in &fragment.replicas {
        let node = replica.node_id.as_str();
        if answered(node) || wrong.iter().any(|w| w == node) || force.lost.iter().any(|l| l == node)
        {
            continue;
        }
        // ALLOC: one refusal's reason, once a refused close.
        return Err(CloseError::Refused(format!(
            "replica {node} did not answer the seal; name it in lost once its disk is known gone"
        )));
    }
    Ok(())
}
