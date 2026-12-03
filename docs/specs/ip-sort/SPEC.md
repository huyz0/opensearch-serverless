# ip field: sorting

## Serves

Sorting hits on an `ip` field, which the reader refused, and paging after an address with `search_after`: a table of hosts ordered by address.

## Change

At OpenSearch 3.10.0 an `ip` field sorts by its sorted-set bytes (`IpFieldType.fielddataBuilder`), as a keyword sorts by its terms, and `DocValueFormat.IP` writes and reads the sort value:

- The sort is the keyword sort over the field's 16-byte doc values: `order`, `missing` `_first` and `_last`, and `mode` `min` and `max` as for a keyword. `avg`, `sum` and `median` and `numeric_type` are refused with stock's messages for a field that is not a number; another `missing` value stays refused as not supported yet.
- A hit's sort value is the address as `toAddrString` writes it, `null` without one. The coordinator merges shards' hits by the bytes, so IPv4 addresses (mapped into IPv6) sort before IPv6 ones.
- A `search_after` value for the key is read by `InetAddresses.forString`; text that is not an address is refused with stock's "'x' is not an IP string literal.".
- Under a nested sort the key joins as a keyword's.

## Acceptance criteria

- AC-1: hits sort by address, ascending and descending, across two shards, a hit without an address last unless `missing` is `_first`.
- AC-2: each hit's sort value is its address's text, or `null`.
- AC-3: `search_after` with an address, in any text form, pages after it; text that is not an address is refused with stock's message.
- AC-4: `mode: avg` on the field is refused with stock's message.

## Test plan

`crates/node/tests/server/boot_ip_search.rs`.

## S3 request budget

None: the sort reads doc values of segments the search already opens. LIST 0, HEAD 0, PUT 0, GET 0 beyond the search's own.

## Memory and CPU

16 bytes a hit's key, where a keyword's is its term's length; the comparator is the keyword's.

## Switch

None: the sort was refused before.

## Risks

None known beyond the keyword sort's own.
