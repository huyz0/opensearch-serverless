"""The security plugin's transport TLS for the rig (`rig.py up --dist bundle --security`).

One CA under the rig root signs a certificate for each Java node, one for the Rust
member (`rust-1`) and one for a member the nodes do not list (`intruder`). Each
certificate names 127.0.0.1 and localhost, and is good for both ends of a TLS
connection. The Java nodes list `CN=stock-*` and `CN=rust-*` (OU=rig,
O=oss-stock-rig) in `plugins.security.nodes_dn` and check hostnames. HTTP stays
plain and anonymous requests get every permission, so the rig's REST calls work
unchanged: this is a test rig, never a template.
"""
import subprocess
from pathlib import Path

SUBJECT = "/O=oss-stock-rig/OU=rig/CN={cn}"
NODES_DN = ["CN=stock-*,OU=rig,O=oss-stock-rig", "CN=rust-*,OU=rig,O=oss-stock-rig"]
MEMBERS = ["rust-1", "intruder"]


def openssl(*args):
    subprocess.run(["openssl", *args], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)


def make_certs(root, names):
    """A CA and a certificate for each of `names` under `root`; returns `root`."""
    root.mkdir(parents=True, exist_ok=True)
    ca_key, ca = root / "root-ca-key.pem", root / "root-ca.pem"
    openssl("genpkey", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256", "-out", str(ca_key))
    openssl("req", "-x509", "-new", "-key", str(ca_key), "-subj", "/O=oss-stock-rig/CN=rig root CA",
            "-days", "30", "-sha256", "-out", str(ca),
            "-addext", "basicConstraints=critical,CA:TRUE", "-addext", "keyUsage=critical,keyCertSign,cRLSign")
    ext = root / "leaf.ext"
    ext.write_text(
        "basicConstraints=CA:FALSE\n"
        "keyUsage=critical,digitalSignature,keyEncipherment\n"
        "extendedKeyUsage=serverAuth,clientAuth\n"
        "subjectAltName=IP:127.0.0.1,DNS:localhost\n"
    )
    for name in names:
        key, csr, cert = root / f"{name}-key.pem", root / f"{name}.csr", root / f"{name}.pem"
        openssl("genpkey", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256", "-out", str(key))
        openssl("req", "-new", "-key", str(key), "-subj", SUBJECT.format(cn=name), "-out", str(csr))
        openssl("x509", "-req", "-in", str(csr), "-CA", str(ca), "-CAkey", str(ca_key), "-CAcreateserial",
                "-days", "30", "-sha256", "-extfile", str(ext), "-out", str(cert))
        csr.unlink()
        key.chmod(0o644)
    return root


def node_yml(name):
    """The plugin lines of a Java node's opensearch.yml; its files are copied beside it."""
    dns = ", ".join(f'"{d}"' for d in NODES_DN)
    return [
        "plugins.security.ssl.transport.pemcert_filepath: node.pem",
        "plugins.security.ssl.transport.pemkey_filepath: node-key.pem",
        "plugins.security.ssl.transport.pemtrustedcas_filepath: root-ca.pem",
        "plugins.security.ssl.transport.enforce_hostname_verification: true",
        "plugins.security.ssl.http.enabled: false",
        f"plugins.security.nodes_dn: [{dns}]",
        "plugins.security.allow_default_init_securityindex: true",
        "plugins.security.allow_unsafe_democertificates: false",
    ]


def configure_node(certs, conf, name):
    """Copies the node's files into its config directory and lets anonymous HTTP in."""
    for src, dst in ((f"{name}.pem", "node.pem"), (f"{name}-key.pem", "node-key.pem"), ("root-ca.pem", "root-ca.pem")):
        (conf / dst).write_bytes((certs / src).read_bytes())
    sec = conf / "opensearch-security"
    config = sec / "config.yml"
    config.write_text(config.read_text().replace("anonymous_auth_enabled: false", "anonymous_auth_enabled: true"))
    mapping = sec / "roles_mapping.yml"
    mapping.write_text(mapping.read_text().replace(
        'all_access:\n  reserved: false\n  backend_roles:\n  - "admin"',
        'all_access:\n  reserved: false\n  backend_roles:\n  - "admin"\n'
        '  - "opendistro_security_anonymous_backendrole"\n  - "anonymous_backendrole"',
    ))


def member_args(certs, name):
    """The `-E` arguments that give the Rust member `name` its certificate."""
    dns = ",".join(d.replace("\\", "\\\\").replace(",", "\\,") for d in NODES_DN)
    return [
        f"-Eplugins.security.ssl.transport.pemcert_filepath={Path(certs) / (name + '.pem')}",
        f"-Eplugins.security.ssl.transport.pemkey_filepath={Path(certs) / (name + '-key.pem')}",
        f"-Eplugins.security.ssl.transport.pemtrustedcas_filepath={Path(certs) / 'root-ca.pem'}",
        f"-Eplugins.security.nodes_dn={dns}",
    ]
