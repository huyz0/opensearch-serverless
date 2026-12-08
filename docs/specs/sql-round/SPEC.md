# round in the select list

`round(x)` and `round(x, digits)` in a SQL select list and a PPL `eval`, as the stock plugin answers them (stock 3.10.0 recorded in `fixtures/sql`).

## Acceptance criteria

- AC-1: a double rounds half away from zero to the digits (a negative count rounds to tens, hundreds), and keeps the double type.
- AC-2: a whole number keeps its type; a non-negative digit count leaves it as it is, a negative one rounds it half away from zero, and a result that does not fit is null.
- AC-3: a text value or a digit count outside -300..=300 is null; a call with no argument or three is refused.
