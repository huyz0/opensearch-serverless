/*
 * Records OpenSearch 3.10.0 exceptions that carry fields of their own, as
 * StreamOutput.writeException writes them with their stack traces, each
 * followed by the string "end": exception-fields.txt holds the registry id,
 * the class, and the bytes in hex. crates/transport/tests/wire/exceptions.rs
 * reads every row to its end.
 *
 *   javac -proc:none -cp "$OS/lib/*" -d out fixtures/transport/ExceptionFieldRecordings.java
 *   java -cp "out:$OS/lib/*" org.opensearch.transport.ExceptionFieldRecordings fixtures/transport
 */
package org.opensearch.transport;

import org.opensearch.OpenSearchException;
import org.opensearch.Version;
import org.opensearch.cluster.node.DiscoveryNode;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.core.common.ParsingException;
import org.opensearch.core.common.breaker.CircuitBreaker;
import org.opensearch.core.common.breaker.CircuitBreakingException;
import org.opensearch.core.common.transport.TransportAddress;
import org.opensearch.core.common.unit.ByteSizeValue;
import org.opensearch.core.index.shard.ShardId;
import org.opensearch.index.engine.RecoveryEngineException;
import org.opensearch.index.shard.IllegalIndexShardStateException;
import org.opensearch.index.shard.IndexShardClosedException;
import org.opensearch.index.shard.IndexShardNotStartedException;
import org.opensearch.index.shard.IndexShardRelocatedException;
import org.opensearch.index.shard.IndexShardState;
import org.opensearch.indices.recovery.RecoverFilesRecoveryException;
import org.opensearch.snapshots.SnapshotException;
import org.opensearch.action.FailedNodeException;
import org.opensearch.repositories.RepositoryException;

import java.io.PrintWriter;
import java.net.InetAddress;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.HexFormat;
import java.util.Map;
import java.util.Set;

public final class ExceptionFieldRecordings {
    /** An exception whose (ShardId, String) constructor is package-private. */
    static Exception packagePrivate(Class<? extends Exception> type, ShardId shard, String message) throws Exception {
        java.lang.reflect.Constructor<? extends Exception> ctor = type.getDeclaredConstructor(ShardId.class, String.class);
        ctor.setAccessible(true);
        return ctor.newInstance(shard, message);
    }

    public static void main(String[] args) throws Exception {
        org.opensearch.OpenSearchServerException.registerExceptions();
        ShardId shard = new ShardId("logs", "uuid-1", 0);
        TransportAddress address = new TransportAddress(InetAddress.getByAddress(new byte[] { 10, 0, 0, 8 }), 9301);
        DiscoveryNode node = new DiscoveryNode("n2", "node-2", "eph-2", "10.0.0.8", "10.0.0.8", address,
            Map.of("zone", "a"), Set.of(org.opensearch.cluster.node.DiscoveryNodeRole.DATA_ROLE), Version.CURRENT);
        Exception io = new java.io.IOException("disk");
        Exception[] all = {
            new IllegalIndexShardStateException(shard, IndexShardState.CLOSED, "closed", io),
            new IndexShardClosedException(shard),
            new IndexShardNotStartedException(shard, IndexShardState.RECOVERING),
            new IndexShardRelocatedException(shard),
            new RecoverFilesRecoveryException(shard, 3, new ByteSizeValue(4096), io),
            new RecoveryEngineException(shard, 2, "phase two", io),
            new ConnectTransportException(node, "no route", "internal:index/shard/recovery/start_recovery", io),
            new NodeDisconnectedException(node, "internal:index/shard/recovery/file_chunk"),
            new NodeNotConnectedException(node, "not connected"),
            new SendRequestTransportException(node, "internal:index/shard/recovery/translog_ops", io),
            new ReceiveTimeoutTransportException(node, "internal:index/shard/recovery/finalize", "timed out"),
            new ActionTransportException("n2", address, "indices:data/write/bulk[s]", io),
            new SnapshotException("repo", "snap", "failed"),
            new FailedNodeException("node-2", "node failed", io),
            new RepositoryException("repo", "broken"),
            new ParsingException(3, 7, "bad token", null),
            new CircuitBreakingException("too big", 100, 50, CircuitBreaker.Durability.TRANSIENT),
            new org.opensearch.common.util.CancellableThreads.ExecutionCancelledException("cancelled"),
            new org.opensearch.cluster.action.shard.ShardStateAction.NoLongerPrimaryShardException(shard, "not primary"),
            new org.opensearch.index.shard.IndexShardStartedException(shard),
            new org.opensearch.index.shard.IndexShardNotRecoveringException(shard, IndexShardState.STARTED),
            new org.opensearch.index.shard.IndexShardRecoveringException(shard),
            new org.opensearch.index.shard.ShardNotInPrimaryModeException(shard, IndexShardState.STARTED),
            new org.opensearch.index.shard.PrimaryShardClosedException(shard),
            new NodeShouldNotConnectException(node, node),
            new org.opensearch.snapshots.SnapshotCreationException("repo", new org.opensearch.snapshots.SnapshotId("snap", "snap-uuid"), io),
            new org.opensearch.snapshots.SnapshotRestoreException("repo", "snap", "restore failed"),
            new org.opensearch.snapshots.SnapshotMissingException("repo", "snap"),
            new org.opensearch.snapshots.ConcurrentSnapshotExecutionException("repo", "snap", "busy"),
            new org.opensearch.snapshots.InvalidSnapshotNameException("repo", "snap", "bad name"),
            new org.opensearch.snapshots.SnapshotInUseDeletionException("repo", "snap", "in use"),
            new org.opensearch.action.NoSuchNodeException("node-9"),
            new org.opensearch.indices.IndexTemplateMissingException("t1"),
            new org.opensearch.action.TimestampParsingException("yesterday"),
            new org.opensearch.indices.InvalidIndexTemplateException("t2", "bad template"),
            new org.opensearch.repositories.RepositoryMissingException("gone"),
            new org.opensearch.repositories.RepositoryVerificationException("repo", "unverified"),
            new org.opensearch.transport.client.transport.NoNodeAvailableException("no nodes"),
            packagePrivate(org.opensearch.action.support.replication.ReplicationOperation.RetryOnPrimaryException.class, shard, "retry primary"),
            new org.opensearch.action.support.replication.TransportReplicationAction.RetryOnReplicaException(shard, "retry replica"),
            new org.opensearch.ResourceAlreadyExistsException("exists"),
            new TcpTransport.HttpRequestOnTransportException("http on transport"),
        };
        Path file = Paths.get(args[0]).resolve("exception-fields.txt");
        try (PrintWriter out = new PrintWriter(Files.newBufferedWriter(file))) {
            for (Exception e : all) {
                BytesStreamOutput bytes = new BytesStreamOutput();
                bytes.setVersion(Version.CURRENT);
                bytes.writeException(e);
                bytes.writeString("end");
                int id = OpenSearchException.getId(((OpenSearchException) e).getClass());
                out.println(id + "\t" + e.getClass().getSimpleName() + "\t"
                    + HexFormat.of().formatHex(bytes.bytes().toBytesRef().bytes, 0, bytes.bytes().length()));
            }
        }
    }
}
