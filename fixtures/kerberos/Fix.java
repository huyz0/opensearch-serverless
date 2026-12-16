import java.io.*;
import java.nio.file.*;
import java.security.PrivilegedExceptionAction;
import java.util.*;
import javax.security.auth.Subject;
import javax.security.auth.login.*;
import org.apache.kerby.kerberos.kerb.server.SimpleKdcServer;
import org.ietf.jgss.*;

/** Records SPNEGO and raw Kerberos GSS tokens from JGSS against an in-process Kerby KDC. */
public class Fix {
    static final String REALM = "EXAMPLE.COM";
    static final String SVC = "HTTP/node.example.com";

    static Subject login(String principal, File keytab, boolean initiator) throws Exception {
        Configuration conf = new Configuration() {
            public AppConfigurationEntry[] getAppConfigurationEntry(String n) {
                Map<String, String> o = new HashMap<>();
                o.put("useKeyTab", "true"); o.put("keyTab", keytab.getAbsolutePath());
                o.put("principal", principal); o.put("storeKey", "true");
                o.put("doNotPrompt", "true"); o.put("isInitiator", initiator ? "true" : "false");
                o.put("refreshKrb5Config", "true");
                return new AppConfigurationEntry[]{new AppConfigurationEntry("com.sun.security.auth.module.Krb5LoginModule",
                    AppConfigurationEntry.LoginModuleControlFlag.REQUIRED, o)};
            }
        };
        LoginContext lc = new LoginContext("x", new Subject(), null, conf);
        lc.login();
        return lc.getSubject();
    }

    public static void main(String[] a) throws Exception {
        String enctypes = a[0];            // e.g. "aes256-cts-hmac-sha1-96"
        File dir = new File(a[1]); dir.mkdirs();
        SimpleKdcServer kdc = new SimpleKdcServer();
        kdc.setKdcRealm(REALM); kdc.setKdcHost("127.0.0.1"); kdc.setAllowUdp(false);
        kdc.setKdcTcpPort(Integer.parseInt(a[2])); kdc.setWorkDir(dir);
        kdc.getKdcConfig().setString(org.apache.kerby.kerberos.kerb.server.KdcConfigKey.ENCRYPTION_TYPES, enctypes);
        kdc.init();
        kdc.start();
        String alice = "alice/admin@" + REALM;
        kdc.createPrincipal(alice, "alicepw");
        kdc.createPrincipal(SVC + "@" + REALM, "svcpw");
        File akt = new File(dir, "alice.keytab"); kdc.exportPrincipal(alice, akt);
        File skt = new File(dir, "service.keytab"); kdc.exportPrincipal(SVC + "@" + REALM, skt);
        File krb5 = new File(dir, "krb5.conf");
        Files.writeString(krb5.toPath(), "[libdefaults]\n default_realm = " + REALM + "\n udp_preference_limit = 1\n"
            + " default_tkt_enctypes = " + enctypes + "\n default_tgs_enctypes = " + enctypes + "\n permitted_enctypes = " + enctypes
            + "\n allow_weak_crypto = true\n[realms]\n " + REALM + " = {\n  kdc = 127.0.0.1:" + a[2] + "\n }\n");
        System.setProperty("java.security.krb5.conf", krb5.getAbsolutePath());
        Subject client = login(alice, akt, true);
        Subject server = login(SVC + "@" + REALM, skt, false);
        GSSManager m = GSSManager.getInstance();
        Oid spnego = new Oid("1.3.6.1.5.5.2"), krb5oid = new Oid("1.2.840.113554.1.2.2");
        StringBuilder out = new StringBuilder("{");
        out.append("\"recorded_ms\":").append(System.currentTimeMillis());
        out.append(",\"enctypes\":\"").append(enctypes).append("\"");
        out.append(",\"keytab\":\"").append(Base64.getEncoder().encodeToString(Files.readAllBytes(skt.toPath()))).append("\"");
        for (Object[] c : new Object[][]{{"spnego", spnego, false}, {"spnego_mutual", spnego, true}, {"krb5", krb5oid, false}}) {
            Oid mech = (Oid) c[1]; boolean mutual = (Boolean) c[2];
            byte[] tok = Subject.doAs(client, (PrivilegedExceptionAction<byte[]>) () -> {
                GSSName sn = m.createName("HTTP@node.example.com", GSSName.NT_HOSTBASED_SERVICE);
                GSSContext ctx = m.createContext(sn, mech, null, GSSContext.DEFAULT_LIFETIME);
                ctx.requestMutualAuth(mutual); ctx.requestCredDeleg(false);
                return ctx.initSecContext(new byte[0], 0, 0);
            });
            // Accept as stock does, to prove the token is good.
            String[] who = Subject.doAs(server, (PrivilegedExceptionAction<String[]>) () -> {
                GSSCredential cred = m.createCredential(null, GSSCredential.INDEFINITE_LIFETIME,
                    new Oid[]{spnego, krb5oid}, GSSCredential.ACCEPT_ONLY);
                GSSContext ctx = m.createContext(cred);
                byte[] o = ctx.acceptSecContext(tok, 0, tok.length);
                return new String[]{ctx.getSrcName().toString(), String.valueOf(ctx.isEstablished()),
                    o == null ? "" : Base64.getEncoder().encodeToString(o)};
            });
            out.append(",\"").append(c[0]).append("\":{\"token\":\"").append(Base64.getEncoder().encodeToString(tok))
               .append("\",\"accepted_as\":\"").append(who[0]).append("\",\"established\":").append(who[1])
               .append(",\"output\":\"").append(who[2]).append("\"}");
        }
        out.append("}\n");
        Files.writeString(new File(dir, "fixture.json").toPath(), out.toString());
        kdc.stop();
        System.out.println(out);
    }
}
