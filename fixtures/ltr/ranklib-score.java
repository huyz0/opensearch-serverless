import ciir.umass.edu.learning.*;
import java.nio.file.*;
import java.util.*;
public class Score {
  public static void main(String[] a) throws Exception {
    String model = new String(Files.readAllBytes(Paths.get(a[0])));
    Ranker r = new RankerFactory().loadRankerFromString(model);
    for (String line : Files.readAllLines(Paths.get(a[1]))) {
      String v = line.split(" -> ")[0];
      String[] p = v.split(" ");
      StringBuilder sb = new StringBuilder("0 qid:1");
      for (int i = 0; i < p.length; i++) sb.append(" ").append(i+1).append(":").append(p[i]);
      DataPoint dp = new DenseDataPoint(sb.toString());
      System.out.println(v + " -> " + r.eval(dp));
    }
  }
}
