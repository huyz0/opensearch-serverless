# Plugin-declared settings

## Serves

Improvement plan for the plugin system (review of 2026-12-04, slice P1); [plugin-system](../plugin-system/SPEC.md), [cluster-settings-registry](../cluster-settings-registry/SPEC.md), [live-plugin-switches](../live-plugin-switches/SPEC.md). A plugin gets a tunable and a live switch without an edit to core.

## Change

A manifest may carry `settings`, at most 16 entries, each `{ "key", "type", "default", "dynamic", "doc" }` plus `min` and `max` for `int` and `choices` for `choice`. `type` is `bool`, `int` or `choice`. A key is `plugins.<plugin id>.<name>` where `<name>` is lower-case letters, digits, `_` and `.`, at most 80 bytes in all. A plugin cannot declare a key outside its own prefix, so it cannot take a core key or another plugin's.

At load the registry of plugins gives each ready plugin's settings to the node's settings handle. `PUT /_cluster/settings` checks a plugin key with the same rules and the same error shape as a core key, and a key a loaded plugin declares is no longer reported as unknown. A plugin that is not loaded declares nothing, so its keys stay unknown, as before.

A plugin learns its values through the `lifecycle` point, so every tier gets them, gRPC included. The event `settings.changed` (a new name in the manifest's `events`) carries a JSON object of **all** the plugin's settings with their effective values (the register's value or the default). It is sent once after the plugin is loaded and again whenever a settings read finds a value of that plugin changed. A plugin that subscribes to nothing sees no event and reads no value. A value the registry refuses is never stored, so is never sent. Delivery is the lifecycle queue's: bounded, drop-newest, so a plugin that needs the current values reads the next event or the initial one; each event carries the whole set, so a dropped one costs nothing but delay.

The lifecycle event gains a `data` part (version 2 of its bytes). A version 1 event still decodes, with empty data. `data` is at most 8 KiB. The `lifecycle` point's input ceiling (16 KiB) is unchanged.

Not changed: how a core setting is read, the register, the poll, the Java shell and any blob format (the register stores plugin keys as it stores any key). A non-dynamic plugin setting is delivered with the rest and its later change is stored and not judged, as for a core setting (the register is shared with other nodes); a plugin that declares it non-dynamic ignores a change until its next start.

## Acceptance criteria

- AC-1: a manifest `settings` section is read with its bounds: more than 16 entries, a key outside `plugins.<id>.`, a duplicate key, an unknown `type`, a `default` outside its bounds or choices, a `min` above its `max`, and a plugin that declares settings without the `lifecycle` point and the `settings.changed` event are each refused naming `settings[i].<field>`.
- AC-2: `PUT _cluster/settings` of a declared key within its bounds is 200 with no `Warning`, outside them is 400 `illegal_argument_exception` naming the key, and of an undeclared `plugins.x.y` key is stored with the unknown-key `Warning`, as before.
- AC-3: a plugin with a declared setting that subscribes to `settings.changed` receives one event after it loads whose data holds every declared key at its default; after the register sets a key, the next settings read delivers one event with the new value, and a read that finds no change of that plugin's values delivers none.
- AC-4: the event reaches a gRPC plugin on a booted node with the data bytes the codec carries; the same `lifecycle` bytes reach a linked-in plugin and a WASM module, which the existing conformance suite holds for every event.
- AC-5: the `lifecycle` bytes: a version 1 event decodes with empty data, a version 2 event round-trips, data over 8 KiB, bytes left over and a bad version are refused.
- AC-6: a non-dynamic setting is delivered at load with the others, and a later change to its value is stored (200) and delivered to the plugin like any other change of its settings, since the node cannot tell a plugin's own reading of a key.
- AC-7: delivery makes no store request: it holds no store handle, the register read is the node's existing one, and a node whose plugin values did not change delivers nothing after the first event.


## Test plan

AC-1 and AC-5 `crates/ext/tests/` (manifest settings, lifecycle bytes), seen red against a parser with no `settings` key. AC-2 to AC-4 and AC-6 `crates/node/tests/server/plugin_settings.rs` on a booted node with a short poll and a gRPC plugin process, seen red with delivery switched off; the codec and handle in unit tests. AC-7 the same test's last assertion, and `plugin_settings::tests`; a request-meter measurement was not run.

## S3 request budget

Unchanged: zero requests. Values come from the register read the node already makes at its poll and on a change hint; delivery is an in-memory event. CPU: one comparison of a small map per read that finds a newer register.

## Switch

None. A plugin that declares nothing changes nothing, so there is no downside for a switch to hold back.

## Risks

A plugin author puts a secret in a setting: the register is not secret storage and the `doc` says so. A plugin that declares many settings grows every event; the 16-entry and 8 KiB bounds cap it.
