//! The segment format settings in an index descriptor.

use oss_writer::index::knn::{StoredFieldsCodec, WriterFormat};
use oss_writer::mapping::json::{Json, parse};

/// A missing or unknown codec keeps the default used by older descriptors.
pub(crate) fn of(settings: &[u8]) -> WriterFormat {
    let Ok(Json::Obj(members)) = parse(settings) else {
        return WriterFormat::default();
    };
    let stored_fields = match super::publish_age::find(&members, "index.codec") {
        Some(Json::Str(name)) if matches!(name.as_str(), "best_compression" | "zlib") => {
            StoredFieldsCodec::BestCompression
        }
        Some(Json::Str(name)) if name == "zstd" => StoredFieldsCodec::Zstd,
        Some(Json::Str(name)) if name == "zstd_no_dict" => StoredFieldsCodec::ZstdNoDict,
        _ => StoredFieldsCodec::Default,
    };
    let index_knn = match super::publish_age::find(&members, "index.knn") {
        Some(Json::Bool(enabled)) => *enabled,
        Some(Json::Str(enabled)) => enabled.trim() != "false",
        _ => true,
    };
    WriterFormat {
        stored_fields,
        index_knn,
        ..WriterFormat::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_knn_uses_the_index_setting() {
        assert!(of(b"{}").index_knn);
        assert!(of(br#"{"index.knn":true}"#).index_knn);
        assert!(!of(br#"{"index":{"knn":false}}"#).index_knn);
        assert!(!of(br#"{"index.knn":"false"}"#).index_knn);
    }

    #[test]
    fn descriptor_codec_accepts_flat_and_nested_names() {
        assert_eq!(
            of(br#"{"index.codec":"zstd"}"#).stored_fields,
            StoredFieldsCodec::Zstd
        );
        assert_eq!(
            of(br#"{"index":{"codec":"zstd_no_dict"}}"#).stored_fields,
            StoredFieldsCodec::ZstdNoDict
        );
        assert_eq!(
            of(br#"{"index.codec":"default"}"#).stored_fields,
            StoredFieldsCodec::Default
        );
        assert_eq!(of(b"").stored_fields, StoredFieldsCodec::Default);
        assert_eq!(
            of(br#"{"index.codec":"best_compression"}"#).stored_fields,
            StoredFieldsCodec::BestCompression
        );
        assert_eq!(
            of(br#"{"index":{"codec":"zlib"}}"#).stored_fields,
            StoredFieldsCodec::BestCompression
        );
        assert_eq!(
            of(br#"{"index.codec":"lz4"}"#).stored_fields,
            StoredFieldsCodec::Default
        );
    }
}
