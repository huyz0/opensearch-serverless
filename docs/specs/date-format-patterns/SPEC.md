# Spec: date field format patterns on the write side

A `date` field with a `format` other than the default, the epoch formats and `yyyy/MM/dd [HH:mm:ss]` was refused as unsupported, so user mappings with `yyyy-MM-dd HH:mm:ss` or `dd/MM/yyyy` could not be created (compat report M-27).

## Acceptance criteria

- AC-1: a `date` field accepts a `java.time` pattern of the letters `y`/`u` (one, two or four), `M`, `d`, `H`, `m`, `s` (one or two), `S` (a fraction of that many digits) and quoted or punctuation literals, alone or in a `||` list with the other formats, and indexes its text as UTC milliseconds.
- AC-2: it accepts the named formats `strict_date`, `strict_year_month_day`, `strict_year_month`, `strict_year`, `basic_date`, `strict_date_hour`, `strict_date_hour_minute`, `strict_date_hour_minute_second`, `strict_date_hour_minute_second_millis`, `strict_date_hour_minute_second_fraction`, `strict_date_time` and `strict_date_time_no_millis`.
- AC-3: text the pattern does not match, or a field out of range, fails the document; a day the month lacks fails with `Invalid date 'FEBRUARY 30'` for a pattern, as stock does.
- AC-4: a pattern with another letter (a zone name, a month name, am/pm, a week field), a repeated field, or no year stays refused as unsupported.

## Cost

None: the pattern is read once with the mapping.

## Not covered

Reading a query's date bounds in such a field's format, and printing its values with it, are not served here: a query on a date field with a non-default `format` is still refused by the reader with its existing message. Named formats that are not strict, and the week and ordinal ones, stay refused. The failure message for a named format with a bad day is the generic one, not stock's.
