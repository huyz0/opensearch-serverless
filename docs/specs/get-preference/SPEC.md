# Spec: `preference` on a document get

Stock `GET|HEAD /{index}/_doc/{id}` and `/_source/{id}` take `preference`; clients send it. Here it was refused as an unrecognized parameter (compat report G-04).

## Acceptance criteria

- AC-1: `preference` is accepted on the document and source gets, with any value, and changes nothing: a document has one copy a node reads, so there is nothing to prefer.

## Cost

None: no request is added and the value is not read.

## Not covered

`stored_fields` stays refused (it changes the answer); `version` and `version_type` are served ([get-version](../get-version/SPEC.md)).
