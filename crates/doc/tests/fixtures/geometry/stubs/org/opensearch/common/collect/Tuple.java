// Stub for OpenSearch's Tuple (libs/common): the two accessors the decomposer uses.
package org.opensearch.common.collect;

public class Tuple<V1, V2> {
    private final V1 v1;
    private final V2 v2;

    public Tuple(V1 v1, V2 v2) {
        this.v1 = v1;
        this.v2 = v2;
    }

    public V1 v1() {
        return v1;
    }

    public V2 v2() {
        return v2;
    }
}
