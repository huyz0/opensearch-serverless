# `_scripts/painless/_execute`, the default context

## Serves

Stock-compat gap: `POST|GET /_scripts/painless/_execute` (Dashboards' script debugger, `client.scriptsPainlessExecute`) was not routed.

## Change

- The default `painless_test` context: `{"script":{"source","params"[,"lang":"painless"]}[,"context":"painless_test"]}` runs the script over `params` alone (lucene-rust `painless_test::evaluate`, the ingest front end, checker and VM) and answers `{"result":"<text>"}`, the value as `Objects.toString` gives it (`null` for no value).
- A compile failure or a thrown exception is 400 `script_exception` (`compile error` / `runtime error`) naming the cause and the script.
- Refused 501: the `filter` and `score` contexts, `context_setup`, a stored script `id`. A `lang` other than `painless`, an unknown field, an empty source or a body that is not an object is 400.
- With `serverless.scripting.painless.native_compile` off it is 501, as the other Painless users are.
- The body is bounded by `script.max_size_in_bytes` (65,535). The route needs the all-access role.

## S3 request budget

None: the route reads nothing and writes nothing.

## Acceptance criteria

- AC-1: a script's value is answered as text, for an integer division, a double, a list, and `null`.
- AC-2: a compile error and a throw are 400 `script_exception`; the other contexts, `context_setup` and a stored `id` are 501; malformed bodies are 400.
- AC-3: with native compile off the route is 501.

## Differs

The `script_exception` body is `{"error":{"type":"script_exception","reason":"..."}}` with the cause in the reason, not core's `script_stack`/`position` detail. The `ctx` variable is undefined, as in core's `painless_test`.
