# Cat tables draw a null as stock does

Compat row S-30: every cat table drew a cell it had no value for as the string `null`, in text and in JSON. Stock 3.10.0 (recorded: an unassigned replica's `ip` and `node` in `_cat/shards`) draws it blank in text and as a JSON `null`, so a client reading `"ip": null` or splitting columns got a string and a shifted row.

## Change

- A table cell can be null (`table::NULL`, a NUL character no value can hold). Text draws it as nothing (the column still pads to its widest drawn cell); JSON draws `null`, not `"null"`.
- Sorting is unchanged: nulls first, numbers as numbers, then text.
- Applies to every table built on the shared `Table`: `_cat/indices` and `_cat/shards` size and document columns that cannot be read, `_cat/nodes` cells a lease cannot fill, `_cat/segments`, `_list/*`.
- The `next_token null` line of a page is stock's text and stays.
- **Differs:** none known; a cell holding the text `null` (an index named `null`) stays a string.

No request changes.

## Acceptance criteria

- AC-1: a null cell is blank in text and JSON `null`, and the column pads to the widest drawn cell.
- AC-2: sorting puts nulls first, numbers as numbers.
- AC-3: an unreadable commit's `store`, `docs.count`, `docs.deleted` and `docs` cells are blank in text and JSON `null`.

## S3 request budget

Unchanged (0 requests).
