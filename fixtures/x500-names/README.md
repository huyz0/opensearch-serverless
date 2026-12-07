# X.500 names as Java prints them

`names.tsv` holds subject names and what Java's `X500Principal.getName()` (RFC 2253) prints for
each, recorded with OpenJDK 21.0.13. It pins how the edge prints a client certificate's whole
subject ([ADR 0144](../../docs/adr/0144-a-client-certificate-can-name-its-user-by-the-whole-subject-dn.md)).

Columns: the case, the name's DER as hex, Java's output as UTF-8 hex, and `same` (the edge
prints Java's output) or `refused` (the edge sends no name: a control or line-separator
character, a value that does not decode in its string type, an empty name, over 512 bytes).

To record again: `python3 gen.py more > cases.txt` writes every case (`more` adds the second set),
then `java P.java cases.txt` prints the case, the DER, the output as hex and the output, per line.
The `same`/`refused` column is written by hand from the rules above.
