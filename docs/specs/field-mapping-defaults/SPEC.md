# Field mapping defaults for a named index

Use the mapper parameter tables to serve `include_defaults` on the existing
field mapping reads. Preserve the descriptor and expand only the response.
Check the stock 3.10 parameter serializers against the local stock 3.9
filesystem reference. Synthetic metadata fields remain outside this read.

## Acceptance criteria

- AC-1: Text, keyword, numeric, date, boolean, binary, IP and geo_point responses expose their own defaults. Keep explicit values and omit the unset keyword multi_value flag.
- AC-2: A text field inherits its analyzer into search_analyzer and its search analyzer into search_quote_analyzer. Multi-fields include their defaults under their parent and when selected directly. Plain reads stay sparse.
- AC-3: Charge expansion for every emitted definition including multi-fields. A budget failure returns 429 without a partial result. A mixed wildcard read costs one GET and zero other storage operations.
- AC-4: Unsupported types including knn_vector return an explicit refusal. Keep supported specialized types aligned with their mapper tables.
