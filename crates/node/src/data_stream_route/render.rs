//! Streams the metadata of the selected data streams.

use std::collections::BTreeMap;
use std::io::Write;

use oss_format::AliasRecord;
use oss_mem::Reservation;
use oss_rest::{JSON, Length, Response, RestError, write_json_str};

pub(super) struct Row {
    name: String,
    timestamp: Option<String>,
    generation: i64,
    pub(super) indices: Vec<String>,
}

pub(super) struct BackingUuid {
    value: String,
    _storage: Reservation,
}

impl BackingUuid {
    pub(super) fn new(value: String, storage: Reservation) -> Self {
        Self {
            value,
            _storage: storage,
        }
    }
}

impl Row {
    pub(super) fn retained_bytes(alias: &AliasRecord<'_>) -> usize {
        let mut bytes = alias
            .name
            .len()
            .saturating_add(alias.timestamp_field.as_ref().map_or(0, |s| s.len()));
        for index in &alias.indices {
            bytes = bytes
                .saturating_add(index.len())
                .saturating_add(size_of::<String>());
        }
        bytes
    }

    pub(super) fn own(alias: AliasRecord<'_>) -> Self {
        // ALLOC: one name, one timestamp and an admitted list of backing names.
        Self {
            name: alias.name.into_owned(),
            timestamp: alias.timestamp_field.map(|field| field.into_owned()),
            generation: alias.generation,
            indices: alias
                .indices
                .into_iter()
                .map(std::borrow::Cow::into_owned)
                .collect(),
        }
    }

    fn write(
        &self,
        out: &mut impl Write,
        template: Option<&str>,
        uuids: &BTreeMap<&str, Option<BackingUuid>>,
    ) -> std::io::Result<()> {
        out.write_all(b"{\"name\":")?;
        write_json_str(out, &self.name)?;
        out.write_all(b",\"timestamp_field\":{\"name\":")?;
        write_json_str(out, self.timestamp.as_deref().unwrap_or("@timestamp"))?;
        out.write_all(b"},\"indices\":[")?;
        let mut red = false;
        for (n, index) in self.indices.iter().enumerate() {
            let uuid = uuids.get(index.as_str()).and_then(Option::as_ref);
            if n > 0 {
                out.write_all(b",")?;
            }
            out.write_all(b"{\"index_name\":")?;
            write_json_str(out, index)?;
            out.write_all(b",\"index_uuid\":")?;
            write_json_str(out, uuid.map_or("_na_", |uuid| uuid.value.as_str()))?;
            out.write_all(b"}")?;
            red |= uuid.is_none();
        }
        let status = if red { "RED" } else { "GREEN" };
        write!(
            out,
            "],\"generation\":{},\"status\":\"{status}\"",
            self.generation
        )?;
        if let Some(template) = template {
            out.write_all(b",\"template\":")?;
            write_json_str(out, template)?;
        }
        out.write_all(b"}")
    }
}

pub(super) fn send<'a>(
    resp: &mut Response<'_>,
    rows: impl Iterator<Item = (&'a Row, Option<&'a str>)>,
    uuids: &BTreeMap<&str, Option<BackingUuid>>,
) -> Result<(), RestError> {
    let mut out = resp.start(200, Some(JSON), Length::Chunked, &[])?;
    out.write_all(b"{\"data_streams\":[")?;
    for (n, (row, template)) in rows.enumerate() {
        if n > 0 {
            out.write_all(b",")?;
        }
        row.write(&mut out, template, uuids)?;
    }
    out.write_all(b"]}")?;
    out.finish()
}
