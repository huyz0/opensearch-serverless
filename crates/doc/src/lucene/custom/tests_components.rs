//! Tests of the filters beyond the first slice: word delimiters, stemmers,
//! lists and synonyms.

use super::tests::{error, settings, terms};
use super::*;

pub(super) fn chain(filter: &[&str], defs: &[(&str, &[&str])]) -> Registry {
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

// AC-11
#[test]
fn synonyms_expand_after_a_plain_chain() {
    let defs = |ty: &'static str| {
        vec![
            ("index.analysis.filter.syn.type", vec![ty]),
            (
                "index.analysis.filter.syn.synonyms",
                vec!["quick, fast", "tv => television"],
            ),
        ]
    };
    for ty in ["synonym", "synonym_graph"] {
        let d = defs(ty);
        let pairs: Vec<(&str, &[&str])> = d.iter().map(|(k, v)| (*k, v.as_slice())).collect();
        let r = chain(&["lowercase", "syn"], &pairs);
        let got = terms(&r, "a", "Quick TV");
        assert!(
            got.contains(&"fast".to_owned()) && got.contains(&"quick".to_owned()),
            "{ty}: {got:?}"
        );
        assert!(
            got.contains(&"television".to_owned()) && !got.contains(&"tv".to_owned()),
            "{ty}: {got:?}"
        );
    }
    // Without lowercase the rules and the text are matched as written.
    let d = defs("synonym");
    let pairs: Vec<(&str, &[&str])> = d.iter().map(|(k, v)| (*k, v.as_slice())).collect();
    let r = chain(&["syn"], &pairs);
    assert!(terms(&r, "a", "quick").contains(&"fast".to_owned()));
    assert!(!terms(&r, "a", "Quick").contains(&"fast".to_owned()));
}

// AC-11
#[test]
fn a_synonym_filter_that_this_node_cannot_read_as_opensearch_does_is_refused() {
    let base = |extra: &[(&str, &[&str])], filters: &[&str]| {
        let mut pairs: Vec<(&str, &[&str])> = vec![
            ("index.analysis.filter.syn.type", &["synonym"]),
            ("index.analysis.filter.syn.synonyms", &["a, b"]),
        ];
        pairs.extend_from_slice(extra);
        let mut all = vec![
            (
                "index.analysis.analyzer.a.tokenizer".to_owned(),
                vec!["standard".to_owned()],
            ),
            (
                "index.analysis.analyzer.a.filter".to_owned(),
                filters.iter().map(|s| (*s).to_owned()).collect(),
            ),
        ];
        all.extend(settings(&pairs));
        Registry::from_settings(&all).err().map(|e| e.to_string())
    };
    assert!(
        base(&[], &["asciifolding", "syn"])
            .expect("refused")
            .contains("chain")
    );
    assert!(
        base(
            &[("index.analysis.analyzer.a.char_filter", &["html_strip"])],
            &["syn"]
        )
        .expect("refused")
        .contains("chain")
    );
    for (k, v) in [
        ("lenient", "true"),
        ("updateable", "true"),
        ("synonyms_path", "x"),
        ("synonyms_set", "x"),
    ] {
        let key = format!("index.analysis.filter.syn.{k}");
        let e = base(&[(key.as_str(), &[v])], &["syn"]).expect("refused");
        assert!(e.contains(k), "{e}");
    }
    let e = base(&[("index.analysis.filter.syn.format", &["x"])], &["syn"]).expect("refused");
    assert!(e.contains("solr or wordnet"), "{e}");
    assert!(base(&[], &["syn"]).is_none());
}

fn synonym_terms(ty: &str, rules: &[&str], extra: &[(&str, &[&str])], text: &str) -> Vec<String> {
    let ty = [ty];
    let mut defs: Vec<(&str, &[&str])> = vec![
        ("index.analysis.filter.syn.type", &ty),
        ("index.analysis.filter.syn.synonyms", rules),
    ];
    defs.extend_from_slice(extra);
    terms(&chain(&["syn"], &defs), "a", text)
}

// AC-11
#[test]
fn synonym_options_and_graph_positions_are_read() {
    let off: &[(&str, &[&str])] = &[("index.analysis.filter.syn.expand", &["false"])];
    // expand false maps every term to the first.
    assert_eq!(
        synonym_terms("synonym", &["quick, fast"], off, "fast"),
        ["quick"]
    );
    assert_eq!(
        synonym_terms("synonym", &["quick, fast"], &[], "fast").len(),
        2
    );
    let wordnet: &[(&str, &[&str])] = &[("index.analysis.filter.syn.format", &["wordnet"])];
    let w = synonym_terms(
        "synonym",
        &[
            "s(100000001,1,'quick',a,1,0).",
            "s(100000001,2,'fast',a,1,0).",
        ],
        wordnet,
        "quick",
    );
    assert!(w.contains(&"fast".to_owned()), "{w:?}");
    // A multi-word rule differs between the filter and the graph filter in
    // what it emits for the input, and both expand it.
    let plain = synonym_terms("synonym", &["new york => ny"], &[], "new york");
    let graph = synonym_terms("synonym_graph", &["new york => ny"], &[], "new york");
    assert!(
        plain.contains(&"ny".to_owned()) && graph.contains(&"ny".to_owned()),
        "{plain:?} {graph:?}"
    );
}

// AC-11
#[test]
fn synonym_settings_are_checked_even_when_no_analyzer_uses_the_filter() {
    let unused = |extra: &[(&str, &[&str])]| {
        let mut pairs: Vec<(&str, &[&str])> = vec![
            ("index.analysis.analyzer.a.tokenizer", &["standard"]),
            ("index.analysis.filter.syn.type", &["synonym"]),
        ];
        pairs.extend_from_slice(extra);
        error(&pairs)
    };
    let ok: &[(&str, &[&str])] = &[("index.analysis.filter.syn.synonyms", &["a, b"])];
    for (extra, want) in [
        (
            vec![
                ("index.analysis.filter.syn.synonyms", &["a, b"] as &[&str]),
                ("index.analysis.filter.syn.lenient", &["true"]),
            ],
            "lenient",
        ),
        (
            vec![("index.analysis.filter.syn.synonyms_path", &["x"])],
            "synonyms_path",
        ),
        (
            vec![
                ("index.analysis.filter.syn.synonyms", &["a, b"]),
                ("index.analysis.filter.syn.expand", &["maybe"]),
            ],
            "expand",
        ),
        (
            vec![
                ("index.analysis.filter.syn.synonyms", &["a, b"]),
                ("index.analysis.filter.syn.format", &["x"]),
            ],
            "solr or wordnet",
        ),
        (
            vec![("index.analysis.filter.syn.expand", &["true"])],
            "requires `synonyms`",
        ),
        (
            vec![("index.analysis.filter.syn.synonyms", &["a\nb"])],
            "newline",
        ),
    ] {
        let e = unused(&extra);
        assert!(e.contains(want), "{want}: {e}");
    }
    assert!(
        Registry::from_settings(&settings(&[
            ("index.analysis.analyzer.a.tokenizer", &["standard"]),
            ("index.analysis.filter.syn.type", &["synonym"]),
            ok[0],
        ]))
        .is_ok()
    );
}

// AC-11
#[test]
fn synonym_rules_are_bounded_by_what_they_expand_to() {
    let build = |rules: Vec<String>| {
        let rules: Vec<&str> = rules.iter().map(String::as_str).collect();
        Registry::from_settings(&settings(&[
            ("index.analysis.analyzer.a.tokenizer", &["standard"]),
            ("index.analysis.filter.syn.type", &["synonym"]),
            ("index.analysis.filter.syn.synonyms", &rules),
        ]))
        .err()
        .map(|e| e.to_string())
    };
    let rule = |n: usize| {
        (0..n)
            .map(|i| format!("t{i}"))
            .collect::<Vec<_>>()
            .join(",")
    };
    assert!(build(vec![rule(64)]).is_none());
    assert!(
        build(vec![rule(65)])
            .expect("refused")
            .contains("at most 64 terms")
    );
    // 61 rules of 64 terms is 249,856 mappings, 62 is 253,952.
    assert!(build(vec![rule(64); 61]).is_none());
    assert!(
        build(vec![rule(64); 62])
            .expect("refused")
            .contains("mappings")
    );
    assert!(
        build(vec!["a,b".to_owned(); 5_001])
            .expect("refused")
            .contains("rules")
    );
}

// AC-11
#[test]
fn a_synonym_after_a_parameterised_tokenizer_is_refused() {
    let e = error(&[
        ("index.analysis.analyzer.a.tokenizer", &["t"]),
        ("index.analysis.analyzer.a.filter", &["syn"]),
        ("index.analysis.tokenizer.t.type", &["standard"]),
        ("index.analysis.tokenizer.t.max_token_length", &["5"]),
        ("index.analysis.filter.syn.type", &["synonym"]),
        ("index.analysis.filter.syn.synonyms", &["a, b"]),
    ]);
    assert!(e.contains("tokenizer without parameters"), "{e}");
}

// AC-12
#[test]
fn a_normalizer_makes_one_term_of_a_keyword_value() {
    let r = Registry::from_settings(&settings(&[
        ("index.analysis.normalizer.n.type", &["custom"]),
        ("index.analysis.normalizer.n.char_filter", &["swap"]),
        (
            "index.analysis.normalizer.n.filter",
            &["lowercase", "asciifolding", "trim"],
        ),
        ("index.analysis.char_filter.swap.type", &["mapping"]),
        ("index.analysis.char_filter.swap.mappings", &["& => and"]),
    ]))
    .expect("built");
    assert_eq!(r.normalizer_names().collect::<Vec<_>>(), ["n"]);
    let n = r.normalizer("n").expect("defined");
    assert_eq!(
        normalize(n, "  Café & Bar ").expect("one term"),
        "cafe and bar"
    );
    assert_eq!(normalize(n, "ABC").expect("one term"), "abc");
    assert_eq!(normalize(n, "").expect("an empty term"), "");
    assert!(r.get("n").is_none());
}

// AC-12
#[test]
fn a_normalizer_that_cannot_normalise_is_refused_by_name() {
    let bad = |extra: &[(&str, &[&str])]| {
        let mut pairs: Vec<(&str, &[&str])> =
            vec![("index.analysis.normalizer.n.type", &["custom"])];
        pairs.extend_from_slice(extra);
        error(&pairs)
    };
    let e = bad(&[("index.analysis.normalizer.n.filter", &["stemmer"])]);
    assert!(e.contains("cannot normalise"), "{e}");
    let e = bad(&[("index.analysis.normalizer.n.tokenizer", &["standard"])]);
    assert!(e.contains("tokenizer"), "{e}");
    let e = bad(&[
        ("index.analysis.normalizer.n.filter", &["a"]),
        ("index.analysis.filter.a.type", &["asciifolding"]),
        ("index.analysis.filter.a.preserve_original", &["true"]),
    ]);
    assert!(e.contains("cannot normalise"), "{e}");
    let e = bad(&[("index.analysis.normalizer.n.char_filter", &["html_strip"])]);
    assert!(e.contains("cannot normalise"), "{e}");
    let e = error(&[("index.analysis.normalizer.lowercase.type", &["custom"])]);
    assert!(e.contains("provides"), "{e}");
}
