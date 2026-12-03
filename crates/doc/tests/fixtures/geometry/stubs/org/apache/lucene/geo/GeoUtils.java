// Stub for Lucene 10.4's org.apache.lucene.geo.GeoUtils: orient, as Lucene writes it.
package org.apache.lucene.geo;

public final class GeoUtils {
    private GeoUtils() {}

    public static int orient(double ax, double ay, double bx, double by, double cx, double cy) {
        double v1 = (bx - ax) * (cy - ay);
        double v2 = (cx - ax) * (by - ay);
        if (v1 > v2) {
            return 1;
        } else if (v1 < v2) {
            return -1;
        } else {
            return 0;
        }
    }
}
