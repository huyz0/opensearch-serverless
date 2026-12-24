//! The search shard phases: `ShardSearchRequest`, `QuerySearchResult`,
//! `FetchSearchResult`, can-match and free-context.
//!
//! This module also owns what both search and aggregation results carry:
//! `SearchHits`, `TopDocs` and sort values (`Lucene.readTopDocs`,
//! `readSortValue`). The aggregation codecs import them from here.
