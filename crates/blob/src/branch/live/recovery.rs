//! The permanently reserved branch name is the idempotency key within a deployment.
use super::*;

pub(super) type Requests = std::collections::BTreeMap<String, (bool, String)>;

pub(super) fn decode(requests: &mut Requests, record: &str) -> BlobResult<()> {
    let (name, rest) = record.split_once(':').ok_or(BAD)?;
    let (global, index) = rest.split_once(':').ok_or(BAD)?;
    root(name)?;
    // ALLOC: names and scopes fit the bounded register.
    if (!index.is_empty() && !valid(index))
        || requests
            .insert(
                // ALLOC: the name and scope fit the bounded control register.
                name.to_owned(),
                (global.parse().map_err(|_| BAD)?, index.to_owned()),
            )
            .is_some()
    {
        return Err(BAD);
    }
    Ok(())
}

impl Control {
    pub(super) fn recovery_time(&self) -> u64 {
        if self
            .requests
            .keys()
            .any(|name| !self.pins.contains_key(name))
        {
            self.pending.as_ref().map_or(1, |r| r.expires.max(1))
        } else {
            0
        }
    }
}
/// Lifecycle information from a single catalog generation.
pub struct BranchStatus<'a> {
    /// Permanently reserved deployment name.
    pub name: &'a str,
    /// Empty for a whole-cluster branch.
    pub index: &'a str,
    /// Creating, active, retiring or retired.
    pub phase: &'static str,
    /// Registered storage mounts that still protect the pin.
    pub mounts: usize,
    /// Absolute Unix seconds, or zero for no scheduled expiration.
    pub expires: u64,
    /// Whether the automatic purge has finished its final page.
    pub purged: bool,
}
/// How full the branch registry is. Every branch name ever created stays in
/// it, retired or not, so a source can create only so many branches in its
/// lifetime; see the runbook's capacity section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegistryUsage {
    /// Bytes the registry holds, with the room kept for its cursors to grow.
    pub used: usize,
    /// The most it may hold; a create past it fails with "branch registry full".
    pub limit: usize,
    /// Names held by retired branches, which are never removed.
    pub retired: usize,
}
impl LiveStore {
    /// How full the branch registry of the source at `base` is.
    ///
    /// # Errors
    /// Invalid base, unreadable or malformed registry.
    pub fn registry_usage_at(store: &dyn BlobStore, base: &str) -> BlobResult<RegistryUsage> {
        validate(base, None)?;
        // ALLOC: one validated prefix and fixed catalog suffix.
        let marker = [base, "branch-live-v1"].concat();
        let state = Control::load(store, &marker)?;
        let (used, limit) = state.usage()?;
        let retired = state.pins.values().filter(|(cut, _)| cut.is_none()).count();
        Ok(RegistryUsage {
            used,
            limit,
            retired,
        })
    }
    /// Whether opening the source discovered unfinished work due for retry.
    #[must_use]
    pub fn recovery_due(&self) -> bool {
        let due = self.recovery_due.load(Ordering::Acquire);
        due != 0 && logical::now().is_ok_and(|now| now >= due)
    }
    /// Enable durable, name-bound retries on this logical source handle.
    #[must_use]
    pub fn recoverable(mut self) -> Self {
        self.recoverable = true;
        self
    }

    /// Check a retry against a committed logical cut when its original
    /// checkpoint peer is unavailable. Never change or create a reservation.
    ///
    /// # Errors
    /// Invalid names, a failed clock or an unreadable catalog.
    pub fn completed(&self, name: &str, index: Option<&str>, global: bool) -> BlobResult<bool> {
        root(name)?;
        validate(self.base(), index)?;
        let state = self.catalog.control()?;
        let now = logical::now()?;
        Ok(state
            .requests
            .get(name)
            .is_some_and(|(mode, scope)| *mode == global && scope == index.unwrap_or_default())
            && matches!(state.pins.get(name), Some((Some(_), _)))
            && state.lifetimes.get(name).is_some_and(|l| l.open(now)))
    }
    /// Visit durable creations without a committed checkpoint.
    /// The boolean requires a fresh authenticated global peer round.
    ///
    /// # Errors
    /// Returns errors reading the bounded control register or from the visitor.
    pub fn unfinished(
        &self,
        mut visit: impl FnMut(&str, Option<&str>, bool) -> BlobResult<()>,
    ) -> BlobResult<()> {
        let state = self.catalog.control()?;
        self.recovery_due
            .store(state.recovery_time(), Ordering::Release);
        let work = state
            .requests
            .iter()
            .filter(|(n, _)| !state.pins.contains_key(*n));
        let total = work.clone().count();
        if total == 0 {
            return Ok(());
        }
        // Rotate even if the visitor fails or consumes its whole retry budget.
        let offset = self
            .recovery_offset
            .fetch_add(1, Ordering::Relaxed)
            .checked_rem(total)
            .ok_or(BAD)?;
        for (name, (global, index)) in work.cycle().skip(offset).take(total) {
            visit(name, (!index.is_empty()).then_some(index.as_str()), *global)?;
        }
        Ok(())
    }
    /// Visit branch states in name order, including abandoned captures.
    ///
    /// # Errors
    /// Returns errors reading the control register.
    pub fn branch_status(&self, mut visit: impl FnMut(&str, &str, &str)) -> BlobResult<()> {
        Self::visit_status(&self.catalog.control()?, None, usize::MAX, |s| {
            visit(s.name, s.index, s.phase)
        })
        .map(|_| ())
    }
    /// Visit up to 128 branch states in name order after the given name.
    /// Returns true when another page exists. Pass the last name to continue.
    ///
    /// # Errors
    /// Returns catalog errors or an invalid page size.
    pub fn status_page(
        &self,
        after: Option<&str>,
        limit: usize,
        visit: impl FnMut(BranchStatus<'_>),
    ) -> BlobResult<bool> {
        if !(1..=128).contains(&limit) {
            return Err(INVALID);
        }
        if let Some(name) = after {
            root(name)?;
        }
        Self::visit_status(&self.catalog.control()?, after, limit, visit)
    }
    /// Read the next 128 branch names directly from the source register.
    /// No journal discovery is needed. Returns true when more names remain.
    ///
    /// # Errors
    /// Invalid prefix or continuation, missing catalog or failed register read.
    pub fn status_at(
        store: &dyn BlobStore,
        base: &str,
        after: Option<&str>,
        visit: impl FnMut(BranchStatus<'_>),
    ) -> BlobResult<bool> {
        validate(base, None)?;
        if let Some(name) = after {
            root(name)?;
        }
        // ALLOC: one validated prefix and fixed catalog suffix.
        let marker = [base, "branch-live-v1"].concat();
        Self::visit_status(&Control::load(store, &marker)?, after, 128, visit)
    }
    fn visit_status(
        state: &Control,
        after: Option<&str>,
        limit: usize,
        mut visit: impl FnMut(BranchStatus<'_>),
    ) -> BlobResult<bool> {
        let now = logical::now()?;
        // ALLOC: borrowed keys from one bounded register.
        let names: std::collections::BTreeSet<_> =
            state.pins.keys().chain(state.requests.keys()).collect();
        for (i, name) in names
            .into_iter()
            .filter(|n| after.is_none_or(|a| n.as_str() > a))
            .enumerate()
        {
            if i >= limit {
                return Ok(true);
            }
            let life = state.lifetimes.get(name);
            let (index, phase) = if let Some((cut, index)) = state.pins.get(name) {
                (
                    index,
                    if cut.is_none() {
                        "retired"
                    } else if life.is_some_and(|l| !l.open(now)) {
                        "retiring"
                    } else {
                        "active"
                    },
                )
            } else {
                (&state.requests.get(name).ok_or(BAD)?.1, "creating")
            };
            visit(BranchStatus {
                name,
                index,
                phase,
                mounts: life.map_or(0, |l| l.sessions.len()),
                expires: life.map_or(0, |l| l.until / 1_000_000_000),
                purged: life.is_some_and(|l| l.purged),
            });
        }
        Ok(false)
    }
}

/// Bounded summary of the source's access barrier.
pub struct AccessStatus {
    /// Generation observed by the administrator. Changes invalidate offline recovery.
    pub generation: u64,
    /// Open, draining outstanding registrations, or held by an exclusive writer.
    pub phase: &'static str,
    /// Outstanding registration IDs, including delayed releases.
    pub registrations: usize,
    /// Whether new grants use individual derived keys.
    pub overflow: bool,
}

impl LiveStore {
    /// Open the administrative access register without discovering writer journals.
    ///
    /// # Errors
    /// Invalid prefix or unavailable deployment marker.
    pub fn access_at(store: Arc<dyn BlobStore>, base: &str) -> BlobResult<Access> {
        validate(base, None)?;
        // ALLOC: one validated deployment prefix plus a fixed suffix.
        let marker = [base, "branch-live-v1"].concat();
        let state = Control::load(store.as_ref(), &marker)?;
        // ALLOC: one 32-byte deployment identifier per administrative handle.
        Ok(Access::new(store, &marker, state.id.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_usage_counts_bytes_and_retired_names() {
        let e = Arc::new(crate::Emulator::new(32 << 20, 83));
        LiveStore::initialize_logical(&*e, "main/").unwrap();
        let source = LiveStore::open(e.clone(), "main/").unwrap();
        let empty = LiveStore::registry_usage_at(&*e, "main/").unwrap();
        assert_eq!((empty.limit, empty.retired), (CONTROL_LIMIT, 0));
        source.fork("dev", None, |_| panic!()).unwrap();
        let live = LiveStore::registry_usage_at(&*e, "main/").unwrap();
        assert!(live.used > empty.used, "a branch takes registry bytes");
        assert_eq!(live.retired, 0);
        source.retire("dev").unwrap();
        let retired = LiveStore::registry_usage_at(&*e, "main/").unwrap();
        assert_eq!(retired.retired, 1);
        assert!(
            retired.used >= empty.used.saturating_add(3),
            "the name stays reserved"
        );
        assert!(LiveStore::registry_usage_at(&*e, "bad").is_err());
    }
}
