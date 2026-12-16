//! What a source keeps from the branch gateways it ran before ADR 0216.
//!
//! The gateway era kept a separate access register beside the source marker,
//! `<marker>-access`, with an admission phase on its first line, one `+`
//! line a registered gateway operation, and a `@<epoch>:<n>` directory of
//! overflow pages `<marker>-access-gate-<epoch>-<n>` holding more `+` lines.
//! Nothing writes it any more; a source still holding a registration or a
//! phase other than `open` belongs to children that expect the source to wait
//! for them, so it must not open.
use super::*;

/// The largest access page the gateway era wrote.
const LIMIT: usize = 65536;

/// Overflow pages read before giving up: the gateway era grew the directory
/// one 64 KiB page at a time.
const MAX_PAGES: u64 = 1024;

impl LiveStore {
    /// The gateway-era state that still binds this source: `None` when its
    /// access register is absent or open with no registration, else the
    /// phase line and how many registrations it holds. Costs one register
    /// read, plus one a directory page when the gateways overflowed.
    ///
    /// # Errors
    /// An unreadable or malformed access register.
    pub fn gateway_era(&self) -> BlobResult<Option<(&'static str, usize)>> {
        // ALLOC: one bounded register key.
        let key = [self.catalog.marker.as_ref(), "-access"].concat();
        // ALLOC: one access page buffer, LIMIT.
        let mut buf = vec![0u8; LIMIT];
        let store = &*self.catalog.backing;
        let Some(root) = read(store, &key, &mut buf)? else {
            return Ok(None);
        };
        // A fixed label: the line itself can name users or owner tokens.
        let phase = match root.lines().next().ok_or(BAD)? {
            "open" => "open",
            "wait" => "draining",
            line if line.starts_with('~') => "grant",
            line if line.starts_with("?p") => "recovering",
            _ => "exclusive",
        };
        let mut registrations = count(&root);
        let mut rows = root.lines().filter_map(|l| l.strip_prefix('@'));
        if let Some(row) = rows.next() {
            let (epoch, n) = row.split_once(':').ok_or(BAD)?;
            let pages: u64 = n.parse().map_err(|_| BAD)?;
            let token = epoch.len() == 32 && epoch.bytes().all(|b| b.is_ascii_hexdigit());
            if !token || rows.next().is_some() || pages > MAX_PAGES {
                return Err(BAD);
            }
            for n in 1..=pages {
                // ALLOC: one bounded page key.
                let page_key = format!("{key}-gate-{epoch}-{n}");
                if let Some(page) = read(store, &page_key, &mut buf)? {
                    registrations = registrations.saturating_add(count(&page));
                }
            }
        }
        Ok((phase != "open" || registrations != 0).then_some((phase, registrations)))
    }
}

fn read(store: &dyn BlobStore, key: &str, buf: &mut [u8]) -> BlobResult<Option<String>> {
    let Some(r) = store.read_register(key, buf)? else {
        return Ok(None);
    };
    let text = std::str::from_utf8(buf.get(..r.len).ok_or(BAD)?).map_err(|_| BAD)?;
    // ALLOC: one access page, LIMIT at most.
    Ok(Some(text.to_owned()))
}

fn count(page: &str) -> usize {
    page.lines().filter(|l| l.starts_with('+')).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registrations_and_phases_bind_and_grants_do_not() {
        let e = Arc::new(crate::Emulator::new(32 << 20, 91));
        LiveStore::initialize_logical(&*e, "main/").unwrap();
        let s = LiveStore::open(e.clone(), "main/").unwrap();
        let reads = |s: &LiveStore| {
            let before = e.meter().total();
            let found = s.gateway_era();
            (found, e.meter().total() - before)
        };
        assert_eq!(reads(&s), (Ok(None), 1), "no access register: one read");
        let key = "main/branch-live-v1-access";
        let set = |value: &str| {
            let g = e
                .read_register(key, &mut [0; 256])
                .unwrap()
                .map_or(0, |r| r.generation);
            e.swap_register(key, g, value.as_bytes()).unwrap();
        };
        set("open\nr:dev:logs:sam\n");
        assert_eq!(s.gateway_era().unwrap(), None, "a grant is inert");
        set("open\n+0123\nr:dev:logs:sam\n");
        assert_eq!(s.gateway_era().unwrap(), Some(("open", 1)));
        set("wait\n");
        assert_eq!(s.gateway_era().unwrap(), Some(("draining", 0)));
        let epoch = "0123456789abcdef0123456789abcdef";
        // Page 1 was never written; page 2 holds two paged registrations.
        set(&format!("open\n@{epoch}:2\n"));
        e.create_register(
            &format!("{key}-gate-{epoch}-2"),
            format!("open\n+x:{epoch}:2\n+y:{epoch}:2\n").as_bytes(),
        )
        .unwrap();
        assert_eq!(reads(&s), (Ok(Some(("open", 2))), 3), "root and two pages");
        set("!0123456789abcdef0123456789abcdef\n");
        assert_eq!(s.gateway_era().unwrap(), Some(("exclusive", 0)));
        for bad in [
            format!("open\n@{epoch}:99999\n"),
            "open\n@ab:1\n".to_owned(),
            format!("open\n@{epoch}:1\n@{epoch}:2\n"),
        ] {
            set(&bad);
            assert!(s.gateway_era().is_err(), "{bad}");
        }
    }
}
