# Template aliases

## Serves

Stock-compat report I-14 (aliases in a template).

## Change

- `template.aliases` of an index or component template (and `aliases` of a legacy `_template`) is stored. A create that a template matches adds the new index to each alias, with the create body's own step ([create-aliases](../create-aliases/SPEC.md)). Component templates apply in `composed_of` order, then the index template; an alias of a later one replaces the earlier of its name; an alias of the create body replaces the template's of its name.
- A template is refused when stored (501 `unsupported_template`) if an alias name is a pattern, a list or a placeholder other than `{index}` (which a create replaces with the index's name), or an alias carries `filter`, `routing` or `is_hidden: true`; an alias that is not an object is 400.
- A template with a `data_stream` definition and aliases is 400; a data stream's backing-index create refuses aliases that come from a component.
- **Not done (T-3):** `template.settings` keys are not checked when a template is stored. Stock stores keys this node cannot create with (`index.hidden`, `index.analysis.*`, ISM's `index.plugins.index_state_management.policy_id`, and the like), and refusing them would make those templates unstorable though a create may override or never match them; they still fail at create as before.
- **Differs:** a template that was stored before this change keeps its aliases as written; with security on, a create that gets an alias from a template is refused (501), as one that names it. `_index_template/_simulate` still refuses to preview aliases.

No switch: the old behaviour was a refusal.

## Acceptance criteria

- AC-1: a create joins the aliases of its template and components.
- AC-2: the create body's alias of a name replaces the template's.
- AC-6: `{index}` in a template alias name is the name of the index being created; a template that gives two aliases the same name for an index keeps the later.
- AC-3: unservable template aliases (other placeholder, filter, non-object, bad name, bad write flag, with a data stream) are refused when stored and store nothing.
- AC-4: the merge puts template aliases first and the request's replace by name.

## Test plan

`crates/node/tests/server/index_route/template_aliases.rs`, `crates/node/tests/server/template_route/stored_checks.rs`, `crates/coordinator/tests/it/index_create_inherit.rs`, `crates/coordinator/tests/it/template_admin.rs`.

## S3 request budget

None more than a create with aliases (one read an alias, the alias adds); a template PUT adds no request.

## CPU and memory

One pass over a template's aliases, bounded by its 1 MiB body.
