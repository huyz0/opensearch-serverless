import java.security.cert.*; import java.io.*; import java.util.*;
public class J { public static void main(String[] a) throws Exception {
 X509Certificate c=(X509Certificate)CertificateFactory.getInstance("X.509").generateCertificate(new FileInputStream(a[0]));
 Comparator<List<?>> cmp=Comparator.comparing((List<?> n)->(Integer)n.get(0)).thenComparing((List<?> n)->n.get(1).toString());
 Set<List<?>> s=new TreeSet<>(cmp); for (List<?> n: c.getSubjectAlternativeNames()) s.add(List.of(n.get(0), n.get(1)));
 System.out.println("subject_dn\t"+c.getSubjectX500Principal().getName());
 System.out.println("issuer_dn\t"+c.getIssuerX500Principal().getName());
 System.out.println("san\t"+s);
 System.out.println("serial_number\t"+c.getSerialNumber());
 System.out.println("not_before\t"+c.getNotBefore().toInstant());
 System.out.println("not_after\t"+c.getNotAfter().toInstant());
}}
