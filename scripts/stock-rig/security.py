"""The security plugin's transport TLS for the rig (`rig.py up --dist bundle --security`).

One CA under the rig root signs a certificate for each Java node, one for the Rust
member (`rust-1`) and one for a member the nodes do not list (`intruder`). Each
certificate names 127.0.0.1 and localhost, and is good for both ends of a TLS
connection. The Java nodes list `CN=stock-*` and `CN=rust-*` (OU=rig,
O=oss-stock-rig) in `plugins.security.nodes_dn` and check hostnames. HTTP stays
plain and anonymous requests get every permission, so the rig's REST calls work
unchanged: this is a test rig, never a template. Three users with basic auth
let a check see the plugin refuse: `creator` (every index action on `sec-*`),
`reader` (reads on `sec-*`), each with the password and the cluster actions
its requests need in `USERS`.
"""
import subprocess
from pathlib import Path

SUBJECT = "/O=oss-stock-rig/OU=rig/CN={cn}"
NODES_DN = ["CN=stock-*,OU=rig,O=oss-stock-rig", "CN=rust-*,OU=rig,O=oss-stock-rig"]
MEMBERS = ["rust-1", "rust-2", "intruder"]
# The plugin's admin: the only identity that may change the security index's settings, over HTTPS.
ADMIN = "admin"
ADMIN_DN = "CN=admin,OU=rig,O=oss-stock-rig"
# user -> (password, role, cluster actions, allowed actions on sec-*)
USERS = {
    "creator": ("creator-pw-1", "rig_creator", ["cluster_composite_ops"], ["indices_all"]),
    "reader": ("reader-pw-1", "rig_reader", ["cluster_composite_ops_ro"], ["read"]),
}
_HASHES = {}


def password_hash(home, password):
    """The plugin's bcrypt hash of `password`, by its own tool (no bcrypt in Python's stdlib)."""
    if password not in _HASHES:
        tool = Path(home) / "plugins" / "opensearch-security" / "tools" / "hash.sh"
        env = {"PATH": "/usr/bin:/bin", "OPENSEARCH_JAVA_HOME": str(Path(home) / "jdk")}
        out = subprocess.run(["bash", str(tool), "-p", password], env=env, check=True,
                             capture_output=True, text=True).stdout
        _HASHES[password] = [line for line in out.splitlines() if line.startswith("$2")][-1]
    return _HASHES[password]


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


def node_yml(name, https=False):
    """The plugin lines of a Java node's opensearch.yml; its files are copied beside it. With
    `https` the node serves HTTPS with its own certificate and takes the admin's client certificate."""
    dns = ", ".join(f'"{d}"' for d in NODES_DN)
    http = [
        "plugins.security.ssl.http.enabled: true",
        "plugins.security.ssl.http.pemcert_filepath: node.pem",
        "plugins.security.ssl.http.pemkey_filepath: node-key.pem",
        "plugins.security.ssl.http.pemtrustedcas_filepath: root-ca.pem",
        "plugins.security.ssl.http.clientauth_mode: OPTIONAL",
    ] if https else ["plugins.security.ssl.http.enabled: false"]
    return [
        "plugins.security.ssl.transport.pemcert_filepath: node.pem",
        "plugins.security.ssl.transport.pemkey_filepath: node-key.pem",
        "plugins.security.ssl.transport.pemtrustedcas_filepath: root-ca.pem",
        "plugins.security.ssl.transport.enforce_hostname_verification: true",
        *http,
        f'plugins.security.authcz.admin_dn: ["{ADMIN_DN}"]',
        f"plugins.security.nodes_dn: [{dns}]",
        "plugins.security.allow_default_init_securityindex: true",
        "plugins.security.allow_unsafe_democertificates: false",
    ]


def configure_node(certs, conf, name, home):
    """Copies the node's files into its config directory, lets anonymous HTTP in and adds `USERS`."""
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
    users, roles, mapped = [], [], []
    for user, (password, role, cluster_actions, actions) in USERS.items():
        users.append(f'{user}:\n  hash: "{password_hash(home, password)}"\n  reserved: false\n')
        roles.append(f"{role}:\n  reserved: false\n  cluster_permissions: {cluster_actions}\n"
                     f"  index_permissions:\n  - index_patterns: [\"sec-*\"]\n    allowed_actions: {actions}\n")
        mapped.append(f"{role}:\n  reserved: false\n  users: [\"{user}\"]\n")
    for file, added in (("internal_users.yml", users), ("roles.yml", roles), ("roles_mapping.yml", mapped)):
        path = sec / file
        path.write_text(path.read_text().rstrip("\n") + "\n" + "".join(added))


def member_args(certs, name, https=False):
    """The `-E` arguments that give the Rust member `name` its certificate; with `https`, the
    Java nodes' HTTPS too, and its own listener serving HTTPS with the same certificate, as a
    Java node has them."""
    dns = ",".join(d.replace("\\", "\\\\").replace(",", "\\,") for d in NODES_DN)
    http = [
        "-Eplugins.security.ssl.http.enabled=true",
        f"-Eplugins.security.ssl.http.pemtrustedcas_filepath={Path(certs) / 'root-ca.pem'}",
        f"-Eplugins.security.ssl.http.pemcert_filepath={Path(certs) / (name + '.pem')}",
        f"-Eplugins.security.ssl.http.pemkey_filepath={Path(certs) / (name + '-key.pem')}",
    ] if https else []
    return [*http,
        f"-Eplugins.security.ssl.transport.pemcert_filepath={Path(certs) / (name + '.pem')}",
        f"-Eplugins.security.ssl.transport.pemkey_filepath={Path(certs) / (name + '-key.pem')}",
        f"-Eplugins.security.ssl.transport.pemtrustedcas_filepath={Path(certs) / 'root-ca.pem'}",
        f"-Eplugins.security.nodes_dn={dns}",
    ]
