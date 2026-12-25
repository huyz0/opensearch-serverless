# Java renders of recorded cluster states

`java-renders.tsv` holds, for each case of `cases.tsv` (state version, metrics,
indices), the body Java 3.10.0 answers for `GET _cluster/state/{metrics}/{indices}`
over that recorded state: `TransportClusterStateAction.buildResponse`'s filter, then
`RestClusterStateAction`'s body. The states are the slice-A fixtures in
`crates/stock-cluster-state/tests/fixtures/3.10.0/three-nodes/`.

Re-record with the 3.10.0 jars (`python3 -c 'import dist; dist.install("min", ...)'`
from `scripts/stock-rig/` installs the verified distribution):

```bash
L=target/stock-rig/install/min-3.10.0/lib
javac -proc:none -cp "$L/*" -d /tmp/out crates/node/src/stock/rest/state/fixtures/StateRender.java
java -cp "/tmp/out:$L/*" fixture.StateRender \
  crates/stock-cluster-state/tests/fixtures/3.10.0/three-nodes \
  crates/node/src/stock/rest/state/fixtures/cases.tsv \
  crates/node/src/stock/rest/state/fixtures/java-renders.tsv
```
