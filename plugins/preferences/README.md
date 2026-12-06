# Native preferences plugin

The preferences plugin stores opaque values up to 4 KiB per key. A deployed plugin's state is scoped to the authenticated caller under the current host contract. With security disabled, requests share the node's anonymous scope.

The example uses the SDK's named point dispatch, typed REST codec and state operations. The manifest budgets one state operation per request. The plugin declares no jobs or lifecycle subscriptions.

## Run a local example on Linux

From the repository root, build the library and authorize its exact bytes in the node policy.

```bash
cargo build --locked -p oss-plugin-preferences
library="$(realpath target/debug/liboss_plugin_preferences.so)"
sha256="$(sha256sum "$library" | awk '{print $1}')"
store="$(mktemp -d)"
export OSS_STORE=fs OSS_FS_ROOT="$store" OSS_NODE_ID=preferences-example
export OSS_HTTP_ADDR=127.0.0.1:9200 OSS_EXTENSIONS_PERCENT=20
export OSS_PLUGINS="$(python3 -c '
import json, sys
print(json.dumps({"plugins": [{
    "id": "preferences", "tier": "native", "library": sys.argv[1],
    "sha256": sys.argv[2], "grants": ["state.read", "state.write"]
}]}))
' "$library" "$sha256")"
cargo run --locked -p oss-node --features writer,coordinator,extensions,plugins-native
```

In a second terminal, inspect the plugin and exercise a write, read and delete.

```bash
curl -fsS http://127.0.0.1:9200/_plugins/_serverless/plugins
curl -i -X PUT -H 'Content-Type: application/json' --data-binary '{"layout":"wide"}' \
  http://127.0.0.1:9200/_plugins/preferences/layout
curl -i http://127.0.0.1:9200/_plugins/preferences/layout
curl -i -X DELETE http://127.0.0.1:9200/_plugins/preferences/layout
```

The status row reads `ready`. The write returns HTTP 204, the read returns 200 with `{"layout":"wide"}`, and the delete returns 204. Another read returns 404. A missing state grant produces a `refused` status row with the grant named in its reason. If security is enabled, use a stored user authenticated with Basic and authorized for plugin routes. Each account reads its own keys.
