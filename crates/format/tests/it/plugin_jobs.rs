//! docs/specs/job-framework slice 5b: a plugin's job set for one tenant.

use oss_format::{
    FormatError, MAX_JOB_ID_BYTES, MAX_PLUGIN_JOBS, MAX_PLUGIN_JOBS_BYTES, PluginJobs,
    plugin_jobs_key_in,
};

#[test]
fn jobs_are_kept_in_byte_order_and_read_back() {
    let mut jobs = PluginJobs::new();
    assert_eq!(jobs.put("zeta", 60).unwrap(), None);
    assert_eq!(jobs.put("alpha one", 30).unwrap(), None);
    assert_eq!(jobs.put("zeta", 90).unwrap(), Some(60));
    assert_eq!(jobs.to_bytes(), b"alpha one 30\nzeta 90\n");
    let back = PluginJobs::parse(&jobs.to_bytes()).unwrap();
    assert_eq!(back, jobs);
    assert_eq!(back.interval("alpha one"), Some(30));
    assert_eq!(back.interval("beta"), None);
    assert_eq!(back.len(), 2);
    assert!(!back.is_empty());
    assert_eq!(
        back.entries()
            .map(|(id, n)| (id.to_owned(), n))
            .collect::<Vec<_>>(),
        [("alpha one".to_owned(), 30), ("zeta".to_owned(), 90)]
    );
}

#[test]
fn a_removal_says_whether_the_job_was_there() {
    let mut jobs = PluginJobs::parse(b"a 5\nb 6\n").unwrap();
    assert!(jobs.remove("a"));
    assert!(!jobs.remove("a"));
    assert_eq!(jobs.to_bytes(), b"b 6\n");
    assert!(jobs.remove("b") && jobs.is_empty());
}

#[test]
fn a_damaged_register_is_refused() {
    for bad in [
        &b"a 5"[..],
        b"a\n",
        b"a 0\n",
        b"a 05\n",
        b"a 86401\n",
        b"a x\n",
        b"a +5\n",
        b"a 123456\n",
        b"a -5\n",
        b" 5\n",
        b"b 5\na 5\n",
        b"a 5\na 6\n",
        b"a\x01b 5\n",
        &[0xff, b' ', b'5', b'\n'],
    ] {
        assert!(
            matches!(PluginJobs::parse(bad), Err(FormatError::Corrupt { .. })),
            "{bad:?}"
        );
    }
    assert!(PluginJobs::parse(b"").unwrap().is_empty());
    assert!(PluginJobs::parse(b"a 86400\n").is_ok());
    assert!(PluginJobs::parse(b"a 1\n").is_ok());
}

#[test]
fn the_bounds_are_the_formats() {
    let id = "i".repeat(MAX_JOB_ID_BYTES);
    let mut jobs = PluginJobs::new();
    jobs.put(&id, 1).unwrap();
    assert!(matches!(
        jobs.put(&"i".repeat(MAX_JOB_ID_BYTES + 1), 1),
        Err(FormatError::TooLarge { .. })
    ));
    assert!(jobs.put("", 1).is_err());
    assert!(jobs.put("a", 0).is_err());
    assert!(jobs.put("a", 86_401).is_err());
    let mut full = PluginJobs::new();
    for n in 0..MAX_PLUGIN_JOBS {
        full.put(&format!("j{n:05}"), 5).unwrap();
    }
    assert!(matches!(
        full.put("zzz", 5),
        Err(FormatError::TooLarge { .. })
    ));
    // Replacing a job of a full set is not adding one.
    assert!(full.put("j00000", 6).is_ok());
    let bytes = full.to_bytes();
    assert_eq!(PluginJobs::parse(&bytes).unwrap(), full);
    let mut over = bytes;
    over.extend_from_slice(b"zzz 5\n");
    assert!(matches!(
        PluginJobs::parse(&over),
        Err(FormatError::TooLarge { .. })
    ));
}

#[test]
fn the_key_is_derived_from_the_namespace_and_the_tenant() {
    assert_eq!(
        plugin_jobs_key_in("b/", "p-mon-monitor", "acme").unwrap(),
        "b/p-mon-monitor/jobs/acme"
    );
    assert_eq!(plugin_jobs_key_in("", "ns", "t").unwrap(), "ns/jobs/t");
    assert!(plugin_jobs_key_in("b", "ns", "t").is_err());
    assert!(plugin_jobs_key_in("b/", "n/s", "t").is_err());
    assert!(plugin_jobs_key_in("b/", "ns", "a/b").is_err());
    assert!(plugin_jobs_key_in("b/", "ns", "").is_err());
}

#[test]
fn the_largest_register_is_exactly_the_byte_ceiling() {
    let mut jobs = PluginJobs::new();
    for n in 0..MAX_PLUGIN_JOBS {
        jobs.put(&format!("{n:0>width$}", width = MAX_JOB_ID_BYTES), 86_400)
            .unwrap();
    }
    let bytes = jobs.to_bytes();
    assert_eq!(bytes.len(), MAX_PLUGIN_JOBS_BYTES);
    assert_eq!(PluginJobs::parse(&bytes).unwrap(), jobs);
    let mut over = bytes;
    over.push(b'\n');
    assert!(matches!(
        PluginJobs::parse(&over),
        Err(FormatError::TooLarge { .. })
    ));
}
