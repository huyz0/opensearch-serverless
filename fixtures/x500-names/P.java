import javax.security.auth.x500.X500Principal; import java.nio.file.*; import java.util.HexFormat;
public class P { public static void main(String[] a) throws Exception {
 for (String line: Files.readAllLines(Path.of(a[0]))) { String[] p=line.split(" ");
  String out; try { out = new X500Principal(HexFormat.of().parseHex(p[1])).getName(); } catch (Exception e) { out = "!ERR " + e.getClass().getSimpleName(); }
  System.out.println(p[0]+"\t"+p[1]+"\t"+HexFormat.of().formatHex(out.getBytes("UTF-8"))+"\t"+out.replace("\n","\\n")); } } }
