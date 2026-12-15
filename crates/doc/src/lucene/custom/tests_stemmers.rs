//! The `stemmer` filter's languages. Compiled only under `#[cfg(test)]`.

use super::tests::{error, terms};
use super::tests_components::chain;

// AC-10
#[test]
fn stemmers_of_other_languages_stem_as_opensearch_names_them() {
    let stem = |language: &str, word: &str| {
        let r = chain(
            &["s"],
            &[
                ("index.analysis.filter.s.type", &["stemmer"]),
                ("index.analysis.filter.s.language", &[language]),
            ],
        );
        terms(&r, "a", word)
    };
    // A Snowball language, its light stemmer, and the camel-case spelling.
    assert_eq!(stem("german", "Häuser"), ["Haus"]);
    assert_eq!(stem("light_german", "Häuser"), ["Haus"]);
    assert_eq!(stem("lightGerman", "Häuser"), ["Haus"]);
    assert_eq!(stem("french", "chevaux"), ["cheval"]);
    assert_eq!(stem("possessive_english", "dog's"), ["dog"]);
    assert_eq!(stem("light_nynorsk", "bilane"), ["bil"]);
    assert_eq!(stem("minimal_norwegian", "bilene"), ["bil"]);
    assert_eq!(stem("spanish", "casas"), ["cas"]);
    assert_eq!(stem("russian", "книги"), ["книг"]);
    // Every language the table names builds.
    for language in [
        "arabic",
        "armenian",
        "basque",
        "bengali",
        "brazilian",
        "bulgarian",
        "catalan",
        "czech",
        "danish",
        "dutch",
        "english",
        "light_english",
        "kstem",
        "porter",
        "porter2",
        "minimal_english",
        "estonian",
        "finnish",
        "light_finnish",
        "light_finish",
        "french",
        "light_french",
        "minimal_french",
        "galician",
        "minimal_galician",
        "german",
        "german2",
        "light_german",
        "minimal_german",
        "greek",
        "hindi",
        "hungarian",
        "light_hungarian",
        "indonesian",
        "irish",
        "italian",
        "light_italian",
        "latvian",
        "lithuanian",
        "norwegian",
        "light_norwegian",
        "minimal_norwegian",
        "light_nynorsk",
        "minimal_nynorsk",
        "persian",
        "portuguese",
        "light_portuguese",
        "minimal_portuguese",
        "portuguese_rslp",
        "romanian",
        "russian",
        "light_russian",
        "spanish",
        "light_spanish",
        "sorani",
        "swedish",
        "light_swedish",
        "turkish",
    ] {
        assert!(!stem(language, "word").is_empty(), "{language}");
    }
    // `plural_english` has no stemmer in the engine, so it is refused.
    assert!(
        error(&[
            ("index.analysis.analyzer.a.tokenizer", &["standard"]),
            ("index.analysis.filter.s.type", &["stemmer"]),
            ("index.analysis.filter.s.language", &["plural_english"]),
        ])
        .contains("plural_english")
    );
}
