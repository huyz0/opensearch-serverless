//! The built-in analyzers a `text` field may name besides `standard`:
//! `keyword`, `whitespace`, `simple`, `stop` and `english`, as OpenSearch's
//! `AnalysisModule` registers them (`StopAnalyzerProvider` takes Lucene's
//! English stop set). The writer and the reader build each from here, so a
//! term indexed and a term searched come from the same analyzer.

use lucene_analysis::core_analysis::{SimpleAnalyzer, StopAnalyzer, WhitespaceAnalyzer};
use lucene_analysis::{Analyzer, CharArraySet, english_stop_words};

/// The names, in the order the analyzers are built.
pub const NAMES: [&str; 5] = ["keyword", "whitespace", "simple", "stop", "english"];

/// Whether `name` is a built-in analyzer other than `standard`.
pub fn is_builtin(name: &str) -> bool {
    NAMES.contains(&name)
}

/// The analyzer `name` names.
pub fn analyzer(name: &str) -> Option<Analyzer> {
    Some(match name {
        "keyword" => Analyzer::keyword(),
        "whitespace" => Analyzer::new(WhitespaceAnalyzer::default()),
        "simple" => Analyzer::new(SimpleAnalyzer),
        "stop" => Analyzer::new(StopAnalyzer::new(std::sync::Arc::new(CharArraySet::from(
            &english_stop_words(),
        )))),
        "english" => Analyzer::new(lucene_analysis::en::EnglishAnalyzer::default()),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terms(name: &str, text: &str) -> Vec<String> {
        analyzer(name)
            .expect("built in")
            .analyze(text)
            .into_iter()
            .map(|t| t.term)
            .collect()
    }

    #[test]
    fn each_analyzer_tokenizes_as_lucene_does() {
        assert_eq!(terms("keyword", "Foo Bar-1"), ["Foo Bar-1"]);
        assert_eq!(terms("whitespace", "Foo  Bar-1\tb"), ["Foo", "Bar-1", "b"]);
        assert_eq!(terms("simple", "Foo Bar-1 b2c"), ["foo", "bar", "b", "c"]);
        assert_eq!(terms("stop", "The Quick and the dead"), ["quick", "dead"]);
        assert_eq!(
            terms("english", "The Running dogs of John's ponies"),
            ["run", "dog", "john", "poni"]
        );
        assert!(analyzer("standard").is_none() && !is_builtin("standard"));
        assert!(NAMES.iter().all(|n| analyzer(n).is_some()));
    }
}
