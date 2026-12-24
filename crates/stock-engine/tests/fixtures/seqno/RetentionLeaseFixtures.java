package org.opensearch.index.seqno;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.HexFormat;
import java.util.List;

import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.StreamInput;

/**
 * Records stock OpenSearch's transport encoding of retention leases: {@code write}
 * prints one {@code name hex} line per case; {@code read <hex>} prints what Java reads.
 */
public final class RetentionLeaseFixtures {
    public static void main(String[] args) throws Exception {
        if (args[0].equals("write")) {
            write("empty", RetentionLeases.EMPTY);
            write("one", new RetentionLeases(3, 7, List.of(new RetentionLease("peer_recovery/node-1", 42, 1_700_000_000_123L, "peer recovery"))));
            List<RetentionLease> many = new ArrayList<>();
            many.add(new RetentionLease("ccr-\u00e9\u20ac", 0, 0, "ccr"));
            many.add(new RetentionLease("peer_recovery/n2", 9_000_000_000L, Long.MAX_VALUE, "peer recovery"));
            many.add(new RetentionLease("big", Long.MAX_VALUE, 5, "x"));
            write("many", new RetentionLeases(Long.MAX_VALUE, 300, many));
        } else {
            byte[] bytes = HexFormat.of().parseHex(args[1]);
            try (StreamInput in = StreamInput.wrap(bytes)) {
                RetentionLeases leases = new RetentionLeases(in);
                System.out.println(leases + " left=" + in.available());
            }
        }
    }

    private static void write(String name, RetentionLeases leases) throws Exception {
        try (BytesStreamOutput out = new BytesStreamOutput()) {
            leases.writeTo(out);
            System.out.println(name + " " + HexFormat.of().formatHex(BytesReference.toBytes(out.bytes())));
        }
    }
}
