# `binary` field type

## Serves

Stock-compat gap M-3: a mapping or template naming `type: binary` was refused as an unsupported type.

## Change

- A `binary` field is accepted with `meta`, `store` and `doc_values` (`BinaryFieldMapper.getParameters`, in its order). `store: true` and `doc_values: true` are 501-style refusals ("unsupported") at mapping time: they would write the bytes as a field, which this node does not do.
- A document value must be base64 as Jackson's default variant reads it (standard alphabet, padding required, whitespace skipped); `null` adds nothing; any other JSON value, and a string that is not base64, is a 400 `mapper_parsing_exception` naming the field.
- With the defaults the value lives in `_source` alone and adds no Lucene field, as stock does. The field is not searchable: a query on it is refused by name (`a [binary] field`), as the reader already refuses any type it does not search. `_source` retrieval and `GET` return the value.

## S3 request budget

None added: the type adds no field, no blob and no request.

## Acceptance criteria

- AC-1: a `binary` mapping is accepted and renders as `binary`.
- AC-2: a base64 value, `null` and an empty string add no field and drop nothing else of the document.
- AC-3: a value that is not base64 (bad character, bad padding, a number, an object) is refused naming the field.
- AC-4: `doc_values: true` and `store: true` are refused as unsupported; `false` is accepted.
- AC-5: a booted node indexes a document with a binary value, returns it from `GET` and `_search`, refuses a bad value with 400, and refuses a `term` query on the field by name.

## Differs

The text of a bad-base64 error is ours, not Jackson's. Doc values and a stored binary are not written.
