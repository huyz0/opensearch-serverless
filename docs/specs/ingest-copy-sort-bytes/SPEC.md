# Ingest `copy`, `sort` and `bytes`

## Serves

Stock-compat report G-24: three more `ingest-common` processors, as `CopyProcessor`, `SortProcessor` and `BytesProcessor` run them.

## Change

- `copy` (`source_field`, `target_field`, `ignore_missing`, `remove_source`, `override_target`): the source value is copied (deep) to the target; a missing source fails unless `ignore_missing`; the same path for both fails; an existing non-null target fails unless `override_target`; `remove_source` removes the source after the copy. Templates in either path are refused at store time.
- `sort` (`field`, `order` `asc`|`desc`, `target_field`): the list is sorted into the target. Strings compare by UTF-16 code unit, integers as `Integer` or `Long`, fractions as `Double`, booleans false first; values of different classes, nulls, lists and objects fail the document (Java throws a `ClassCastException` or NPE for those). A list of fewer than two values is copied as it is. A missing field, a null field and a non-list field fail as Java's messages say.
- `bytes` (`field`, `target_field`, `ignore_missing`): a string such as `1kb`, `10M` or `0` becomes the number of bytes, by `ByteSizeValue.parseBytesSizeValue` (units k, m, g, t, p with or without `b`, powers of 1024, `b`, `-1` and `0` without a unit). A list of strings becomes a list of numbers. Fractions, a missing unit, a value below -1 and an overflow fail with Java's messages.

## Acceptance criteria

- AC-1: `copy` copies a value deeply, honours `ignore_missing`, `remove_source` and `override_target`, and fails as Java does for a missing source, the same path and an existing target.
- AC-2: `copy` refuses a template in a path at store time.
- AC-3: `sort` sorts strings, integers, fractions and booleans in both orders into `target_field`, and refuses an unknown `order` at store time.
- AC-4: `sort` fails a missing, null or non-list field, and a list of mixed or incomparable values.
- AC-5: `bytes` converts every unit with and without `b`, a list, and `target_field`.
- AC-6: `bytes` fails a fraction, a missing unit, a value below -1 and an overflow, and honours `ignore_missing`.
- AC-7: all three are in the list of supported processors.

## Not covered

Java's exact `ClassCastException` text for an unsortable list, integers beyond a long in `sort`, and non-ASCII digits that `Long.parseLong` accepts in `bytes`. No stock node was run: the Java source is the reference.
