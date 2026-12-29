#!/usr/bin/env python3
"""A built-in analyzer is built only where a pinned field is already handled.

An index can pin a module as a field's analyzer (ADR 0053), and a node must
never analyse that field's text with a built-in one. Each shipped site that
builds a built-in analyzer in `crates/node/src`, `crates/reader/src` or `crates/search/src` is
listed here after being checked to route a pinned field to its module (or
refuse it): a query site hands pinned fields to `PinnedTokens`, highlighting
refuses them, and `_analyze` offers only the two built-in names. A new site
fails until it is reviewed and added. Test files are not scanned.

Cannot catch: an analyzer built through a helper that hides the constructor.
"""
import re
import sys

from checklib import read, report, tracked

CONSTRUCTOR = re.compile(r"\bAnalyzer::(standard|keyword|simple|whitespace|stop)\b")
SITES = {
    "crates/node/src/search_handle.rs",
    "crates/node/src/search_analyze.rs",
    "crates/node/src/search_count.rs",
    "crates/search/src/explain_api.rs",
    "crates/node/src/search_frozen.rs",
    "crates/node/src/search_render.rs",
    # Never judges an index that pins an analyzer: its shards are searched.
    "crates/node/src/search_prune.rs",
    "crates/node/src/search_scroll.rs",
    "crates/node/src/search_scroll_page.rs",
    "crates/node/src/search_shard.rs",
    "crates/node/src/search_validate.rs",
    # Only checks that a stored percolator query builds; a pinned field's
    # text is read as no tokens, and the reader verifies with its module.
    "crates/node/src/writer/percolator_check.rs",
    "crates/search/src/dsl/queries/query_string_build.rs",
    "crates/search/src/fetch/highlight.rs",
    # Visits and validates vector clauses without building lexical queries.
    "crates/search/src/knn/effort.rs",
    "crates/search/src/pinned.rs",
    # Builds with no pinned tokens, so a query on a pinned field is refused;
    # a migration's subset names only keyword, numeric, date and boolean
    # fields.
    "crates/search/src/subset_count.rs",
    # A stock index pins no module: it builds with no pinned tokens, so a
    # query on a pinned field would be refused, as above.
    "crates/node/src/stock/stock_shards/search.rs",
    # Highlights percolated documents only on an index that pins no
    # analyzer: one that does is refused before the response starts.
    "crates/search/src/percolate_highlight.rs",
    # Builds only the document-level security filter of the lookup, its
    # pinned fields read through the shard's modules; a field whose analyzer
    # is pinned is refused before its vectors are computed.
    "crates/search/src/termvectors_api.rs",
}
ROOTS = ("crates/node/src/", "crates/reader/src/", "crates/search/src/")


def is_test(rel):
    return rel.endswith(("_tests.rs", "/tests.rs")) or "/tests/" in rel


def main():
    hits = []
    for rel in tracked({".rs"}):
        if not rel.startswith(ROOTS) or is_test(rel) or rel in SITES:
            continue
        for n, line in enumerate(read(rel).splitlines(), 1):
            if CONSTRUCTOR.search(line):
                hits.append(f"{rel}:{n}: builds a built-in analyzer where no pinned field is handled; "
                            "route a pinned field to its module or refuse it, then list the file in SITES")
    return report("check-analyzer-sites", hits)


if __name__ == "__main__":
    sys.exit(main())
