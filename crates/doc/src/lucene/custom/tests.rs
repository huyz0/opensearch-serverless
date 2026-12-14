use super::*;

fn settings(pairs: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.iter().map(|s| (*s).to_owned()).collect()))
        .collect()
}

fn terms(registry: &Registry, name: &str, text: &str) -> Vec<String> {
    registry
        .get(name)
        .expect("defined")
        .analyze(text)
        .into_iter()
        .map(|t| t.term)
        .collect()
}

fn error(pairs: &[(&str, &[&str])]) -> String {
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
    assert!(
        error(&[("index.analysis.normalizer.n.filter", &["lowercase"])]).contains("normalizer")
    );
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

fn chain(filter: &[&str], defs: &[(&str, &[&str])]) -> Registry {
    let mut pairs: Vec<(String, Vec<String>)> = vec![
        (
            "index.analysis.analyzer.a.tokenizer".to_owned(),
            vec!["standard".to_owned()],
        ),
        (
            "index.analysis.analyzer.a.filter".to_owned(),
            filter.iter().map(|s| (*s).to_owned()).collect(),
        ),
    ];
    pairs.extend(settings(defs));
    Registry::from_settings(&pairs).expect("built")
}

// AC-10
#[test]
fn word_delimiter_splits_and_protects() {
    let r = chain(
        &["wd"],
        &[
            ("index.analysis.filter.wd.type", &["word_delimiter"]),
            ("index.analysis.filter.wd.preserve_original", &["true"]),
            ("index.analysis.filter.wd.protected_words", &["Keep_Me"]),
        ],
    );
    assert_eq!(terms(&r, "a", "PowerShot"), ["PowerShot", "Power", "Shot"]);
    assert_eq!(terms(&r, "a", "Keep_Me"), ["Keep_Me"]);
    let r = chain(
        &["wdg"],
        &[
            ("index.analysis.filter.wdg.type", &["word_delimiter_graph"]),
            ("index.analysis.filter.wdg.split_on_case_change", &["false"]),
        ],
    );
    assert_eq!(terms(&r, "a", "PowerShot"), ["PowerShot"]);
    assert!(
        error(&[
            ("index.analysis.analyzer.a.tokenizer", &["standard"]),
            ("index.analysis.filter.w.type", &["word_delimiter"]),
            ("index.analysis.filter.w.catenate_all", &["maybe"]),
        ])
        .contains("must be true or false")
    );
}

// AC-10
#[test]
fn list_filters_read_their_inline_lists() {
    let r = chain(
        &["lowercase", "k", "e"],
        &[
            ("index.analysis.filter.k.type", &["keep"]),
            ("index.analysis.filter.k.keep_words", &["l'avion", "plane"]),
            ("index.analysis.filter.e.type", &["elision"]),
            ("index.analysis.filter.e.articles", &["l"]),
        ],
    );
    assert_eq!(terms(&r, "a", "Plane Train"), ["plane"]);
    let r = chain(
        &["k"],
        &[
            ("index.analysis.filter.k.type", &["keep"]),
            ("index.analysis.filter.k.keep_words", &["plane"]),
            ("index.analysis.filter.k.keep_words_case", &["true"]),
        ],
    );
    assert_eq!(terms(&r, "a", "PLANE plane"), ["PLANE", "plane"]);
    let r = chain(
        &["rd"],
        &[("index.analysis.filter.rd.type", &["remove_duplicates"])],
    );
    assert_eq!(terms(&r, "a", "a b"), ["a", "b"]);
    let r = chain(
        &["e"],
        &[
            ("index.analysis.filter.e.type", &["elision"]),
            ("index.analysis.filter.e.articles", &["l"]),
        ],
    );
    assert_eq!(terms(&r, "a", "l'avion"), ["avion"]);
}

// AC-10
#[test]
fn stemmers_and_snowball_stem_by_language() {
    let r = chain(&["s"], &[("index.analysis.filter.s.type", &["stemmer"])]);
    assert_eq!(terms(&r, "a", "running"), ["run"]);
    let r = chain(
        &["s"],
        &[
            ("index.analysis.filter.s.type", &["snowball"]),
            ("index.analysis.filter.s.language", &["German"]),
        ],
    );
    assert_eq!(terms(&r, "a", "Häuser"), ["Haus"]);
    let r = chain(
        &["km", "m"],
        &[
            ("index.analysis.filter.m.type", &["stemmer"]),
            ("index.analysis.filter.m.language", &["minimal_english"]),
            ("index.analysis.filter.km.type", &["keyword_marker"]),
            ("index.analysis.filter.km.keywords", &["dogs"]),
        ],
    );
    assert_eq!(terms(&r, "a", "dogs cats"), ["dogs", "cat"]);
    assert!(
        error(&[
            ("index.analysis.analyzer.a.tokenizer", &["standard"]),
            ("index.analysis.filter.s.type", &["stemmer"]),
            ("index.analysis.filter.s.language", &["klingon"]),
        ])
        .contains("klingon")
    );
}

// AC-10
#[test]
fn a_list_filter_without_its_list_and_unreadable_parameters_are_refused() {
    let refused = |ty: &str, extra: &[(&str, &[&str])]| {
        let ty = [ty];
        let mut pairs: Vec<(&str, &[&str])> = vec![
            ("index.analysis.analyzer.a.tokenizer", &["standard"]),
            ("index.analysis.filter.f.type", &ty),
        ];
        pairs.extend_from_slice(extra);
        error(&pairs)
    };
    assert!(refused("elision", &[]).contains("requires [articles]"));
    assert!(refused("keep", &[]).contains("requires [keep_words]"));
    assert!(refused("keyword_marker", &[]).contains("requires [keywords]"));
    assert!(
        refused(
            "keep",
            &[
                ("index.analysis.filter.f.keep_words", &["a"]),
                ("index.analysis.filter.f.keep_words_path", &["x"]),
            ]
        )
        .contains("keep_words_path")
    );
    assert!(
        refused(
            "keyword_marker",
            &[
                ("index.analysis.filter.f.keywords", &["a"]),
                ("index.analysis.filter.f.keywords_pattern", &["a.*"]),
            ]
        )
        .contains("keywords_pattern")
    );
    assert!(
        refused(
            "word_delimiter",
            &[("index.analysis.filter.f.type_table", &["x"])]
        )
        .contains("type_table")
    );
    assert!(
        refused("keep", &[("index.analysis.filter.f.keep_words", &["a\nb"])])
            .contains("list entry")
    );
    assert!(
        refused("keep", &[("index.analysis.filter.f.keep_words", &["#a"])]).contains("list entry")
    );
    assert!(
        refused(
            "word_delimiter",
            &[("index.analysis.filter.f.catenate_all", &["true", "false"])]
        )
        .contains("must be true or false")
    );
    assert!(
        refused(
            "elision",
            &[
                ("index.analysis.filter.f.articles", &["l"]),
                ("index.analysis.filter.f.articles_case", &["perhaps"]),
            ]
        )
        .contains("must be true or false")
    );
}
