# `match_only_text` field type

## Serves

Stock-compat gap M-4: a mapping or template naming `type: match_only_text` (the default text type of several stock log and observability templates) was refused as unsupported.

## Change

- `match_only_text` is accepted wherever `text` is (properties, multi-fields, dynamic templates) with the text parameters. The mapping, `_mapping`, templates and `_field_caps` show it under its own name; changing a field between `text` and `match_only_text` is a merge conflict, as a type change is.
- The field is indexed and searched exactly as a `text` field: with positions and norms. Every query a text field answers, it answers here (match, match_phrase, term, query_string, highlight).

## S3 request budget

None added: no new field, blob or request.

## Acceptance criteria

- AC-1: a `match_only_text` mapping is accepted and renders under its own name, as a field, a multi-field and a dynamic-template mapping.
- AC-2: a merge between `text` and `match_only_text` is refused as a type change; `match_only_text` with itself merges.
- AC-3: a booted node indexes a document, answers `match` and `match_phrase` on the field, and `_field_caps` reports `match_only_text`.

## Differs

Stock indexes only document ids, scores terms as constants and checks phrases against `_source`. Here the field keeps positions and norms (more index bytes), so scores are BM25 scores rather than constants. A parameter stock does not accept on the type (`norms`, `index_options`, `store`, `index`) is accepted here as on `text`.
