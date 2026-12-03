// Generates prepare.tsv: for each line of prepare-inputs.txt
// ("<right|left>\t<wkt>"), the WKT read as WktFixtures reads it (coerce
// off, ignore_z_value on), then GeoShapeIndexer.prepareForIndexing at
// OpenSearch 3.10.0 with that orientation, dumped as WktFixtures dumps, or
// the exception. prepareForIndexing below is copied from
// server/src/main/java/org/opensearch/index/mapper/GeoShapeIndexer.java,
// GeoShapeType.CIRCLE written out as its name. GeoLineDecomposer and
// GeoPolygonDecomposer are compiled from the OpenSearch checkout itself,
// against the stubs in stubs/ for what they import from outside libs/geo.
//
//   S=OpenSearch/server/src/main/java/org/opensearch/common/geo
//   javac -d /tmp/geo $(find OpenSearch/libs/geo/src/main/java -name '*.java') \
//       $(find stubs -name '*.java') $S/GeoLineDecomposer.java $S/GeoPolygonDecomposer.java
//   javac -cp /tmp/geo -d /tmp/geo WktFixtures.java PrepareFixtures.java
//   java -cp /tmp/geo PrepareFixtures < prepare-inputs.txt > prepare.tsv

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.io.PrintStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import org.opensearch.common.geo.GeoLineDecomposer;
import org.opensearch.common.geo.GeoPolygonDecomposer;
import org.opensearch.geometry.*;
import org.opensearch.geometry.utils.StandardValidator;
import org.opensearch.geometry.utils.WellKnownText;

import static org.opensearch.common.geo.GeoUtils.normalizePoint;

public class PrepareFixtures {
    public static void main(String[] args) throws Exception {
        BufferedReader in = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.UTF_8));
        PrintStream out8 = new PrintStream(System.out, true, "UTF-8");
        String line;
        while ((line = in.readLine()) != null) {
            if (line.isEmpty() || line.startsWith("//")) continue;
            int tab = line.indexOf('\t');
            boolean right = line.substring(0, tab).equals("right");
            String wkt = line.substring(tab + 1);
            String result;
            try {
                Geometry g = new WellKnownText(false, new StandardValidator(true)).fromWKT(wkt);
                result = WktFixtures.dump(prepareForIndexing(g, right));
            } catch (Exception e) {
                result = "!" + WktFixtures.type(e) + ": " + e.getMessage();
            }
            out8.println(line + "\t" + result);
        }
    }

    static Geometry prepareForIndexing(Geometry geometry, boolean orientation) {
        if (geometry == null) {
            return null;
        }

        return geometry.visit(new GeometryVisitor<Geometry, RuntimeException>() {
            @Override
            public Geometry visit(Circle circle) {
                throw new UnsupportedOperationException("circle geometry is not supported");
            }

            @Override
            public Geometry visit(GeometryCollection<?> collection) {
                if (collection.isEmpty()) {
                    return GeometryCollection.EMPTY;
                }
                List<Geometry> shapes = new ArrayList<>(collection.size());

                // Flatten collection and convert each geometry to Lucene-friendly format
                for (Geometry shape : collection) {
                    shapes.add(shape.visit(this));
                }

                if (shapes.size() == 1) {
                    return shapes.get(0);
                } else {
                    return new GeometryCollection<>(shapes);
                }
            }

            @Override
            public Geometry visit(Line line) {
                // decompose linestrings crossing dateline into array of Lines
                List<Line> lines = new ArrayList<>();
                GeoLineDecomposer.decomposeLine(line, lines);
                if (lines.isEmpty()) {
                    return GeometryCollection.EMPTY;
                } else if (lines.size() == 1) {
                    return lines.get(0);
                } else {
                    return new MultiLine(lines);
                }
            }

            @Override
            public Geometry visit(LinearRing ring) {
                throw new UnsupportedOperationException("cannot index linear ring [" + ring + "] directly");
            }

            @Override
            public Geometry visit(MultiLine multiLine) {
                List<Line> lines = new ArrayList<>();
                GeoLineDecomposer.decomposeMultiLine(multiLine, lines);
                if (lines.isEmpty()) {
                    return GeometryCollection.EMPTY;
                } else if (lines.size() == 1) {
                    return lines.get(0);
                } else {
                    return new MultiLine(lines);
                }
            }

            @Override
            public Geometry visit(MultiPoint multiPoint) {
                if (multiPoint.isEmpty()) {
                    return MultiPoint.EMPTY;
                } else if (multiPoint.size() == 1) {
                    return multiPoint.get(0).visit(this);
                } else {
                    List<Point> points = new ArrayList<>();
                    for (Point point : multiPoint) {
                        points.add((Point) point.visit(this));
                    }
                    return new MultiPoint(points);
                }
            }

            @Override
            public Geometry visit(MultiPolygon multiPolygon) {
                List<Polygon> polygons = new ArrayList<>();
                GeoPolygonDecomposer.decomposeMultiPolygon(multiPolygon, orientation, polygons);
                if (polygons.isEmpty()) {
                    return GeometryCollection.EMPTY;
                } else if (polygons.size() == 1) {
                    return polygons.get(0);
                } else {
                    return new MultiPolygon(polygons);
                }
            }

            @Override
            public Geometry visit(Point point) {
                double[] latlon = new double[] { point.getX(), point.getY() };
                normalizePoint(latlon);
                return new Point(latlon[0], latlon[1]);
            }

            @Override
            public Geometry visit(Polygon polygon) {
                List<Polygon> polygons = new ArrayList<>();
                GeoPolygonDecomposer.decomposePolygon(polygon, orientation, polygons);
                if (polygons.isEmpty()) {
                    return GeometryCollection.EMPTY;
                } else if (polygons.size() == 1) {
                    return polygons.get(0);
                } else {
                    return new MultiPolygon(polygons);
                }
            }

            @Override
            public Geometry visit(Rectangle rectangle) {
                return rectangle;
            }
        });
    }
}
