"""The RustFS process that backs the Rust nodes' bucket in the bench.

The binary is the vendor's prebuilt zip, used only when its SHA-256 is the one
recorded here (the project's RustFS run recipe, rustfs 1.0.6). The vendor
publishes no checksum; the versioned URL serves the same bytes the recipe
recorded from the "latest" link on 2026-11-21. A wrong zip is refused before
it is extracted, whether downloaded or found in the cache. The process listens
on loopback with throwaway keys and a data directory under the rig root; it is
never pointed at a real S3 endpoint.
"""
import datetime
import hashlib
import hmac
import os
import shutil
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import dist  # noqa: E402

URL = "https://dl.rustfs.com/artifacts/rustfs/release/rustfs-linux-x86_64-musl-v1.0.6.zip"
SHA256 = "a4d109a09857c04bf5d11b2cec0fbbf0887819b9392e5d46d7d153dae6a1398f"
SIZE = 109_443_271
ACCESS = "benchaccess"
SECRET = "benchsecret"
REGION = "us-east-1"
PORT = 19500
UNSIGNED = "UNSIGNED-PAYLOAD"


def fetch(cache_dir, url=URL, sha=SHA256):
    """The verified zip in `cache_dir`, downloaded when it is not there. A
    cached zip of another hash is refused, naming the file to delete."""
    cache_dir = Path(cache_dir)
    cache_dir.mkdir(parents=True, exist_ok=True)
    path = cache_dir / url.rsplit("/", 1)[1]
    if not path.exists():
        partial = path.with_suffix(".part")
        print(f"bench: downloading {url} ({SIZE / 1e6:.0f} MB)", flush=True)
        # The vendor's CDN refuses urllib's default User-Agent with a 403.
        req = urllib.request.Request(url, headers={"User-Agent": "oss-stock-bench"})
        with urllib.request.urlopen(req, timeout=60) as resp, open(partial, "wb") as out:
            shutil.copyfileobj(resp, out, dist.CHUNK)
        dist.verify(partial, sha)
        os.replace(partial, path)
    try:
        dist.verify(path, sha)
    except dist.HashMismatch as e:
        raise dist.HashMismatch(f"{e} (delete it to download again)") from None
    return path


def install(cache_dir, run_dir):
    """The `rustfs` binary, extracted afresh under `run_dir` from the zip
    verified on this call, so no binary from an earlier run is trusted."""
    archive = fetch(cache_dir)
    target = Path(run_dir) / "rustfs-bin"
    if target.exists():
        shutil.rmtree(target)
    target.mkdir(parents=True)
    binary = target / "rustfs"
    with zipfile.ZipFile(archive) as z, z.open("rustfs") as src, open(binary, "wb") as out:
        shutil.copyfileobj(src, out, dist.CHUNK)
    os.chmod(binary, 0o755)
    return binary


def _hmac(key, msg):
    return hmac.new(key, msg.encode(), hashlib.sha256).digest()


def signing_key(secret, date, region, service="s3"):
    """The SigV4 signing key of `date` (YYYYMMDD)."""
    k = _hmac(("AWS4" + secret).encode(), date)
    k = _hmac(k, region)
    k = _hmac(k, service)
    return _hmac(k, "aws4_request")


def canonical_request(method, path, query, headers, payload_hash):
    """(canonical request, signed header names) of SigV4; `headers` are
    (name, value) pairs with distinct names, all of them signed."""
    ordered = sorted((k.lower(), v.strip()) for k, v in headers)
    canonical_headers = "".join(f"{k}:{v}\n" for k, v in ordered)
    signed = ";".join(k for k, _ in ordered)
    return "\n".join([method, path, query, canonical_headers, signed, payload_hash]), signed


def authorization(method, path, query, headers, payload_hash, access, secret, amz_date, region=REGION):
    """The SigV4 `Authorization` header value for one request."""
    canonical, signed = canonical_request(method, path, query, headers, payload_hash)
    scope = f"{amz_date[:8]}/{region}/s3/aws4_request"
    to_sign = "\n".join(
        ["AWS4-HMAC-SHA256", amz_date, scope, hashlib.sha256(canonical.encode()).hexdigest()]
    )
    signature = hmac.new(signing_key(secret, amz_date[:8], region), to_sign.encode(), hashlib.sha256).hexdigest()
    return f"AWS4-HMAC-SHA256 Credential={access}/{scope}, SignedHeaders={signed}, Signature={signature}"


class RustFs:
    """One RustFS process on 127.0.0.1:`port` over `data_dir`."""

    def __init__(self, binary, data_dir, port=PORT):
        self.host = f"127.0.0.1:{port}"
        self.endpoint = f"http://{self.host}"
        self.data_dir = Path(data_dir)
        # Checked before the data directory goes: a RustFS still running
        # from another bench keeps its data.
        with socket.socket() as s:
            if s.connect_ex(("127.0.0.1", port)) == 0:
                raise RuntimeError(f"port {port} already listens; is another RustFS running?")
        if self.data_dir.exists():
            shutil.rmtree(self.data_dir)
        self.data_dir.mkdir(parents=True)
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "RUSTFS_ADDRESS": self.host,
            "RUSTFS_VOLUMES": str(self.data_dir),
            "RUSTFS_ACCESS_KEY": ACCESS,
            "RUSTFS_SECRET_KEY": SECRET,
            "RUSTFS_CONSOLE_ENABLE": "false",
        }
        self.log = open(self.data_dir.parent / "rustfs.log", "wb")
        try:
            self.proc = subprocess.Popen(
                [str(binary), str(self.data_dir)], env=env, stdout=self.log, stderr=subprocess.STDOUT,
                stdin=subprocess.DEVNULL,
            )
        except OSError:
            self.log.close()
            raise

    def create_bucket(self, bucket, deadline_s=30):
        """Creates `bucket`, retrying while RustFS starts (refused or 503)."""
        end = time.monotonic() + deadline_s
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        last = None
        while time.monotonic() < end:
            if self.proc.poll() is not None:
                raise RuntimeError(f"RustFS exited {self.proc.returncode}; see {self.log.name}")
            amz_date = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
            headers = [("host", self.host), ("x-amz-content-sha256", UNSIGNED), ("x-amz-date", amz_date)]
            auth = authorization("PUT", f"/{bucket}", "", headers, UNSIGNED, ACCESS, SECRET, amz_date)
            req = urllib.request.Request(f"{self.endpoint}/{bucket}", method="PUT", data=b"")
            for k, v in headers[1:]:
                req.add_header(k, v)
            req.add_header("Authorization", auth)
            try:
                with opener.open(req, timeout=5) as resp:
                    if resp.status == 200:
                        return
                    last = resp.status
            except urllib.error.HTTPError as e:
                last = (e.code, e.read()[:200])
                if e.code == 409:  # already exists, owned by these keys
                    return
            except OSError as e:
                last = e
            time.sleep(0.2)
        raise RuntimeError(f"RustFS did not create bucket {bucket} in {deadline_s} s: {last}")

    def stop(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()
        self.log.close()
