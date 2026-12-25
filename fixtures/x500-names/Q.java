import javax.security.auth.x500.X500Principal; import javax.naming.ldap.*; import java.nio.file.*; import java.util.*; import java.util.stream.*;
/** The security plugin's DefaultPrincipalExtractor.extractPrincipal, on a subject alone. */
public class Q { public static void main(String[] a) throws Exception {
 for (String line: Files.readAllLines(Path.of(a[0]))) { String[] p=line.split(" ");
  String out; try {
   String dn = new X500Principal(HexFormat.of().parseHex(p[1])).toString();
   try { List<Rdn> rdns = new ArrayList<>(new LdapName(dn).getRdns()); Collections.reverse(rdns);
     dn = String.join(",", rdns.stream().map(r -> r.toString()).collect(Collectors.toList()));
   } catch (javax.naming.InvalidNameException e) { dn = "!UNPARSED " + dn; }
   out = dn;
  } catch (Exception e) { out = "!ERR " + e.getClass().getSimpleName(); }
  System.out.println(p[0]+"\t"+p[1]+"\t"+HexFormat.of().formatHex(out.getBytes("UTF-8"))+"\t"+out.replace("\n","\\n").replace("\r","\\r")); } } }
