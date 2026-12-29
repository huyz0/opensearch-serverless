use super::*;

pub(super) fn settings(pairs: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.iter().map(|s| (*s).to_owned()).collect()))
        .collect()
}

pub(super) fn terms(registry: &Registry, name: &str, text: &str) -> Vec<String> {
    registry
        .get(name)
        .expect("defined")
        .analyze(text)
        .into_iter()
        .map(|t| t.term)
        .collect()
}

pub(super) fn error(pairs: &[(&str, &[&str])]) -> String {
    Registry::from_settings(&settings(pairs))
        .err()
        .expect("refused")
        .to_string()
}

#[test]
fn a_custom_chain_of_filters_runs_in_order() {
    let r = Registry::from_settings(&settings(&[
        ("index.analysis.analyzer.my.tokenizer", &["whitespace"]),
        (
            "index.analysis.analyzer.my.filter",
            &["lowercase", "asciifolding", "my_stop"],
        ),
        ("index.analysis.filter.my_stop.type", &["stop"]),
        ("index.analysis.filter.my_stop.stopwords", &["the", "and"]),
    ]))
    .expect("built");
    assert_eq!(terms(&r, "my", "The Café AND Bar"), ["cafe", "bar"]);
    assert_eq!(r.names().collect::<Vec<_>>(), ["my"]);
}

#[test]
fn a_defined_tokenizer_and_char_filter_take_their_parameters() {
    let r = Registry::from_settings(&settings(&[
        ("index.analysis.analyzer.a.type", &["custom"]),
        ("index.analysis.analyzer.a.tokenizer", &["trigrams"]),
        ("index.analysis.analyzer.a.char_filter", &["strip", "swap"]),
        ("index.analysis.tokenizer.trigrams.type", &["ngram"]),
        ("index.analysis.tokenizer.trigrams.min_gram", &["3"]),
        ("index.analysis.tokenizer.trigrams.max_gram", &["3"]),
        ("index.analysis.char_filter.strip.type", &["html_strip"]),
        ("index.analysis.char_filter.swap.type", &["mapping"]),
        ("index.analysis.char_filter.swap.mappings", &["x => y"]),
    ]))
    .expect("built");
    assert_eq!(terms(&r, "a", "<b>xay</b>"), ["yay"]);
    let r = Registry::from_settings(&settings(&[
        ("index.analysis.analyzer.a.tokenizer", &["trigrams"]),
        ("index.analysis.tokenizer.trigrams.type", &["ngram"]),
        ("index.analysis.tokenizer.trigrams.min_gram", &["3"]),
        ("index.analysis.tokenizer.trigrams.max_gram", &["3"]),
    ]))
    .expect("built");
    assert_eq!(terms(&r, "a", "abcd"), ["abc", "bcd"]);
}

#[test]
fn pattern_and_edge_ngram_defaults_are_opensearchs() {
    let r = Registry::from_settings(&settings(&[
        ("index.analysis.analyzer.p.tokenizer", &["split"]),
        ("index.analysis.tokenizer.split.type", &["pattern"]),
        ("index.analysis.tokenizer.split.pattern", &[","]),
        ("index.analysis.analyzer.e.tokenizer", &["keyword"]),
        ("index.analysis.analyzer.e.filter", &["edge"]),
        ("index.analysis.filter.edge.type", &["edge_ngram"]),
    ]))
    .expect("built");
    assert_eq!(terms(&r, "p", "a,b,,c"), ["a", "b", "c"]);
    assert_eq!(terms(&r, "e", "abc"), ["a", "ab"]);
}

#[test]
fn what_the_node_cannot_build_is_refused_by_name() {
    let e = error(&[("index.analysis.analyzer.a.tokenizer", &["nope"])]);
    assert!(e.contains("nope"), "{e}");
    let e = error(&[
        ("index.analysis.analyzer.a.tokenizer", &["standard"]),
        ("index.analysis.analyzer.a.filter", &["f"]),
        ("index.analysis.filter.f.type", &["stop"]),
        ("index.analysis.filter.f.stopwords_path", &["words.txt"]),
    ]);
    assert!(e.contains("stopwords_path"), "{e}");
    let e = error(&[
        ("index.analysis.analyzer.a.tokenizer", &["standard"]),
        ("index.analysis.analyzer.a.filter", &["f"]),
        ("index.analysis.filter.f.type", &["length"]),
        ("index.analysis.filter.f.bogus", &["1"]),
    ]);
    assert!(e.contains("bogus"), "{e}");
    assert!(error(&[("index.analysis.analyzer.a.filter", &["lowercase"])]).contains("tokenizer"));
    assert!(error(&[("index.analysis.analyzer.a.type", &["standard"])]).contains("standard"));
    assert!(error(&[("index.analysis.bogus", &["1"])]).contains("index.analysis.bogus"));
}

#[test]
fn pins_are_left_to_the_extension_tier_and_limits_hold() {
    let r = Registry::from_settings(&settings(&[(
        "index.analysis.analyzer.ext_a.type",
        &["serverless_module"],
    )]))
    .expect("skipped");
    assert!(r.is_empty());
    assert!(defines(["index.analysis.analyzer.x.type"].into_iter()));
    assert!(!defines(
        ["index.analysis.analyzer.ext_a.type", "index.refresh"].into_iter()
    ));
    let huge = "x".repeat(MAX_BYTES);
    assert!(error(&[("index.analysis.analyzer.a.tokenizer", &[huge.as_str()])]).contains("64 KiB"));
}

#[test]
fn a_descriptor_and_a_create_read_alike() {
    let descriptor = br#"{"index.number_of_shards":"1",
        "index.analysis.analyzer.my.tokenizer":"whitespace",
        "index.analysis.analyzer.my.filter":["lowercase","f"],
        "index.analysis.filter.f.type":"stop",
        "index.analysis.filter.f.stopwords":["the"]}"#;
    let r = from_descriptor(descriptor)
        .expect("reads")
        .expect("defined");
    assert_eq!(terms(&r, "my", "The Quick"), ["quick"]);
    assert!(
        from_descriptor(br#"{"index.number_of_shards":"1"}"#)
            .unwrap()
            .is_none()
    );
    let create = vec![
        (
            "index.analysis.analyzer.my.tokenizer".to_owned(),
            Some("whitespace".to_owned()),
        ),
        (
            "index.analysis.analyzer.my.filter".to_owned(),
            Some(r#"["lowercase"]"#.to_owned()),
        ),
        ("index.refresh_interval".to_owned(), Some("1s".to_owned())),
    ];
    let flat = flat_of_create(&create).expect("flat");
    assert_eq!(flat.len(), 2);
    let r = Registry::from_settings(&flat).expect("built");
    assert_eq!(terms(&r, "my", "A B"), ["a", "b"]);
    let null = vec![("index.analysis.analyzer.my.tokenizer".to_owned(), None)];
    assert!(flat_of_create(&null).is_err());
}

#[test]
fn hostile_sizes_and_scalar_brackets_are_handled() {
    let big = |ty: &str, k: &str, v: &str| {
        error(&[
            ("index.analysis.analyzer.a.tokenizer", &["t"]),
            ("index.analysis.tokenizer.t.type", &[ty]),
            (k, &[v]),
        ])
    };
    assert!(
        big(
            "edge_ngram",
            "index.analysis.tokenizer.t.max_gram",
            "100000000"
        )
        .contains("max_gram")
    );
    assert!(big("ngram", "index.analysis.tokenizer.t.max_gram", "5").contains("difference"));
    let flat = flat_of_create(&[(
        "index.analysis.tokenizer.t.pattern".to_owned(),
        Some("[a-z]+".to_owned()),
    )])
    .expect("scalar");
    assert_eq!(flat[0].1, ["[a-z]+"]);
    let r = Registry::from_settings(&settings(&[
        ("index.analysis.analyzer.a.tokenizer", &["t"]),
        ("index.analysis.tokenizer.t.type", &["pattern"]),
        ("index.analysis.tokenizer.t.pattern", &["[\\s,]+"]),
    ]))
    .expect("built");
    assert_eq!(terms(&r, "a", "a, b c"), ["a", "b", "c"]);
    assert!(
        error(&[
            ("index.analysis.char_filter.m.type", &["mapping"]),
            ("index.analysis.char_filter.m.mappings", &["\\u0041 => b"]),
        ])
        .contains("backslash")
    );
}

#[test]
fn the_index_gram_and_shingle_diffs_widen_what_builds() {
    let ngram = |extra: &[(&str, &[&str])]| {
        let mut pairs: Vec<(&str, &[&str])> = vec![
            ("index.analysis.analyzer.a.tokenizer", &["t"]),
            ("index.analysis.tokenizer.t.type", &["ngram"]),
            ("index.analysis.tokenizer.t.min_gram", &["2"]),
            ("index.analysis.tokenizer.t.max_gram", &["5"]),
        ];
        pairs.extend_from_slice(extra);
        Registry::from_settings(&settings(&pairs))
    };
    assert!(ngram(&[]).is_err());
    assert!(ngram(&[("index.max_ngram_diff", &["2"])]).is_err());
    let r = ngram(&[("index.max_ngram_diff", &["3"])]).expect("built");
    assert_eq!(terms(&r, "a", "abcde").len(), 4 + 3 + 2 + 1);
    let shingle = |extra: &[(&str, &[&str])]| {
        let mut pairs: Vec<(&str, &[&str])> = vec![
            ("index.analysis.analyzer.a.tokenizer", &["whitespace"]),
            ("index.analysis.analyzer.a.filter", &["s"]),
            ("index.analysis.filter.s.type", &["shingle"]),
            ("index.analysis.filter.s.max_shingle_size", &["5"]),
        ];
        pairs.extend_from_slice(extra);
        Registry::from_settings(&settings(&pairs))
    };
    // 5 - 2, plus 1 for the unigrams Java emits by default.
    assert!(shingle(&[]).is_err());
    assert!(shingle(&[("index.max_shingle_diff", &["4"])]).is_ok());
    assert!(shingle(&[("index.analysis.filter.s.output_unigrams", &["false"])]).is_ok());
    // Past the difference, the sizes keep their own bounds: 2 <= min <= max <= 100.
    let sized = |min: &str, max: &str| {
        Registry::from_settings(&settings(&[
            ("index.max_shingle_diff", &["200"]),
            ("index.analysis.analyzer.a.tokenizer", &["whitespace"]),
            ("index.analysis.analyzer.a.filter", &["s"]),
            ("index.analysis.filter.s.type", &["shingle"]),
            ("index.analysis.filter.s.min_shingle_size", &[min]),
            ("index.analysis.filter.s.max_shingle_size", &[max]),
        ]))
        .err()
        .map(|e| e.to_string())
    };
    for (min, max) in [("2", "100"), ("3", "4")] {
        assert_eq!(sized(min, max), None, "{min}..{max}");
    }
    for (min, max) in [("1", "2"), ("3", "2"), ("2", "101")] {
        let refused = sized(min, max).unwrap_or_default();
        assert!(
            refused.contains("shingle sizes must satisfy 2 <= min <= max"),
            "{min}..{max}: {refused}"
        );
    }
    // edge_ngram is never bounded by the difference, as in Java.
    let edge: &[(&str, &[&str])] = &[
        ("index.analysis.analyzer.a.tokenizer", &["e"]),
        ("index.analysis.tokenizer.e.type", &["edge_ngram"]),
        ("index.analysis.tokenizer.e.min_gram", &["1"]),
        ("index.analysis.tokenizer.e.max_gram", &["10"]),
    ];
    assert!(Registry::from_settings(&settings(edge)).is_ok());
    for bad in ["-1", "x", " 2", "2147483648"] {
        assert!(error(&[("index.max_ngram_diff", &[bad])]).contains("index.max_ngram_diff"));
    }
    // A stock copy's settings carry them beside the analysis keys; alone
    // they define nothing.
    let descriptor = br#"{"index.max_ngram_diff":"3",
        "index.analysis.analyzer.a.tokenizer":"t",
        "index.analysis.tokenizer.t.type":"ngram",
        "index.analysis.tokenizer.t.min_gram":"2",
        "index.analysis.tokenizer.t.max_gram":"5"}"#;
    assert!(from_descriptor(descriptor).expect("reads").is_some());
    let alone = br#"{"index.max_ngram_diff":"3","index.max_shingle_diff":"4"}"#;
    assert!(from_descriptor(alone).expect("reads").is_none());
}
