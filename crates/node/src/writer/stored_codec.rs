//! The stored-field codec selected by the index descriptor.

use oss_writer::index::knn::StoredFieldsCodec;
use oss_writer::mapping::json::{Json, parse};

/// A missing or unknown codec keeps the default used by older descriptors.
pub(super) fn of(settings: &[u8]) -> StoredFieldsCodec {
    let Ok(Json::Obj(members)) = parse(settings) else {
        return StoredFieldsCodec::Default;
    };
    match super::publish_age::find(&members, "index.codec") {
        Some(Json::Str(name)) if matches!(name.as_str(), "best_compression" | "zlib") => {
            StoredFieldsCodec::BestCompression
        }
        Some(Json::Str(name)) if name == "zstd" => StoredFieldsCodec::Zstd,
        Some(Json::Str(name)) if name == "zstd_no_dict" => StoredFieldsCodec::ZstdNoDict,
        _ => StoredFieldsCodec::Default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_codec_accepts_flat_and_nested_names() {
        assert_eq!(of(br#"{"index.codec":"zstd"}"#), StoredFieldsCodec::Zstd);
        assert_eq!(
            of(br#"{"index":{"codec":"zstd_no_dict"}}"#),
            StoredFieldsCodec::ZstdNoDict
        );
        assert_eq!(
            of(br#"{"index.codec":"default"}"#),
            StoredFieldsCodec::Default
        );
        assert_eq!(of(b""), StoredFieldsCodec::Default);
        assert_eq!(
            of(br#"{"index.codec":"best_compression"}"#),
            StoredFieldsCodec::BestCompression
        );
        assert_eq!(
            of(br#"{"index":{"codec":"zlib"}}"#),
            StoredFieldsCodec::BestCompression
        );
        assert_eq!(of(br#"{"index.codec":"lz4"}"#), StoredFieldsCodec::Default);
    }
}
