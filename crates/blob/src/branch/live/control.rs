//! Encoding and conditional persistence of the live catalog control register.
use super::*;

const RETAINED: &str = "logical-retained-v1:4096";

impl Control {
    pub(super) fn load(store: &dyn BlobStore, marker: &str) -> BlobResult<Self> {
        // ALLOC: one bounded control register per administrative operation.
        let mut buf = vec![0; CONTROL_LIMIT];
        let read = store.read_register(marker, &mut buf)?.ok_or(BAD)?;
        let mut lines = std::str::from_utf8(&buf[..read.len])
            .map_err(|_| BAD)?
            .lines();
        let id = lines.next().ok_or(BAD)?;
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(BAD);
        }
        let layout = lines.next().ok_or(BAD)?;
        let retain_small = layout == RETAINED;
        let versioned = layout == versioned::MARKER;
        let logical = versioned || retain_small || layout == logical::MARKER;
        let wide = logical || layout == wide::MARKER;
        let pending = if logical {
            logical::Reservation::parse(lines.next().ok_or(BAD)?)?
        } else {
            None
        };
        let next_lane = if wide {
            lines
                .next()
                .ok_or(BAD)?
                .parse::<usize>()
                .ok()
                .filter(|&i| i < WIDE)
                .ok_or(BAD)?
        } else {
            0
        };
        let partitioned = wide || layout == "partitions-v1:64";
        let (writers, positions) = if partitioned {
            // ALLOC: virtual partitions have no writer roster.
            (Vec::new(), lines.next().ok_or(BAD)?)
        } else if let Some(ids) = layout.strip_prefix("writers-v1:") {
            (lanes::roster(ids)?, lines.next().ok_or(BAD)?)
        } else {
            // ALLOC: empty legacy roster has no heap storage.
            (Vec::new(), layout)
        };
        let width = if wide {
            WIDE
        } else if partitioned {
            PARTITIONS
        } else {
            writers.len().max(1)
        };
        let cursor = lanes::positions(positions, width)?;
        // ALLOC: entries fit a single 256 KiB control register.
        let mut pins = std::collections::BTreeMap::new();
        let mut lifetimes = lifetime::Lifetimes::new();
        let mut requests = recovery::Requests::new();
        let mut security = false;
        for line in lines {
            if line == security::LINE {
                security = true;
                continue;
            }
            if logical && let Some(record) = line.strip_prefix("!:") {
                lifetime::Life::parse(record, &mut lifetimes)?;
                continue;
            }
            if logical && let Some(record) = line.strip_prefix("@:") {
                recovery::decode(&mut requests, record)?;
                continue;
            }
            let (name, rest) = line.split_once(':').ok_or(BAD)?;
            root(name)?;
            let (cut, index) = rest.split_once(':').ok_or(BAD)?;
            let rev = if cut == "-" {
                None
            } else {
                Some(lanes::positions(cut, width)?)
            };
            // ALLOC: names and scopes together fit CONTROL_LIMIT.
            if (!index.is_empty() && !valid(index))
                || pins
                    .insert(name.to_owned(), (rev, index.to_owned()))
                    .is_some()
            {
                return Err(BAD);
            }
        }
        for (name, (_, scope)) in &requests {
            if pins.get(name).is_some_and(|(_, s)| s != scope) {
                return Err(BAD);
            }
        }
        if lifetimes
            .keys()
            .any(|n| !requests.contains_key(n) || !pins.contains_key(n))
            || requests
                .keys()
                .any(|n| pins.contains_key(n) && !lifetimes.contains_key(n))
        {
            return Err(BAD);
        }
        Ok(Self {
            lifetimes,
            requests,
            logical,
            retain_small,
            versioned,
            pending,
            generation: read.generation,
            // ALLOC: fixed deployment id.
            id: id.to_owned(),
            cursor,
            next_lane,
            partitioned,
            writers,
            pins,
            security,
        })
    }
    pub(super) fn save(&mut self, c: &Catalog) -> BlobResult<()> {
        self.persist(c.backing.as_ref(), &c.marker)
    }
    pub(super) fn persist(&mut self, backing: &dyn BlobStore, marker: &str) -> BlobResult<()> {
        let body = self.encode()?;
        if body.len().saturating_add(self.reserve()) > self.limit() {
            return Err(BlobError::InvalidArgument("branch registry full"));
        }
        match backing.swap_register(marker, self.generation, body.as_bytes())? {
            SwapOutcome::Applied(g) => {
                self.generation = g;
                Ok(())
            }
            _ => Err(BlobError::Conflict),
        }
    }
    /// The bytes the registry holds and the most it may hold, counting the
    /// room kept for its cursors to grow.
    pub(super) fn usage(&self) -> BlobResult<(usize, usize)> {
        Ok((
            self.encode()?.len().saturating_add(self.reserve()),
            self.limit(),
        ))
    }
    fn limit(&self) -> usize {
        if self.cursor.len() == WIDE {
            CONTROL_LIMIT
        } else {
            64 * 1024
        }
    }
    // Reserve the full decimal width of each cursor when admitting a
    // pin. Otherwise subsequent cursor advances could fill the register.
    fn reserve(&self) -> usize {
        if self.generation == 0 {
            return 0;
        }
        self.cursor
            .iter()
            .map(|n| 19usize.saturating_sub(n.checked_ilog10().unwrap_or(0) as usize))
            .sum::<usize>()
    }
    fn encode(&self) -> BlobResult<String> {
        use std::fmt::Write;
        // ALLOC: bounded control register plus one new branch.
        let mut body = format!("{}\n", self.id);
        if self.logical {
            writeln!(
                body,
                "{}",
                if self.versioned {
                    versioned::MARKER
                } else if self.retain_small {
                    RETAINED
                } else {
                    logical::MARKER
                }
            )
            .map_err(|_| BAD)?;
            logical::Reservation::write(self.pending.as_ref(), &mut body)?;
            writeln!(body, "{:04}", self.next_lane).map_err(|_| BAD)?;
        } else if self.cursor.len() == WIDE {
            writeln!(body, "{}\n{:04}", wide::MARKER, self.next_lane).map_err(|_| BAD)?;
        } else if self.partitioned {
            body.push_str("partitions-v1:64\n")
        } else if !self.writers.is_empty() {
            // ALLOC: validated roster from one bounded control record.
            writeln!(body, "writers-v1:{}", self.writers.join(",")).map_err(|_| BAD)?;
        }
        lanes::write_positions(&mut body, &self.cursor)?;
        body.push('\n');
        if self.security {
            writeln!(body, "{}", security::LINE).map_err(|_| BAD)?;
        }
        for (name, life) in &self.lifetimes {
            life.write(&mut body, name)?;
        }
        for (name, (global, index)) in &self.requests {
            writeln!(body, "@:{name}:{global}:{index}").map_err(|_| BAD)?;
        }
        for (name, (rev, scope)) in &self.pins {
            write!(body, "{name}:").map_err(|_| BAD)?;
            if let Some(r) = rev {
                lanes::write_positions(&mut body, r)?
            } else {
                body.push('-')
            }
            writeln!(body, ":{scope}").map_err(|_| BAD)?;
        }
        Ok(body)
    }
    pub(super) fn local(&self, name: &str) -> String {
        // ALLOC: one bounded child prefix.
        format!("live-child-v1/{}/{name}/", self.id)
    }
}
