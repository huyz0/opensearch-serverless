// Generates wkt.tsv from OpenSearch 3.10.0's libs/geo: for each input line
// of wkt-inputs.txt ("<coerce> <ignore_z>\t<wkt>"), the geometry
// WellKnownText.fromWKT returns, dumped, or the exception it throws.
//
//   javac -d /tmp/geo $(find OpenSearch/libs/geo/src/main/java -name '*.java')
//   javac -cp /tmp/geo -d /tmp/geo WktFixtures.java
//   java -cp /tmp/geo WktFixtures < wkt-inputs.txt > wkt.tsv

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import org.opensearch.geometry.*;
import org.opensearch.geometry.utils.StandardValidator;
import org.opensearch.geometry.utils.WellKnownText;

public class WktFixtures {
    public static void main(String[] args) throws Exception {
        BufferedReader in = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.UTF_8));
        java.io.PrintStream out8 = new java.io.PrintStream(System.out, true, "UTF-8");
        String line;
        while ((line = in.readLine()) != null) {
            if (line.isEmpty() || line.startsWith("//")) continue;
            int tab = line.indexOf('\t');
            String[] flags = line.substring(0, tab).split(" ");
            String wkt = unescape(line.substring(tab + 1));
            boolean coerce = Boolean.parseBoolean(flags[0]);
            boolean ignoreZ = Boolean.parseBoolean(flags[1]);
            String out;
            try {
                out = dump(new WellKnownText(coerce, new StandardValidator(ignoreZ)).fromWKT(wkt));
            } catch (Exception e) {
                out = "!" + type(e) + ": " + e.getMessage();
            }
            out8.println(line + "\t" + out.replace("\n", "\\n"));
        }
    }

    static String unescape(String s) {
        return s.replace("\\n", "\n").replace("\\t", "\t").replace("\\u00a0", "\u00a0");
    }

    static String type(Exception e) {
        if (e instanceof java.text.ParseException) return "java_parse_exception";
        String name = e.getClass().getSimpleName();
        return name.replaceAll("([a-z])([A-Z])", "$1_$2").toLowerCase();
    }

    static String d(double v) {
        return Double.toString(v);
    }

    static String point(double x, double y, double z) {
        return "(" + d(x) + " " + d(y) + " " + d(z) + ")";
    }

    static String line(Line l) {
        List<String> ps = new ArrayList<>();
        for (int i = 0; i < l.length(); i++) ps.add(point(l.getX(i), l.getY(i), l.getZ(i)));
        return "[" + String.join(",", ps) + "]";
    }

    static String polygon(Polygon p) {
        StringBuilder sb = new StringBuilder("{").append(line(p.getPolygon()));
        for (int i = 0; i < p.getNumberOfHoles(); i++) sb.append("|").append(line(p.getHole(i)));
        return sb.append("}").toString();
    }

    static String dump(Geometry g) {
        if (g instanceof Point) {
            Point p = (Point) g;
            return p.isEmpty() ? "POINT EMPTY" : "POINT" + point(p.getX(), p.getY(), p.getZ());
        }
        if (g instanceof Circle) {
            Circle c = (Circle) g;
            return c.isEmpty() ? "CIRCLE EMPTY" : "CIRCLE" + point(c.getX(), c.getY(), c.getZ()) + d(c.getRadiusMeters());
        }
        if (g instanceof Rectangle) {
            Rectangle r = (Rectangle) g;
            return r.isEmpty() ? "BBOX EMPTY"
                : "BBOX(" + d(r.getMinX()) + " " + d(r.getMaxX()) + " " + d(r.getMaxY()) + " " + d(r.getMinY()) + " "
                    + d(r.getMinZ()) + " " + d(r.getMaxZ()) + ")";
        }
        if (g instanceof LinearRing) return "RING" + line((Line) g);
        if (g instanceof Line) return g.isEmpty() ? "LINE EMPTY" : "LINE" + line((Line) g);
        if (g instanceof Polygon) return g.isEmpty() ? "POLYGON EMPTY" : "POLYGON" + polygon((Polygon) g);
        if (g instanceof GeometryCollection) {
            String name = g instanceof MultiPoint ? "MULTIPOINT"
                : g instanceof MultiLine ? "MULTILINE"
                : g instanceof MultiPolygon ? "MULTIPOLYGON" : "COLLECTION";
            List<String> parts = new ArrayList<>();
            for (Object m : (GeometryCollection<?>) g) parts.add(dump((Geometry) m));
            return name + "<" + String.join(";", parts) + ">";
        }
        throw new IllegalStateException(g.getClass().toString());
    }
}
