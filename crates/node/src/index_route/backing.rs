//! The first backing index of a data stream, created as `PUT /{index}`
//! creates an index but layering the template that wins the stream's name.

use oss_coordinator::indices::create::parse;
use oss_rest::{Request, RestError};

use super::{IndexService, is_bucket_key, refusal, refuse};
use crate::doc_route::scratch::{Caller, Scratch};

impl IndexService {
    /// Whether the catalog's create check lets `name` be created, asked
    /// before any work a create does ahead of its register, so a refused
    /// name costs nothing (a route node beside a stock cluster).
    ///
    /// # Errors
    ///
    /// The check's refusal, with its own status.
    pub(crate) fn check_create(&self, name: &str) -> Result<(), RestError> {
        self.descriptors
            .check_create(name)
            .map_err(|e| super::create_failure(name, "", &e))
    }

    /// Creates the first backing index of the data stream `stream`
    /// (`.ds-<stream>-000001`), layering the template that wins the
    /// stream's name, and mapping `timestamp` as a date unless the template
    /// maps it. Answers the index's uuid.
    pub(crate) fn create_backing(
        &self,
        req: &mut Request<'_>,
        backing: &str,
        stream: &str,
    ) -> Result<(String, String), RestError> {
        let Some(templates) = &self.templates else {
            return Err(no_stream_template(stream));
        };
        let (mut marker, mut doc) = self.scratch(req.body())?;
        let inherited = templates
            .inherited(stream, &mut marker, &mut doc)
            .map_err(refusal);
        drop((marker, doc));
        self.unscratch(req.body());
        let inherited = inherited?;
        let Some(inherited) = inherited.filter(|i| i.is_data_stream()) else {
            return Err(no_stream_template(stream));
        };
        let timestamp = inherited.timestamp_field();
        let uuid = self.stream_index(req, backing, Some(&inherited), &timestamp)?;
        Ok((uuid, timestamp))
    }

    /// Creates the backing index `backing` of an existing data stream, as
    /// [`IndexService::create_backing`] does, under the template that wins
    /// `stream` if there still is one; the timestamp is the stream's own.
    pub(crate) fn create_next_backing(
        &self,
        req: &mut Request<'_>,
        backing: &str,
        stream: &str,
        timestamp: &str,
    ) -> Result<String, RestError> {
        let inherited = match &self.templates {
            Some(templates) => {
                let (mut marker, mut doc) = self.scratch(req.body())?;
                let found = templates
                    .inherited(stream, &mut marker, &mut doc)
                    .map_err(refusal);
                drop((marker, doc));
                self.unscratch(req.body());
                found?
            }
            None => None,
        };
        self.stream_index(req, backing, inherited.as_ref(), timestamp)
    }

    /// Creates the index `name` a rollover of an alias moves to, as
    /// `PUT /{index}` creates it with `asked` as its body (none for no body).
    pub(crate) fn create_rolled(
        &self,
        req: &mut Request<'_>,
        name: &str,
        asked: Option<oss_coordinator::indices::create::CreateRequest>,
    ) -> Result<String, RestError> {
        let asked = match asked {
            Some(asked) => asked,
            None => parse(1, None).map_err(refusal)?,
        };
        self.create_asked(req, name, asked).map(|(uuid, _)| uuid)
    }

    /// The two scratch buffers a template read uses, reserved from the
    /// request-body pool first.
    fn scratch(&self, sc: &mut dyn Scratch) -> Result<(Vec<u8>, Vec<u8>), RestError> {
        sc.reserve(self.buffer_bytes.saturating_mul(2))?;
        // ALLOC: two scratch buffers a create, buffer_bytes each, reserved above.
        Ok((vec![0u8; self.buffer_bytes], vec![0u8; self.buffer_bytes]))
    }

    /// A marker buffer and a document buffer for reading the template sets,
    /// each as large as the format lets its object be (or the buffer, if
    /// less), reserved from the request-body pool; the bytes held come last,
    /// for `release`.
    pub(crate) fn template_scratch(
        &self,
        sc: &mut dyn Scratch,
    ) -> Result<(Vec<u8>, Vec<u8>, usize), RestError> {
        let marker = self.buffer_bytes.min(oss_format::MAX_DOC_SET_MARKER_BYTES);
        let doc = self.buffer_bytes.min(oss_format::MAX_DOC_BYTES);
        let held = marker.saturating_add(doc);
        sc.reserve(held)?;
        // ALLOC: a marker and a document buffer a create, reserved above.
        Ok((vec![0u8; marker], vec![0u8; doc], held))
    }

    /// Gives back what [`Self::scratch`] reserved, once its buffers are
    /// dropped.
    pub(crate) fn unscratch(&self, sc: &mut dyn Scratch) {
        sc.release(self.buffer_bytes.saturating_mul(2));
    }

    fn stream_index(
        &self,
        req: &mut Request<'_>,
        backing: &str,
        inherited: Option<&oss_coordinator::templates::Inherited>,
        timestamp: &str,
    ) -> Result<String, RestError> {
        let mut asked = parse(1, None).map_err(refusal)?;
        if let Some(inherited) = inherited {
            asked = oss_coordinator::indices::create_inherit::inherit(asked, inherited)
                .map_err(refusal)?;
        }
        if !asked.aliases.is_empty() {
            return Err(refuse(
                400,
                "illegal_argument_exception",
                "a data stream's templates cannot carry aliases",
            ));
        }
        asked.mapping = Some(with_timestamp(asked.mapping.take(), timestamp)?);
        crate::create_settings::refuse_others(&asked.settings, is_bucket_key)?;
        let identity = req.identity().cloned();
        self.build(
            &mut Caller::new(req.body(), identity.as_ref()),
            backing,
            asked,
            &[],
            None,
        )
    }
}

fn no_stream_template(stream: &str) -> RestError {
    // ALLOC: error path; one message.
    refuse(
        400,
        "illegal_argument_exception",
        format!("no matching index template found for data stream [{stream}]"),
    )
}

/// `mapping`, a JSON object or none, with `timestamp` mapped as a date
/// under it.
fn with_timestamp(mapping: Option<String>, timestamp: &str) -> Result<String, RestError> {
    use oss_coordinator::templates::merge_mappings;
    use oss_doc::mapping::json::{Json, parse as parse_json};
    // ALLOC: the default mapping of one create, bounded by the name.
    let mut merged = vec![(
        "properties".to_owned(),
        Json::Obj(vec![(
            timestamp.to_owned(),
            Json::Obj(vec![("type".to_owned(), Json::Str("date".to_owned()))]),
        )]),
    )];
    if let Some(text) = mapping {
        let Ok(Json::Obj(own)) = parse_json(text.as_bytes()) else {
            return Err(refuse(400, "malformed_body", "mappings must be an object"));
        };
        merge_mappings(&mut merged, &own);
    }
    Ok(Json::Obj(merged).to_json())
}
