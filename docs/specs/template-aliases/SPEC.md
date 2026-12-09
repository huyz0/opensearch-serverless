# Template aliases and template settings checked at PUT

## Serves

Stock-compat report I-14 (aliases in a template) and T-3 (template settings validated when the template is stored, not at every create).

## Change

- `template.aliases` of an index or component template (and `aliases` of a legacy `_template`) is stored. A create that a template matches adds the new index to each alias, with the create body's own step ([create-aliases](../create-aliases/SPEC.md)). Component templates apply in `composed_of` order, then the index template; an alias of a later one replaces the earlier of its name; an alias of the create body replaces the template's of its name.
- A template is refused when stored (501 `unsupported_template`) if an alias name is a placeholder (`{index}`), a pattern or a list, or an alias carries `filter`, `routing` or `is_hidden: true`; an alias that is not an object is 400.
- `template.settings` is checked when the template is stored with the keys a create reads: a key a create refuses (501 `unsupported_index_option`) is refused at the PUT, for `_index_template`, `_component_template` and legacy `_template`. `number_of_shards` and `number_of_replicas` are handled as before.
- **Differs:** a template that was stored before this change keeps any key it holds and fails at create as before; a placeholder name (`{index}`) is not expanded; with security on, a create that gets an alias from a template is refused (501), as one that names it. `_index_template/_simulate` still refuses to preview aliases.

No switch: the old behaviour was a refusal.

## Acceptance criteria

- AC-1: a create joins the aliases of its template and components.
- AC-2: the create body's alias of a name replaces the template's.
- AC-3: unservable template aliases and unsupported settings are refused when stored and store nothing.
- AC-4: the merge puts template aliases first and the request's replace by name.

## Test plan

`crates/node/tests/server/index_route/template_aliases.rs`, `crates/node/tests/server/template_route/stored_checks.rs`, `crates/coordinator/tests/it/index_create_inherit.rs`, `crates/coordinator/tests/it/template_admin.rs`.

## S3 request budget

None more than a create with aliases (one read an alias, the alias adds); a template PUT adds no request.

## CPU and memory

One pass over a template's settings and aliases, bounded by its 1 MiB body.
