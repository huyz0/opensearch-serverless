//! Applies the descriptor's static query-cache setting to Lucene segment cores.

use lucene_search::directory_reader::DirectoryReader;
use oss_format::Setting;

use crate::IndexMeta;

pub(crate) fn apply(reader: &DirectoryReader, meta: &IndexMeta) {
    if matches!(
        meta.settings.get("index.queries.cache.enabled"),
        Some(Setting::Value(value)) if value == "false"
    ) {
        reader.disable_query_caching();
    }
}
