# Stock 3.10.0 rig and fixture recorder (stock-cluster mode, slice G)

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md): the stock-cluster mode decodes Java's wire at the cluster's version, and every version it follows is a set of fixtures recorded from that version. The cluster-state codec, the customs, the Zen2 follower and the shard-level wire slices need those bytes from a real stock 3.10.0 cluster, and the phase 1 acceptance runs a Rust node beside three Java nodes. This slice gives them the cluster and the recordings.

## Change

- `scripts/stock-rig/`: `rig.py up|status|down|record|selftest`. It downloads the OpenSearch 3.10.0 tarball (`min`, or `bundle` with every bundled plugin) once, uses it only when its SHA-256 is the one `dist.py` records, and starts 1 to 3 nodes on loopback with no Docker (HTTP 19200+i, transport 19300+i, 512 MiB heap, as `nobody` under root, security off in the bundle so frames stay readable).
- With `--record`, each node publishes transport port 19400+i, where `recorder.py` (Python standard library) forwards to the node and splits both directions into frames. It saves each request and its answer, named by action, with a `manifest.tsv`. `record` runs `scenario.py` (index creation, mapping updates, bulk, get and search preferring another node's copies, mget, settings, refresh, flush, stats, deletion) and saves `GET _cluster/state` snapshots and the REST exchanges beside the frames.
- `fixtures/stock-3.10.0/three-nodes/`: the first recording, committed.
- `oss_testkit::stock_fixtures`: `FixtureSet` reads a recording (entries, frames by action and kind, the answer to a request, bytes checked against the manifest, cluster-state JSON).
- `crates/transport/tests/it/wire/stock_recording.rs`: every recorded frame through `oss_transport::frame::decode`.

Not changed: any shipping code, request, setting or default. Nothing a serverless node builds depends on this slice: `oss-testkit` is a dev-dependency only.

## Acceptance criteria

- AC-1: one command brings a 3-node stock 3.10.0 cluster up to green in the sandbox, and one takes it down; `--dist bundle` does the same with every bundled plugin.
- AC-2: a tarball whose SHA-256 is not the recorded one is refused before it is extracted, whether downloaded or found in the cache, and the refusal names the expected hash. `stock-rig/selftest.py` plants one and fails if it is accepted; it runs in `scripts/tree-checks.sh`.
- AC-3: every frame of the committed recording decodes through `oss_transport::frame::decode` with the request id, status, version and action the manifest gives; every uncompressed one re-encodes byte for byte through `frame::encode`; the recording holds a request and its answer for publish, commit, join, follower check, replica bulk, query phase and index creation.
- AC-4: `FixtureSet` refuses a malformed manifest naming the line, a frame file of another length than the manifest's, and a file path outside the recording.
- AC-5: the recorder's frame splitter yields the frames written into a stream split at every chunk size, pings included, names a request's action and version, and refuses a stream without the `ES` marker; the recorder pairs an answer only with the request on its connection, sent the other way, with the same id, drops an over-cap request with its answer, and marks a recording FAILED when a stream could not be split.
- AC-6: a recording replaces its target only when it completed; `record` refuses a target that is the repository, home, an ancestor of the repository, or a directory holding files but no earlier recording. `up` refuses when a rig port already listens, and `down` signals only a pid whose command line is that node's or the recorder's.

## Test plan

- AC-1, AC-6: run by hand in the sandbox (needs the network and Java's bundled JDK), recorded in VERIFIED.md.
- AC-2, AC-5: `selftest.py`, offline, in the tree checks.
- AC-3: `every_recorded_stock_frame_decodes_and_re_encodes`.
- AC-4: the `stock_fixtures` unit tests.

## S3 request budget

None: no shipping code changes.
