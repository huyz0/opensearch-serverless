//! The reader's field parameters and the segment access they select.

use super::{
    Engine, Fetch, Field, FieldType, Kind, KnnField, MAX_FIELDS, Mapping, MappingError, Parser,
};

impl Mapping {
    /// One field's definition: on its start, reads to its end.
    pub(super) fn field(
        &mut self,
        p: &mut Parser<'_>,
        (name, multi_of): (&str, Option<&str>),
        pins: &[String],
    ) -> Result<(), MappingError> {
        let mut fetch = Fetch::default();
        let mut ty = None;
        let mut indexed = true;
        let mut doc_values = None;
        let mut options = None;
        let mut dimension = None;
        let mut scaling = None;
        let mut space = None;
        let mut byte = false;
        let mut plain_float = true;
        let mut half_float = false;
        let mut binary = false;
        let mut plain_storage = true;
        let mut engine = None;
        let mut ann_method = false;
        let mut method = None;
        let mut model = None;
        let mut positive = true;
        let mut relations = None;
        let mut alias_path = None;
        let mut format = None;
        let mut normalizer = None;
        let (mut analyzer, mut search, mut quote) = (None, None, None);
        while let Some(Kind::FieldName) = p.next_token() {
            let key = p.text();
            p.next_token();
            let text = p.text();
            match key {
                "type" => ty = Some(text),
                "path" => alias_path = Some(text),
                "index" => indexed = text != "false",
                "doc_values" => doc_values = Some(text != "false"),
                "dimension" => dimension = text.parse::<u32>().ok(),
                "scaling_factor" => scaling = text.parse::<f64>().ok(),
                "space_type" => space = Some(text),
                "data_type" => {
                    byte = text.eq_ignore_ascii_case("byte");
                    half_float = text.eq_ignore_ascii_case("half_float");
                    binary = text.eq_ignore_ascii_case("binary");
                    plain_float = text.eq_ignore_ascii_case("float");
                }
                "mode" => plain_storage &= text == "in_memory",
                "compression_level" => plain_storage &= text == "1x",
                "model_id" => model = Some(text),
                "positive_score_impact" => positive = text != "false",
                "relations" if p.current_token() == Some(Kind::StartObject) => {
                    relations = Some(crate::mapping_types::read_relations(p));
                }
                "method" if p.current_token() == Some(Kind::StartObject) => {
                    ann_method = true;
                    while let Some(Kind::FieldName) = p.next_token() {
                        let inner = p.text();
                        p.next_token();
                        match inner {
                            "space_type" => space = Some(p.text()),
                            "engine" => engine = Some(p.text()),
                            "name" => method = Some(p.text()),
                            "parameters" if p.current_token() == Some(Kind::StartObject) => {
                                while p.next_token() == Some(Kind::FieldName) {
                                    plain_storage &= p.text() != "encoder";
                                    p.next_token();
                                    p.skip_children();
                                }
                            }
                            _ => {}
                        }
                        p.skip_children();
                    }
                }
                "analyzer" => analyzer = Some(text),
                "search_analyzer" => search = Some(text),
                "search_quote_analyzer" => quote = Some(text),
                "format" => format = Some(text),
                "normalizer" => normalizer = Some(text),
                "ignore_above" => fetch.ignore_above = text.parse().ok(),
                // A `geo_point`'s, as the writer keeps it: `{"lat":..,"lon":..}`. The
                // `fields` API does not read it, so it is skipped.
                "null_value" if p.current_token() == Some(Kind::StartObject) => {
                    p.skip_children();
                }
                "null_value" => fetch.unserved = Some("null_value"),
                "store" if text == "true" => fetch.stored = true,
                "ignore_malformed" if text == "true" => fetch.ignore_malformed = true,
                "coerce" if text == "false" => fetch.unserved = Some("coerce"),
                "ignore_z_value" if text == "false" => fetch.strict_z = true,
                "index_prefixes" => {
                    fetch.unserved = Some("index_prefixes");
                    p.skip_children();
                }
                "index_phrases" if text == "true" => fetch.unserved = Some("index_phrases"),
                "copy_to" => self.copy_to(p),
                "properties" => {
                    // ALLOC: one prefix an object field, at most MAX_FIELDS.
                    let prefix = format!("{name}.");
                    self.properties(p, (&prefix, None), pins)?;
                }
                "fields" => {
                    // ALLOC: one prefix a field with multi-fields, at most MAX_FIELDS.
                    let prefix = format!("{name}.");
                    self.properties(p, (&prefix, Some(name)), pins)?;
                }
                _ => p.skip_children(),
            }
        }
        if let Some(text) = format {
            match crate::mapping_dates::DateFormats::of(text).filter(|_| ty == Some("date")) {
                Some(f) => {
                    fetch.date_format = Some(f);
                    fetch.unserved = Some("format");
                    // ALLOC: one name a pattern date field, at most MAX_FIELDS.
                    self.pattern_dates.insert(name.to_owned());
                }
                None => options = options.or(Some("format")),
            }
        }
        if ty == Some("alias") {
            return self.alias(name, alias_path);
        }
        if ty == Some("nested") {
            if self.nested.len() >= MAX_FIELDS {
                // ALLOC: error path; one message.
                return Err(MappingError(format!("more than [{MAX_FIELDS}] fields")));
            }
            // ALLOC: one path a nested object, at most MAX_FIELDS.
            self.nested.insert(name.to_owned());
            // ALLOC: one path a nested object, at most MAX_FIELDS.
            self.objects.insert(name.to_owned());
            return Ok(());
        }
        let Some(ty) = ty.filter(|t| *t != "object") else {
            // An object field, typed or not: its sub-fields are already in.
            if self.objects.len() < MAX_FIELDS {
                // ALLOC: one path an object, at most MAX_FIELDS.
                self.objects.insert(name.to_owned());
            }
            return Ok(());
        };
        // A pin the index holds, named by the analyzer and by no other
        // search analyzer, is how the field is searched.
        let text_ty = matches!(ty, "text" | "match_only_text");
        let known =
            |a: &str| pins.iter().any(|p| p == a) || oss_doc::lucene::builtin::is_builtin(a);
        let standard = |a: &str| matches!(a, "standard" | "default");
        let named = [analyzer, search, quote];
        // Built-in and index-defined analyzers may differ between index and
        // search time; a pin's module reads and searches a field alike.
        let split = text_ty
            && named.iter().flatten().any(|a| known(a))
            && named
                .iter()
                .flatten()
                .all(|a| (known(a) || standard(a)) && !a.starts_with(oss_ext::pin::NAME_PREFIX));
        let mut quote_analyzer = None;
        let mut search_analyzer = None;
        fn norm(a: Option<&str>) -> Option<&str> {
            a.filter(|a| !matches!(*a, "standard" | "default"))
        }
        let pinned = if split {
            let search_eff = search.or(analyzer);
            let quote_eff = quote.or(search).or(analyzer);
            if norm(quote_eff) != norm(search_eff) {
                // ALLOC: one name a field, at most MAX_FIELDS.
                quote_analyzer = Some(quote_eff.unwrap_or("standard").to_owned());
            }
            if norm(search_eff) != norm(analyzer) || quote_analyzer.is_some() {
                // ALLOC: one name a field, at most MAX_FIELDS.
                search_analyzer = Some(search_eff.unwrap_or("standard").to_owned());
            }
            norm(analyzer)
        } else {
            analyzer
                .filter(|a| text_ty && known(a))
                .filter(|a| search.is_none_or(|s| s == *a) && quote.is_none_or(|q| q == *a))
        };
        if pinned.is_none() && !split {
            if analyzer.is_some_and(|a| a != "standard") {
                options = options.or(Some("analyzer"));
            }
            if search.is_some_and(|a| a != "standard") {
                options = options.or(Some("search_analyzer"));
            }
            if quote.is_some() {
                options = options.or(Some("search_quote_analyzer"));
            }
        }
        match normalizer {
            None | Some("default") => {}
            // A `wildcard` field's built-in `lowercase` normalizer lower-cases its patterns.
            Some("lowercase") if ty == "wildcard" => fetch.lowercase = true,
            Some(_) => options = Some("normalizer"),
        }
        // A keyword's normalizer the index defines: the field stays
        // unsupported for every query but the ones that normalise a value.
        let normalizer_name = normalizer.filter(|n| {
            ty == "keyword"
                && (*n == "lowercase"
                    || pins.iter().any(|p| {
                        p.strip_prefix(oss_doc::mapping::analyzers::NORMALIZER_PREFIX) == Some(*n)
                    }))
        });
        let is_knn = ty == "knn_vector";
        if ty == "join" {
            fetch.unserved = Some("join");
            let (fields, join) =
                crate::mapping_types::join_fields(name, relations.unwrap_or_default());
            self.fields.extend(fields);
            self.join = Some(join);
        }
        let rank_feature = (ty == "rank_feature" && options.is_none()).then_some(positive);
        let ty = FieldType::of(ty, options, scaling);
        if self.fields.len() >= MAX_FIELDS {
            // ALLOC: error path; one message.
            return Err(MappingError(format!("more than [{MAX_FIELDS}] fields")));
        }
        let model = model.filter(|_| is_knn);
        if let Some(id) = model {
            // ALLOC: one entry a model-mapped field, at most MAX_FIELDS.
            self.models.insert(name.to_owned(), id.to_owned());
        }
        self.fields.insert(
            // ALLOC: one name a field, at most MAX_FIELDS.
            name.to_owned(),
            Field {
                ty,
                // ALLOC: one name a pinned field, at most MAX_FIELDS.
                analyzer: pinned.map(str::to_owned),
                search_analyzer,
                quote_analyzer,
                // ALLOC: one name a normalized field, at most MAX_FIELDS.
                normalizer: normalizer_name.map(str::to_owned),
                indexed,
                doc_values: doc_values.unwrap_or(true),
                rank_feature,
                fetch: Fetch {
                    // ALLOC: one name a multi-field, at most MAX_FIELDS.
                    parent: multi_of.map(str::to_owned),
                    ..fetch
                },
                // A model-mapped field holds no dimension: the model does.
                knn: dimension
                    .or(model.map(|_| 0))
                    .filter(|_| is_knn)
                    .map(|dimension| {
                        let mut field = KnnField::named(
                            dimension,
                            space,
                            model
                                .map(|_| "faiss")
                                .or(engine)
                                // The plugin's default engine for a binary field is Faiss.
                                .or(binary.then_some("faiss")),
                        )
                        .with_byte(byte)
                        .with_binary(binary)
                        .with_half_float(half_float);
                        field.disk_hnsw =
                            field.engine == Engine::Extended && method == Some("disk_hnsw");
                        field.exact_only = self.exact_knn
                            && doc_values == Some(true)
                            && !ann_method
                            && model.is_none();
                        field.supports_rescore = engine == Some("lucene")
                            && method == Some("hnsw")
                            && model.is_none()
                            && plain_float
                            && plain_storage;
                        field
                    }),
            },
        );
        Ok(())
    }
}
