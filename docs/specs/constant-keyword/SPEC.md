# `constant_keyword` field type

## Serves

Stock-compat gap M-5: a mapping or template naming `type: constant_keyword` was refused as unsupported.

## Change

- `constant_keyword` is read as `ConstantKeywordFieldMapper` reads it: `value` is required and must be a string, no other parameter is taken (`unknown parameter`), it is not a multi-field, and its value cannot be changed by a mapping update.
- A document value other than the mapping's, or a null, is a 400; a document with no value is accepted.
- The field is a keyword here that every document carries with the mapping's value, so `term`, `terms`, `prefix`, `wildcard`, `regexp`, `range`, `exists`, sorting and aggregations answer as the Java does (all documents match the value, none matches another). The mapping, `_mapping` and `_field_caps` show it as `constant_keyword`.
- Inside a `nested` object it is refused as unsupported.

## S3 request budget

None added: one keyword term in each document's segment, no extra blob or request.

## Acceptance criteria

- AC-1: `value` is required, must be a string, and no other parameter is accepted; the mapping renders as `{"type":"constant_keyword","value":...}`.
- AC-2: a document with another value or a null is refused; one without the field, or with the value, parses and carries the value.
- AC-3: a merge changing `value` is refused; the same value merges.
- AC-4: a booted node answers `term`, `prefix`, `exists` and `terms` on the field for every document, none for another value, refuses a wrong value on write, and reports `constant_keyword` in `_field_caps`.
- AC-5: a `constant_keyword` under a `nested` object, directly or through a plain object, is refused as unsupported; under a plain object it is accepted.

## Differs

The write errors name the field only in the outer `failed to parse field` text, not inside the message. Each document stores the value as a keyword term (stock stores nothing); `_source` is returned as written, without the constant when the document omitted it.
