# Kerberos tokens from Java's JGSS

Each JSON file holds a service keytab and three GSS tokens that OpenJDK 21's JGSS initiator made
for `alice/admin@EXAMPLE.COM` to `HTTP/node.example.com@EXAMPLE.COM`, against an in-process Apache
Kerby 2.1.0 KDC, with one encryption type each: `aes256` (aes256-cts-hmac-sha1-96), `aes128`
(aes128-cts-hmac-sha1-96) and `rc4` (arcfour-hmac, which this server refuses). The tokens are
`spnego` (SPNEGO, no mutual authentication), `spnego_mutual` and `krb5` (the raw Kerberos
mechanism). `accepted_as` and `established` are what JGSS's acceptor, as stock's
`HTTPSpnegoAuthenticator` uses it, made of each token with the keytab; `output` is its answer
token. `recorded_ms` is the recording time: the tickets are valid from it for a day, so a test
sets its clock there ([ADR 0192](../../docs/adr/0192-kerberos-by-a-native-ticket-acceptor.md)).

To record again: `mvn -q dependency:copy-dependencies -DoutputDirectory=lib`, `javac -cp "lib/*"
-d classes Fix.java`, then `java -cp "classes:lib/*" Fix <enctype> <dir> <port>`, which writes
`<dir>/fixture.json`. The keys are test keys made for this recording only.
