# Fixtures

Recorded with OpenJDK 21's `javax.xml.crypto.dsig` by `Rec.java`:

```bash
cd crates/xmldsig/fixtures
keytool -genkeypair -alias rsa -keyalg RSA -keysize 2048 -sigalg SHA256withRSA -dname "CN=idp.example.com" -validity 36500 -keystore keys.p12 -storetype PKCS12 -storepass changeit -keypass changeit
keytool -genkeypair -alias ec -keyalg EC -groupname secp256r1 -sigalg SHA256withECDSA -dname "CN=idp-ec.example.com" -validity 36500 -keystore keys.p12 -storetype PKCS12 -storepass changeit -keypass changeit
javac -d /tmp/rec Rec.java && java -cp /tmp/rec Rec .
```

- `cases/*.xml` are inputs written by hand; `cases/*.c14n` are the JDK's exclusive canonical bytes of the element whose `ID` is `target` (a case whose name holds `incl` uses `InclusiveNamespaces PrefixList="xs #default"`).
- `saml/response.xml` is an unsigned response; `saml/<key>-<what>.xml` are it signed by the JDK (the assertion, the response, or both), and `*.assertion.signedinfo` the JDK's canonical bytes of the assertion's `SignedInfo`.
- `rsa.der` and `ec.der` are the signing certificates. The key store holding the private keys is not committed (`.gitignore`); a new recording makes new keys and replaces every signed file.
