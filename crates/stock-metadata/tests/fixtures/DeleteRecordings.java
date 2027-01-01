/*
 * Records what stock OpenSearch 3.10.0's MetadataDeleteIndexService.deleteIndices
 * makes of a cluster state: the state before, the indices deleted, the
 * tombstone cap, and the state after (or the exception thrown), at wire
 * version 3.10.0. The method is copied here up to its last line, the
 * reroute, which the Rust leader runs after the executor; every call it
 * makes is Java's own. Each row is
 * `case<TAB>before-hex<TAB>indices<TAB>cap<TAB>after<TAB>index`, where
 * indices are `name/uuid` joined by `,` in the order they were named,
 * `after` is `ok:<hex>` or
 * `err:<class>:<message>[|<cause class>:<cause message>]`, and `index` is
 * the exception's `opensearch.index` and `opensearch.index_uuid` metadata
 * as `name/uuid`, or `-`.
 *
 * Compile and run against the 3.10.0 jars (see README.md in this directory):
 *   CP="$(ls jars/*.jar | tr '\n' ':')"
 *   javac -proc:none -nowarn -cp "$CP" -d out DeleteRecordings.java
 *   java -cp "$CP:out" org.opensearch.cluster.metadata.DeleteRecordings \
 *     crates/stock-cluster-state/tests/fixtures/3.10.0/single-node/state-14.bin > delete.txt
 */
package org.opensearch.cluster.metadata;

import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.StringJoiner;

import org.opensearch.Version;
import org.opensearch.cluster.ClusterModule;
import org.opensearch.cluster.ClusterState;
import org.opensearch.cluster.RestoreInProgress;
import org.opensearch.cluster.SnapshotsInProgress;
import org.opensearch.cluster.block.ClusterBlocks;
import org.opensearch.cluster.routing.RoutingTable;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.common.settings.Settings;
import org.opensearch.common.util.set.Sets;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.NamedWriteableAwareStreamInput;
import org.opensearch.core.common.io.stream.NamedWriteableRegistry;
import org.opensearch.core.common.io.stream.StreamInput;
import org.opensearch.core.index.Index;
import org.opensearch.core.index.shard.ShardId;
import org.opensearch.repositories.IndexId;
import org.opensearch.snapshots.RestoreService;
import org.opensearch.snapshots.Snapshot;
import org.opensearch.snapshots.SnapshotId;
import org.opensearch.snapshots.SnapshotInProgressException;
import org.opensearch.snapshots.SnapshotsService;

public final class DeleteRecordings {
    static final Version V = Version.V_3_10_0;
    static final NamedWriteableRegistry REGISTRY = new NamedWriteableRegistry(ClusterModule.getNamedWriteables());

    static String hex(byte[] b) {
        StringBuilder s = new StringBuilder();
        for (byte x : b) s.append(String.format("%02x", x));
        return s.toString();
    }

    static byte[] bytes(ClusterState state) throws Exception {
        BytesStreamOutput out = new BytesStreamOutput();
        out.setVersion(V);
        state.writeTo(out);
        return BytesReference.toBytes(out.bytes());
    }

    static ClusterState read(byte[] b) throws Exception {
        StreamInput in = new NamedWriteableAwareStreamInput(StreamInput.wrap(b), REGISTRY);
        in.setVersion(V);
        ClusterState state = ClusterState.readFrom(in, null);
        if (in.available() != 0) throw new IllegalStateException("bytes left");
        return state;
    }

    /** MetadataDeleteIndexService.deleteIndices at 3.10.0, before its reroute. */
    static ClusterState deleteIndices(ClusterState currentState, Set<Index> indices, Settings settings) {
        final Metadata meta = currentState.metadata();
        final Set<Index> indicesToDelete = new HashSet<>();
        final Map<Index, DataStream> backingIndices = new HashMap<>();
        for (Index index : indices) {
            IndexMetadata im = meta.getIndexSafe(index);
            IndexAbstraction.DataStream parent = meta.getIndicesLookup().get(im.getIndex().getName()).getParentDataStream();
            if (parent != null) {
                if (parent.getWriteIndex().equals(im)) {
                    throw new IllegalArgumentException(
                        "index [" + index.getName() + "] is the write index for data stream [" + parent.getName() + "] and cannot be deleted"
                    );
                } else {
                    backingIndices.put(index, parent.getDataStream());
                }
            }
            indicesToDelete.add(im.getIndex());
        }
        Set<Index> snapshottingIndices = SnapshotsService.snapshottingIndices(currentState, indicesToDelete);
        if (snapshottingIndices.isEmpty() == false) {
            throw new SnapshotInProgressException(
                "Cannot delete indices that are being snapshotted: "
                    + snapshottingIndices
                    + ". Try again after snapshot finishes or cancel the currently running snapshot."
            );
        }
        RoutingTable.Builder routingTableBuilder = RoutingTable.builder(currentState.routingTable());
        Metadata.Builder metadataBuilder = Metadata.builder(meta);
        ClusterBlocks.Builder clusterBlocksBuilder = ClusterBlocks.builder().blocks(currentState.blocks());
        final IndexGraveyard.Builder graveyardBuilder = IndexGraveyard.builder(metadataBuilder.indexGraveyard());
        for (final Index index : indices) {
            String indexName = index.getName();
            routingTableBuilder.remove(indexName);
            clusterBlocksBuilder.removeIndexBlocks(indexName);
            metadataBuilder.remove(indexName);
            if (backingIndices.containsKey(index)) {
                DataStream parent = metadataBuilder.dataStream(backingIndices.get(index).getName());
                metadataBuilder.put(parent.removeBackingIndex(index));
            }
        }
        final IndexGraveyard currentGraveyard = graveyardBuilder.addTombstones(indices).build(settings);
        metadataBuilder.indexGraveyard(currentGraveyard);
        Metadata newMetadata = metadataBuilder.build();
        ClusterBlocks blocks = clusterBlocksBuilder.build();
        Map<String, ClusterState.Custom> customs = currentState.getCustoms();
        final RestoreInProgress restoreInProgress = currentState.custom(RestoreInProgress.TYPE, RestoreInProgress.EMPTY);
        RestoreInProgress updatedRestoreInProgress = RestoreService.updateRestoreStateWithDeletedIndices(restoreInProgress, indices);
        if (updatedRestoreInProgress != restoreInProgress) {
            final Map<String, ClusterState.Custom> builder = new HashMap<>(customs);
            builder.put(RestoreInProgress.TYPE, updatedRestoreInProgress);
            customs = Collections.unmodifiableMap(builder);
        }
        return ClusterState.builder(currentState)
            .routingTable(routingTableBuilder.build())
            .metadata(newMetadata)
            .blocks(blocks)
            .customs(customs)
            .build();
    }

    static IndexMetadata index(String name, String uuid) {
        return IndexMetadata.builder(name)
            .settings(
                Settings.builder()
                    .put(IndexMetadata.SETTING_VERSION_CREATED, V)
                    .put(IndexMetadata.SETTING_INDEX_UUID, uuid)
                    .put(IndexMetadata.SETTING_NUMBER_OF_SHARDS, 1)
                    .put(IndexMetadata.SETTING_NUMBER_OF_REPLICAS, 0)
            )
            .build();
    }

    static ClusterState with(ClusterState state, IndexMetadata... added) {
        Metadata.Builder m = Metadata.builder(state.metadata());
        for (IndexMetadata im : added) m.put(im, false);
        return ClusterState.builder(state).metadata(m).build();
    }

    static Index named(ClusterState state, String name) {
        return state.metadata().index(name).getIndex();
    }

    static void row(String desc, ClusterState before, List<Index> named, int cap) throws Exception {
        // Read the state back first, as the Rust side does, so the case
        // runs over exactly the bytes recorded.
        byte[] in = bytes(before);
        ClusterState state = read(in);
        StringJoiner names = new StringJoiner(",");
        for (Index i : named) names.add(i.getName() + "/" + i.getUUID());
        Settings settings = Settings.builder().put("cluster.indices.tombstones.size", cap).build();
        String after;
        String index = "-";
        try {
            // TransportDeleteIndexAction hands the task Sets.newHashSet(concreteIndices).
            ClusterState next = deleteIndices(state, Sets.newHashSet(named.toArray(new Index[0])), settings);
            after = "ok:" + hex(bytes(next));
        } catch (RuntimeException e) {
            String cause = e.getCause() == null ? "" : "|" + e.getCause().getClass().getSimpleName() + ":" + e.getCause().getMessage();
            after = "err:" + e.getClass().getSimpleName() + ":" + e.getMessage() + cause;
            if (e instanceof org.opensearch.OpenSearchException ose && ose.getMetadata("opensearch.index") != null) {
                index = ose.getMetadata("opensearch.index").get(0) + "/" + ose.getMetadata("opensearch.index_uuid").get(0);
            }
        }
        System.out.println(desc + "\t" + hex(in) + "\t" + names + "\t" + cap + "\t" + after + "\t" + index);
    }

    public static void main(String[] args) throws Exception {
        ClusterState base = read(Files.readAllBytes(Path.of(args[0])));
        row("one", base, List.of(named(base, "logs")), 500);
        row("both", base, List.of(named(base, "metrics"), named(base, "logs")), 500);
        row("purged", base, List.of(named(base, "logs"), named(base, "metrics")), 1);
        row("none_kept", base, List.of(named(base, "logs"), named(base, "metrics")), 0);
        row("stale_uuid", base, List.of(new Index("logs", "not-its-uuid")), 500);
        row("missing", base, List.of(new Index("gone", "some-uuid")), 500);

        List<IndexMetadata> many = new ArrayList<>();
        for (int i = 0; i < 24; i++) many.add(index(String.format("idx-%02d", i), String.format("uuid-%02d-%s", i, "x".repeat(i % 5))));
        ClusterState crowded = with(base, many.toArray(new IndexMetadata[0]));
        List<Index> most = new ArrayList<>();
        for (int i = 23; i >= 3; i--) most.add(many.get(i).getIndex());
        row("many", crowded, most, 500);
        row("four", crowded, most.subList(0, 4), 500);
        row("seven", crowded, most.subList(0, 7), 500);
        row("thirteen", crowded, most.subList(0, 13), 500);
        row("repeated", base, List.of(named(base, "logs"), named(base, "logs"), named(base, "metrics")), 500);
        row("many_purged", crowded, most, 7);
        ClusterState graves = deleteIndices(crowded, new HashSet<>(List.of(many.get(0).getIndex(), many.get(1).getIndex())), Settings.EMPTY);
        row("onto_tombstones", graves, List.of(named(graves, "idx-05"), named(graves, "idx-06")), 3);

        IndexMetadata first = index(".ds-ds-000001", "ds-uuid-1");
        IndexMetadata second = index(".ds-ds-000002", "ds-uuid-2");
        ClusterState streams = with(base, first, second);
        streams = ClusterState.builder(streams)
            .metadata(
                Metadata.builder(streams.metadata())
                    .put(new DataStream("ds", new DataStream.TimestampField("@timestamp"), List.of(first.getIndex(), second.getIndex()), 2))
            )
            .build();
        row("backing", streams, List.of(first.getIndex()), 500);
        row("write_index", streams, List.of(second.getIndex()), 500);
        row("backing_and_plain", streams, List.of(named(streams, "logs"), first.getIndex()), 500);
        row("missing_and_write", streams, List.of(new Index("gone", "some-uuid"), second.getIndex()), 500);
        row("write_and_missing", streams, List.of(second.getIndex(), new Index("gone", "some-uuid")), 500);
        IndexMetadata third = index(".ds-ds-000003", "ds-uuid-3");
        ClusterState longer = with(base, first, second, third);
        longer = ClusterState.builder(longer)
            .metadata(
                Metadata.builder(longer.metadata())
                    .put(new DataStream("ds", new DataStream.TimestampField("@timestamp"), List.of(first.getIndex(), second.getIndex(), third.getIndex()), 3))
            )
            .build();
        row("two_backing", longer, List.of(second.getIndex(), first.getIndex()), 500);

        // Nine indices in one bucket of 16: Java's ninth put doubles the table.
        // Those in bucket 21 of 32 come after those in bucket 5.
        String[][] tree = {
            { "tree-11", "u87109" }, { "tree-19", "u150461" }, { "tree-45", "u356355" },
            { "tree-27", "u213813" }, { "tree-71", "u562249" }, { "tree-44", "u348436" },
            { "tree-83", "u657277" }, { "tree-53", "u419707" }, { "tree-82", "u649358" } };
        List<IndexMetadata> treed = new ArrayList<>();
        for (String[] t : tree) treed.add(index(t[0], t[1]));
        ClusterState bucketed = with(base, treed.toArray(new IndexMetadata[0]));
        List<Index> crowdedBucket = new ArrayList<>();
        for (IndexMetadata im : treed) crowdedBucket.add(im.getIndex());
        row("crowded_bucket", bucketed, crowdedBucket, 500);

        Snapshot snapshot = new Snapshot("repo", new SnapshotId("snap", "snap-uuid"));
        for (boolean partial : new boolean[] { false, true }) {
            SnapshotsInProgress.Entry entry = SnapshotsInProgress.startedEntry(
                snapshot, false, partial,
                List.of(new IndexId("logs", "logs-id"), new IndexId("metrics", "metrics-id")),
                List.of(), 1L, 1L, Map.of(), Map.of(), V, false
            );
            ClusterState snapping = ClusterState.builder(base).putCustom(SnapshotsInProgress.TYPE, SnapshotsInProgress.of(List.of(entry))).build();
            row(partial ? "partial_snapshot" : "snapshotting", snapping, List.of(named(base, "logs"), named(base, "metrics")), 500);
        }

        IndexMetadata unknown = index("na-idx", "_na_");
        ClusterState withUnknown = with(base, unknown);
        SnapshotsInProgress.Entry both = SnapshotsInProgress.startedEntry(
            snapshot, false, false,
            List.of(new IndexId("na-idx", "na-id"), new IndexId("logs", "logs-id")),
            List.of(), 1L, 1L, Map.of(), Map.of(), V, false
        );
        SnapshotsInProgress.Entry again = SnapshotsInProgress.startedEntry(
            new Snapshot("repo", new SnapshotId("snap2", "snap2-uuid")), false, false,
            List.of(new IndexId("logs", "logs-id"), new IndexId("metrics", "metrics-id")),
            List.of(), 1L, 1L, Map.of(), Map.of(), V, false
        );
        ClusterState twoSnapshots = ClusterState.builder(withUnknown)
            .putCustom(SnapshotsInProgress.TYPE, SnapshotsInProgress.of(List.of(both, again)))
            .build();
        row("snapshots_unknown_uuid", twoSnapshots, List.of(unknown.getIndex(), named(base, "logs")), 500);

        Index logs = named(base, "logs");
        Index metrics = named(base, "metrics");
        Map<ShardId, RestoreInProgress.ShardRestoreStatus> shards = new HashMap<>();
        shards.put(new ShardId(logs, 0), new RestoreInProgress.ShardRestoreStatus("node-a", RestoreInProgress.State.STARTED));
        shards.put(new ShardId(logs, 1), new RestoreInProgress.ShardRestoreStatus("node-a", RestoreInProgress.State.SUCCESS));
        shards.put(new ShardId(metrics, 0), new RestoreInProgress.ShardRestoreStatus("node-b", RestoreInProgress.State.SUCCESS));
        RestoreInProgress.Entry restoring = new RestoreInProgress.Entry("r1", snapshot, RestoreInProgress.State.STARTED, List.of("logs", "metrics"), shards);
        Map<ShardId, RestoreInProgress.ShardRestoreStatus> other = new HashMap<>();
        other.put(new ShardId(metrics, 0), new RestoreInProgress.ShardRestoreStatus("node-b", RestoreInProgress.State.INIT));
        RestoreInProgress.Entry untouched = new RestoreInProgress.Entry("r2", snapshot, RestoreInProgress.State.INIT, List.of("metrics"), other);
        ClusterState restores = ClusterState.builder(base)
            .putCustom(RestoreInProgress.TYPE, new RestoreInProgress.Builder().add(restoring).add(untouched).build())
            .build();
        row("restore_failed", restores, List.of(logs), 500);
        row("restore_pending", restores, List.of(metrics), 500);
    }
}
