"""The stock OpenSearch tarballs the rig runs, and the hash check that guards them.

A tarball is used only when its SHA-256 equals the one recorded here, whether it
was just downloaded or found in the cache. A mismatch deletes nothing and starts
nothing: the rig stops and names both hashes.

The hashes were taken from tarballs whose SHA-512 matched the `.sha512` file
artifacts.opensearch.org publishes beside each one.
"""
import hashlib
import os
import shutil
import tarfile
import urllib.request
from pathlib import Path

VERSION = "3.10.0"

# name -> (url, sha256, bytes)
DISTS = {
    # The core distribution with its modules and no plugins: enough for the
    # cluster-state codec, the Zen2 follower and the shard wire, at a quarter
    # of the download.
    "min": (
        "https://artifacts.opensearch.org/releases/core/opensearch/3.10.0/"
        "opensearch-min-3.10.0-linux-x64.tar.gz",
        "2740f9ac475ae3d663fa1100d908b739d467ef1ef7e7dcea59ccda4521b2c6b0",
        252_703_714,
    ),
    # The bundle with every bundled plugin: every cluster-state custom a
    # default distribution can publish.
    "bundle": (
        "https://artifacts.opensearch.org/releases/bundle/opensearch/3.10.0/"
        "opensearch-3.10.0-linux-x64.tar.gz",
        "e3ad22d05a31d4661a98ded82a9f80928dbc1f2d551458e50789eb3dd05fcdda",
        1_096_510_009,
    ),
}

CHUNK = 1 << 20


class HashMismatch(Exception):
    """A tarball whose SHA-256 is not the recorded one."""


def sha256_of(path):
    """The hex SHA-256 of a file, read in 1 MiB chunks."""
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        while True:
            chunk = f.read(CHUNK)
            if not chunk:
                return digest.hexdigest()
            digest.update(chunk)


def verify(path, expected):
    """Raises HashMismatch unless the file at `path` hashes to `expected`."""
    actual = sha256_of(path)
    if actual != expected:
        raise HashMismatch(
            f"{path}: SHA-256 {actual}, expected {expected}; refusing to run it"
        )


def fetch(name, cache_dir):
    """The verified tarball for distribution `name`, downloaded into `cache_dir`
    when it is not there yet."""
    url, sha, size = DISTS[name]
    cache_dir = Path(cache_dir)
    cache_dir.mkdir(parents=True, exist_ok=True)
    path = cache_dir / url.rsplit("/", 1)[1]
    if not path.exists():
        partial = path.with_suffix(path.suffix + ".part")
        print(f"stock-rig: downloading {url} ({size / 1e6:.0f} MB)", flush=True)
        with urllib.request.urlopen(url, timeout=60) as resp, open(partial, "wb") as out:
            shutil.copyfileobj(resp, out, CHUNK)
        os.replace(partial, path)
    verify(path, sha)
    return path


def install(name, cache_dir, install_root):
    """The OpenSearch home of distribution `name`, extracted under
    `install_root` once; the tarball is verified first every time."""
    tarball = fetch(name, cache_dir)
    home = Path(install_root) / f"{name}-{VERSION}"
    marker = home / ".extracted"
    if marker.exists():
        return home
    if home.exists():
        shutil.rmtree(home)
    tmp = Path(install_root) / f".{name}-{VERSION}.tmp"
    if tmp.exists():
        shutil.rmtree(tmp)
    tmp.mkdir(parents=True)
    with tarfile.open(tarball) as tar:
        tar.extractall(tmp, filter="tar") if hasattr(tarfile, "data_filter") else tar.extractall(tmp)
    (top,) = list(tmp.iterdir())
    os.replace(top, home)
    tmp.rmdir()
    marker.write_text(f"{name} {VERSION}\n")
    return home
