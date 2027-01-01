//! The write block as the index state management runner sets it: the same
//! merge and descriptor swap the settings route makes, without a request.

use oss_doc::mapping::json::{Json, parse as parse_json};

use super::{SettingsService, Target, flat_members, parse, text_of};

impl SettingsService {
    /// Sets (`on`) or lifts the write block of `index`: `index.blocks.write`
    /// through the route's own merge and swap, so a bulk reads it as it reads
    /// one set by a request, and setting what is set writes nothing.
    ///
    /// # Errors
    ///
    /// The reason the block could not be changed: no such index, or the
    /// swap kept losing.
    pub fn set_write_block(&self, index: &str, on: bool) -> Result<(), String> {
        self.set_one(index, &format!(r#"{{"index.blocks.write":{on}}}"#))
    }

    /// Sets (`on`) or lifts both `index.blocks.read` and `index.blocks.write` of `index` in one
    /// settings write, as an ISM `close` or `open` does.
    ///
    /// # Errors
    ///
    /// As [`SettingsService::set_write_block`].
    pub fn set_read_write_blocks(&self, index: &str, on: bool) -> Result<(), String> {
        self.set_one(
            index,
            &format!(r#"{{"index.blocks.read":{on},"index.blocks.write":{on}}}"#),
        )
    }

    /// Sets `index.number_of_replicas` of `index` to `n`, as a request does:
    /// the route refuses any count but 0, and this says so the same way.
    ///
    /// # Errors
    ///
    /// As [`SettingsService::set_write_block`].
    pub fn set_replicas(&self, index: &str, n: u32) -> Result<(), String> {
        self.set_one(index, &format!(r#"{{"index.number_of_replicas":{n}}}"#))
    }

    /// The stored value of the setting `key` (a flat name such as
    /// `index.codec`) of `index`, `None` when it holds none.
    ///
    /// # Errors
    ///
    /// The reason it could not be read: no such index, or settings that do
    /// not parse.
    pub fn index_setting(&self, index: &str, key: &str) -> Result<Option<String>, String> {
        // ALLOC: one buffer of buffer_bytes for the one read, freed with it.
        let mut read = vec![0u8; self.buffer_bytes];
        let held = self
            .descriptors
            .resolve(index, &mut read)
            .map_err(|e| e.to_string())?;
        let Target::Index(record) = held.target else {
            return Err(format!("no such index [{index}]"));
        };
        let Json::Obj(top) = parse_json(record.settings).map_err(|e| e.to_string())? else {
            return Err("the stored settings are not an object".to_owned());
        };
        // ALLOC: the stored settings, bounded by the descriptor.
        let mut flat: Vec<(String, Json)> = Vec::new();
        flat_members(&top, "", &mut flat);
        Ok(flat
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| text_of(value)))
    }

    /// The bytes [`SettingsService::lift_write_block_of`] holds, for the
    /// caller to reserve.
    pub fn lift_bytes(&self) -> usize {
        self.buffer_bytes.saturating_mul(2)
    }

    /// Removes the write block a release created `index` with, and the mark
    /// of a follower's leader (`FOLLOWER_KEY`), while the
    /// name still holds the incarnation `uuid`: true once no block is
    /// stored, false when the name holds no index or another incarnation,
    /// which is left as it is. Each try is one read and one swap on that
    /// read's generation, so a block is never lifted from another
    /// incarnation, and a settings change made meanwhile is kept.
    ///
    /// # Errors
    ///
    /// The store failing, or the swap kept losing.
    pub fn lift_write_block_of(&self, index: &str, uuid: &str) -> Result<bool, String> {
        // The follower mark goes in the same swap: a follower's stop lifts
        // both, and no writer opens before its block is lifted.
        let requested: [super::Setting; 2] = [
            ("index.blocks.write".to_owned(), None),
            (oss_writer::bulk::FOLLOWER_KEY.to_owned(), None),
        ];
        // ALLOC: two buffers of buffer_bytes for the one swap; the caller
        // reserves them.
        let mut read = vec![0u8; self.buffer_bytes];
        let mut write = vec![0u8; self.buffer_bytes];
        for _ in 0..super::ATTEMPTS {
            let held = self
                .descriptors
                .resolve(index, &mut read)
                .map_err(|e| e.to_string())?;
            let Target::Index(record) = held.target else {
                return Ok(false);
            };
            if record.uuid != uuid {
                return Ok(false);
            }
            let Some(text) = super::apply(record.settings, &requested, false)? else {
                return Ok(true);
            };
            let at = oss_meta::HeldAt::of(&record, held.generation);
            let mut next = record.clone();
            next.settings = text.as_bytes();
            next.settings_version = next.settings_version.saturating_add(1);
            if self
                .descriptors
                .update(at, &next, &mut write)
                .map_err(|e| e.to_string())?
                .is_some()
            {
                if let Some(role) = &self.role {
                    role.note_tenancy(index, &crate::writer::tenancy_of(text.as_bytes()));
                }
                return Ok(true);
            }
        }
        Err(format!(
            "the settings of [{index}] kept changing while its write block was lifted"
        ))
    }

    /// One settings body for one index, through the route's merge and swap.
    fn set_one(&self, index: &str, body: &str) -> Result<(), String> {
        let requested =
            parse(Some(body.as_bytes()), &self.registry).map_err(|r| r.reason.to_string())?;
        // ALLOC: two buffers of buffer_bytes for the one swap, freed with it;
        // the runner takes one step at a time.
        let mut read = vec![0u8; self.buffer_bytes];
        let mut write = vec![0u8; self.buffer_bytes];
        let held = self
            .descriptors
            .resolve(index, &mut read)
            .map_err(|e| e.to_string())?;
        if !matches!(held.target, Target::Index(_)) {
            return Err(format!("no such index [{index}]"));
        }
        self.update_one(
            index,
            &requested,
            super::access::Update::Settings(false),
            &mut read,
            &mut write,
        )
        .map_err(|_| format!("the settings of [{index}] could not be written"))
    }
}

/// `settings` without a follower's mark (`FOLLOWER_KEY`) or a slot move's
/// seal (`SLOT_SEALED_KEY` and `SEALED_BY_MOVE_KEY`), for an index a clone or a restore makes from
/// one: only a follow's start and a seal mark an index, and a copy has no
/// follow whose stop, nor a move whose lift, would remove them. Settings
/// that carry no mark come back as they were, and so do settings that do not parse,
/// which no route reads a mark from either; the copy's own checks refuse
/// them.
pub(crate) fn drop_copy_marks(settings: Option<Vec<u8>>) -> Option<Vec<u8>> {
    let bytes = settings?;
    let requested: [super::Setting; 3] = [
        (oss_writer::bulk::FOLLOWER_KEY.to_owned(), None),
        (oss_format::SLOT_SEALED_KEY.to_owned(), None),
        (oss_format::SEALED_BY_MOVE_KEY.to_owned(), None),
    ];
    match super::apply(&bytes, &requested, false) {
        Ok(Some(text)) => Some(text.into_bytes()),
        Ok(None) | Err(_) => Some(bytes),
    }
}

/// `settings`, stored settings text, after `requested`, as a settings
/// update merges them; `None` when nothing changes.
///
/// # Errors
///
/// Stored settings that do not parse.
pub(crate) fn merged(
    settings: &[u8],
    requested: &[super::Setting],
) -> Result<Option<String>, String> {
    super::apply(settings, requested, false)
}

#[cfg(test)]
mod mark_tests {
    use super::drop_copy_marks;

    #[test]
    fn a_copy_of_a_follower_drops_the_mark_and_keeps_the_rest() {
        let follower = br#"{"index.blocks.write":"true","index.plugins.replication.follower.leader_index":"east:one"}"#;
        let copied = drop_copy_marks(Some(follower.to_vec())).expect("settings");
        let text = String::from_utf8(copied).unwrap();
        assert!(!text.contains("follower.leader_index"), "{text}");
        assert!(text.contains("index.blocks.write"), "{text}");
        let plain = br#"{"index.refresh_interval":"5s"}"#.to_vec();
        assert_eq!(drop_copy_marks(Some(plain.clone())), Some(plain));
        assert_eq!(drop_copy_marks(None), None);
        let sealed = br#"{"index.serverless.slot_sealed":"true","index.serverless.sealed_by_move":"m","index.refresh_interval":"5s"}"#;
        let copied = drop_copy_marks(Some(sealed.to_vec())).expect("settings");
        let text = String::from_utf8(copied).unwrap();
        assert!(!text.contains("slot_sealed"), "{text}");
        assert!(!text.contains("sealed_by_move"), "{text}");
        assert!(text.contains("refresh_interval"), "{text}");
        let damaged = br#"{"index.blocks.write""#.to_vec();
        assert_eq!(drop_copy_marks(Some(damaged.clone())), Some(damaged));
    }
}
