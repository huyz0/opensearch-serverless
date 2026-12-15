//! One durable record per provisioned host. Change it only after recovery.
use super::*;
use std::process::{Command, ExitStatus};

const DEAD: &str = "retired";

fn validate_host(host: &str) -> BlobResult<()> {
    if !(1..=96).contains(&host.len())
        || !host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(INVALID);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn kernel_boot() -> BlobResult<String> {
    use std::io::Read;
    let mut bytes = [0; 37];
    std::fs::File::open("/proc/sys/kernel/random/boot_id")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|_| BlobError::Unavailable)?;
    boot_id(&bytes)
}

/// The boot UUID the kernel reports, without separators.
#[cfg(any(target_os = "linux", test))]
fn boot_id(bytes: &[u8; 37]) -> BlobResult<String> {
    let uuid = std::str::from_utf8(bytes).map_err(|_| BAD)?;
    if !uuid.ends_with('\n') || ![8, 13, 18, 23].into_iter().all(|i| bytes[i] == b'-') {
        return Err(BAD);
    }
    // ALLOC: fixed 36-byte Linux boot UUID without separators.
    let id = uuid.trim_end().replace('-', "");
    if !valid_token(&id) || id.bytes().all(|b| b == b'0') {
        return Err(BAD);
    }
    Ok(id)
}

impl Access {
    /// Supervise on a uniquely provisioned Linux host. The host identifier
    /// must never be reassigned or shared between different kernels.
    ///
    /// # Errors
    /// Non-Linux host, unreadable boot identity, retired host, or recovery error.
    pub fn supervise_host(&self, command: &mut Command, host: &str) -> BlobResult<ExitStatus> {
        #[cfg(target_os = "linux")]
        {
            let kernel = kernel_boot()?;
            let scope = self.retry_recovery(|| self.enroll(host, &kernel))?;
            let mut id = token()?;
            id.push_str(&scope);
            self.run_child(command, &id)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (command, host);
            Err(INVALID)
        }
    }

    /// Recover a permanently terminated host. Only a trusted infrastructure
    /// controller may create the immutable zero-byte termination receipt.
    /// Call again after any ambiguous outcome.
    ///
    /// # Errors
    /// Missing evidence, malformed state, concurrent change or storage fault.
    pub fn recover_host(&self, host: &str) -> BlobResult<()> {
        self.transition(host, None).map(|_| ())
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn enroll(&self, host: &str, boot: &str) -> BlobResult<String> {
        self.transition(host, Some(boot))
    }

    fn transition(&self, host: &str, boot: Option<&str>) -> BlobResult<String> {
        validate_host(host)?;
        let marker = self.key.strip_suffix("-access").ok_or(BAD)?;
        // ALLOC: deployment marker and validated platform identifier.
        let receipt = format!("{marker}-terminated/{}/{host}", self.deployment);
        // ALLOC: one derived host register, independent of index count.
        let key = format!("{marker}-host/{}/{host}", self.deployment);
        for _ in 0..12 {
            let mut buf = [0; 65];
            let read = self.store.read_register(&key, &mut buf)?;
            let mut generation = 0;
            let mut previous = None;
            if let Some(r) = read {
                generation = r.generation;
                let value = std::str::from_utf8(&buf[..r.len]).map_err(|_| BAD)?;
                if value == DEAD {
                    return if boot.is_none() {
                        // ALLOC: an empty result for a duplicate termination event.
                        Ok(String::new())
                    } else {
                        Err(BlobError::Denied)
                    };
                }
                let (kernel, scope) = value.split_once(' ').ok_or(BAD)?;
                if !valid_token(kernel) || !valid_token(scope) {
                    return Err(BAD);
                }
                previous = Some((kernel, scope));
            }
            match (boot, self.store.head(&receipt)?) {
                (Some(_), None) => {}
                (None, Some(meta)) if meta.len == 0 => {}
                _ => return Err(BlobError::Denied),
            }
            if let Some((kernel, scope)) = previous {
                if Some(kernel) == boot {
                    // ALLOC: the current boot's 32-character incarnation.
                    return Ok(scope.to_owned());
                }
                // Retain the old record until all conditional cleanup is durable.
                // Concurrent helpers can only target the same dead incarnation.
                self.retire_matching(|id| id.get(32..) == Some(scope))?;
            }
            let scope = token()?;
            // ALLOC: two 32-byte tokens and a separator or the tombstone.
            let next = boot.map_or_else(|| DEAD.to_owned(), |id| format!("{id} {scope}"));
            if matches!(
                self.store
                    .swap_register(&key, generation, next.as_bytes())?,
                SwapOutcome::Applied(_)
            ) {
                return Ok(scope);
            }
        }
        Err(BlobError::Conflict)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(text: &str) -> BlobResult<String> {
        boot_id(text.as_bytes().try_into().unwrap())
    }

    #[test]
    fn boot_ids_must_be_well_formed_uuids() {
        let good = "0b5e3c1a-7d2f-4e8a-9c61-2f4a8d9e7b10\n";
        assert_eq!(id(good).unwrap(), "0b5e3c1a7d2f4e8a9c612f4a8d9e7b10");
        let no_newline = "0b5e3c1a-7d2f-4e8a-9c61-2f4a8d9e7b10 ";
        let moved = "0b5e3c1a7-d2f-4e8a-9c61-2f4a8d9e7b10\n";
        let zero = "00000000-0000-0000-0000-000000000000\n";
        for bad in [no_newline, moved, zero] {
            assert_eq!(id(bad), Err(BAD), "{bad:?}");
        }
    }
}
