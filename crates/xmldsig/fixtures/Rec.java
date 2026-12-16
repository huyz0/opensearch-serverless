import java.io.*;
import java.nio.file.*;
import java.security.*;
import java.security.cert.X509Certificate;
import java.util.*;
import javax.xml.crypto.dsig.*;
import javax.xml.crypto.dsig.dom.*;
import javax.xml.crypto.dsig.keyinfo.*;
import javax.xml.crypto.dsig.spec.*;
import javax.xml.parsers.*;
import javax.xml.transform.*;
import javax.xml.transform.dom.*;
import javax.xml.transform.stream.*;
import org.w3c.dom.*;

/** Records the JDK's exclusive canonicalisation and signs SAML fixtures (see README.md). */
public class Rec {
    static final XMLSignatureFactory F = XMLSignatureFactory.getInstance("DOM");

    static Document parse(byte[] b) throws Exception {
        DocumentBuilderFactory f = DocumentBuilderFactory.newInstance();
        f.setNamespaceAware(true);
        f.setFeature("http://apache.org/xml/features/disallow-doctype-decl", true);
        return f.newDocumentBuilder().parse(new ByteArrayInputStream(b));
    }

    static Element byId(Document d, String id) {
        NodeList all = d.getElementsByTagNameNS("*", "*");
        for (int i = 0; i < all.getLength(); i++) {
            Element e = (Element) all.item(i);
            if (e.hasAttributeNS(null, "ID")) e.setIdAttributeNS(null, "ID", true);
        }
        return d.getElementById(id);
    }

    static Transform exc(List<String> prefixes) throws Exception {
        return F.newTransform(CanonicalizationMethod.EXCLUSIVE,
            prefixes == null ? null : new ExcC14NParameterSpec(prefixes));
    }

    /** Signs element `id`, placing the signature as a child of `parent` before `next`. */
    static XMLSignature sign(Document d, String id, Element parent, Node next, PrivateKey key,
            X509Certificate cert, String method, boolean enveloped, List<String> prefixes) throws Exception {
        List<Transform> ts = new ArrayList<>();
        if (enveloped) ts.add(F.newTransform(Transform.ENVELOPED, (TransformParameterSpec) null));
        ts.add(exc(prefixes));
        Reference ref = F.newReference("#" + id, F.newDigestMethod(DigestMethod.SHA256, null), ts, null, null);
        SignedInfo si = F.newSignedInfo(
            F.newCanonicalizationMethod(CanonicalizationMethod.EXCLUSIVE, (C14NMethodParameterSpec) null),
            F.newSignatureMethod(method, null), List.of(ref));
        KeyInfoFactory kif = F.getKeyInfoFactory();
        KeyInfo ki = kif.newKeyInfo(List.of(kif.newX509Data(List.of(cert))));
        DOMSignContext ctx = next == null ? new DOMSignContext(key, parent) : new DOMSignContext(key, parent, next);
        ctx.setProperty("javax.xml.crypto.dsig.cacheReference", Boolean.TRUE);
        ctx.setDefaultNamespacePrefix("ds");
        XMLSignature sig = F.newXMLSignature(si, ki);
        sig.sign(ctx);
        return sig;
    }

    static byte[] serialize(Document d) throws Exception {
        Transformer t = TransformerFactory.newInstance().newTransformer();
        t.setOutputProperty(OutputKeys.OMIT_XML_DECLARATION, "yes");
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        t.transform(new DOMSource(d), new StreamResult(out));
        return out.toByteArray();
    }

    static Element child(Element parent, String local) {
        for (Node n = parent.getFirstChild(); n != null; n = n.getNextSibling())
            if (n instanceof Element e && e.getLocalName().equals(local)) return e;
        return null;
    }

    public static void main(String[] a) throws Exception {
        Path dir = Paths.get(a[0]);
        KeyStore ks = KeyStore.getInstance("PKCS12");
        ks.load(Files.newInputStream(dir.resolve("keys.p12")), "changeit".toCharArray());
        Map<String, String> methods = Map.of(
            "rsa", "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256",
            "ec", "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256");
        for (String alias : methods.keySet()) {
            X509Certificate c = (X509Certificate) ks.getCertificate(alias);
            Files.write(dir.resolve(alias + ".der"), c.getEncoded());
        }
        PrivateKey rsa = (PrivateKey) ks.getKey("rsa", "changeit".toCharArray());
        X509Certificate rsaCert = (X509Certificate) ks.getCertificate("rsa");
        // The canonicalisation oracle: the referenced element's exclusive canonical bytes.
        try (DirectoryStream<Path> cases = Files.newDirectoryStream(dir.resolve("cases"), "*.xml")) {
            for (Path p : cases) {
                Document d = parse(Files.readAllBytes(p));
                byId(d, "target");
                Element sig = (Element) d.getDocumentElement().getElementsByTagNameNS("*", "sig").item(0);
                List<String> prefixes = p.toString().contains("incl") ? List.of("xs", "#default") : null;
                XMLSignature s = sign(d, "target", sig, null, rsa, rsaCert, methods.get("rsa"), false, prefixes);
                Reference r = (Reference) s.getSignedInfo().getReferences().get(0);
                Files.write(Paths.get(p.toString().replace(".xml", ".c14n")), r.getDigestInputStream().readAllBytes());
            }
        }
        // Signed SAML responses: the assertion, the response, or both, with each key.
        byte[] response = Files.readAllBytes(dir.resolve("saml/response.xml"));
        for (String alias : methods.keySet()) {
            PrivateKey key = (PrivateKey) ks.getKey(alias, "changeit".toCharArray());
            X509Certificate cert = (X509Certificate) ks.getCertificate(alias);
            for (String what : List.of("assertion", "response", "both")) {
                Document d = parse(response);
                Element resp = d.getDocumentElement();
                Element assertion = byId(d, "_assert1");
                if (!what.equals("response")) {
                    Element issuer = child(assertion, "Issuer");
                    XMLSignature s = sign(d, "_assert1", assertion, issuer.getNextSibling(), key, cert, methods.get(alias), true, List.of("xs"));
                    Files.write(dir.resolve("saml/" + alias + "-" + what + ".assertion.signedinfo"),
                        s.getSignedInfo().getCanonicalizedData().readAllBytes());
                }
                if (!what.equals("assertion")) {
                    byId(d, "_resp1");
                    Element issuer = child(resp, "Issuer");
                    sign(d, "_resp1", resp, issuer.getNextSibling(), key, cert, methods.get(alias), true, null);
                }
                Files.write(dir.resolve("saml/" + alias + "-" + what + ".xml"), serialize(d));
            }
        }
    }
}
