# Stock rig

A stock OpenSearch 3.10.0 cluster of 1 to 3 nodes on loopback, with no Docker, and a recorder that saves the transport frames its nodes send each other as fixtures. The stock-cluster mode ([ADR 0218](../../docs/adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md)) decodes what these fixtures hold: cluster state publications, the Zen2 follower side, shard-level actions. Spec: [docs/specs/stock-rig](../../docs/specs/stock-rig/SPEC.md).

```bash
python3 scripts/stock-rig/rig.py up                    # 3 nodes of the min distribution, waits for green
python3 scripts/stock-rig/rig.py up --dist bundle      # the bundle, every bundled plugin, security off
python3 scripts/stock-rig/rig.py status
python3 scripts/stock-rig/rig.py down
python3 scripts/stock-rig/rig.py record --out fixtures/stock-3.10.0/three-nodes   # up, scenario, down
python3 scripts/stock-rig/selftest.py                  # offline; a tree check
python3 scripts/stock-rig/member.py                    # a Rust stock member against the rig that is up
python3 scripts/stock-rig/rig.py up --dist bundle --security   # the security plugin's transport TLS on
python3 scripts/stock-rig/rig.py up --dist bundle --security --placement   # and stock placement installed by the plugin's admin
python3 scripts/stock-rig/rig.py up --dist bundle --security --placement --no-detailed-errors   # and every node answering errors as a summary only
python3 scripts/stock-rig/rig.py up --dist bundle --security --placement --https   # every node on HTTPS; the rig scripts trust its CA
python3 scripts/stock-rig/member.py --intruder         # with --security: a member outside nodes_dn stays out
```

Node `i` answers HTTP on `127.0.0.1:1920i` and transport on `1930i`. The tarball is downloaded once into `target/stock-rig/dist/` (`STOCK_RIG_HOME` moves the whole rig), and its SHA-256 is checked against the one in `dist.py` on every use: a wrong tarball is refused before it is extracted. Under root the nodes run as `nobody`, since OpenSearch refuses root. Each node gets a 512 MiB heap; three need about 2.5 GB of memory.

## Recording

With `--record DIR`, node `i` publishes transport port `1940i`, where `recorder.py` listens and forwards to `1930i`, so every connection between nodes passes through it unchanged. The recorder splits both directions into frames and writes:

| Path | What |
|---|---|
| `manifest.tsv` | one row per frame: seq, connection, target node, direction, kind (request, response, error), action, request id, version, status, compressed, length, file |
| `frames/<seq>-<kind>-<action>.bin` | the frame as the wire carried it, fixed header included |
| `cluster-state/<name>.json` | `GET _cluster/state` at points of the scenario (`record` only) |
| `rest/<nn>-<name>.json` | each REST call the scenario made and its answer (`record` only) |

A response is named by its request's action. Pings are dropped, and at most 100 requests of one action are kept (`recorder.py --per-action`), with their answers. `scenario.py` sends its REST calls to a node that is not the elected manager, so admin actions cross the transport too.

Rust tests read a recording with `oss_testkit::stock_fixtures::FixtureSet` (`FixtureSet::recorded("3.10.0", "three-nodes")`). A new scenario is a new directory under `fixtures/stock-3.10.0/`; re-recording an existing one changes every UUID in it, so a test pins what a frame says, not its bytes in another recording.

## Files

- `rig.py`: the command line; rig state in `target/stock-rig/state.json`.
- `dist.py`: the distributions, their URLs and SHA-256s, download and extraction.
- `cluster.py`: per-node config, start, health wait, stop.
- `recorder.py`, `frames.py`: the recording proxy and the frame splitter.
- `scenario.py`: the REST calls `record` drives.
- `security.py`: `--security` for a bundle rig (docs/specs/stock-transport-tls): a CA and certificates under the rig root for each Java node, `rust-1` and `intruder`, the plugin's transport TLS with hostname verification and `nodes_dn` listing `CN=stock-*` and `CN=rust-*`; HTTP stays plain and anonymous requests get every permission, so the rig's REST calls work unchanged. Users `creator` (every index action on `sec-*`) and `reader` (reads on `sec-*`) with basic auth let a check see the plugin refuse; their bcrypt hashes come from the plugin's own `tools/hash.sh`. `--placement` also makes an `admin` certificate (`plugins.security.authcz.admin_dn`), starts the last node on HTTPS, runs `scripts/stock-placement/install.py` there with that certificate (only the admin may change the security index's settings, and only over HTTPS), then restarts that node on plain HTTP, its data kept, so a Rust member can forward to every node. A test rig, never a template.
- `member.py`: a Rust stock member against the rig (docs/specs/stock-member AC-6): it joins, follows 1,000 publications and a manager failover, holds no shard, applies the manager's last state, and leaves within 15 s of its stop.
- `selftest.py`: the wrong-tarball refusal and the frame split, offline.
