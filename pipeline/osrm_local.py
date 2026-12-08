"""Run OSRM without Docker: unpack the official multi-arch image and launch its binaries with the image's own loader.

Serverless compute has no Docker daemon or root access, so the pinned OSRM image is pulled straight from the
registry, unpacked into a local root filesystem, and its executables are started through the bundled dynamic
loader with the bundled libraries. That keeps the exact OSRM build on any glibc host and works on x86_64 and
aarch64 hosts.

    python3 pipeline/osrm_local.py build --pbf roads.osm.pbf --profile car --out /local_disk0/osrm/car
    python3 pipeline/osrm_local.py serve --graph /tmp/osrm/car
"""

import argparse
import contextlib
import glob
import hashlib
import io
import json
import os
import platform
import shutil
import socket
import subprocess
import tarfile
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

REGISTRY = "ghcr.io"
REPOSITORY = "project-osrm/osrm-backend"
TAG = "v5.27.1"
ARCH = {"x86_64": "amd64", "amd64": "amd64", "aarch64": "arm64", "arm64": "arm64"}[platform.machine()]
TRIPLET = {"amd64": "x86_64-linux-gnu", "arm64": "aarch64-linux-gnu"}[ARCH]
TRUCK_PROFILE = Path(__file__).resolve().parent / "truck.lua"
INDEX_TYPES = ", ".join((
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
    "application/vnd.oci.image.manifest.v1+json",
    "application/vnd.docker.distribution.manifest.v2+json",
))


def _get(url: str, token: str, accept: str | None = None) -> bytes:
    request = urllib.request.Request(url, headers={"Authorization": f"Bearer {token}", **({"Accept": accept} if accept else {})})
    with urllib.request.urlopen(request, timeout=300) as response:
        return response.read()


def _pull_layers(dest: Path) -> list[Path]:
    token = json.loads(urllib.request.urlopen(
        f"https://{REGISTRY}/token?scope=repository:{REPOSITORY}:pull", timeout=60).read())["token"]
    base = f"https://{REGISTRY}/v2/{REPOSITORY}"
    index = json.loads(_get(f"{base}/manifests/{TAG}", token, INDEX_TYPES))
    if "manifests" in index:
        digest = next(m["digest"] for m in index["manifests"]
                      if m.get("platform", {}).get("architecture") == ARCH and m["platform"].get("os") == "linux")
        manifest = json.loads(_get(f"{base}/manifests/{digest}", token, INDEX_TYPES))
    else:
        manifest = index
    layers = []
    for i, layer in enumerate(manifest["layers"]):
        path = dest / f"layer-{i:02d}.tar.gz"
        data = _get(f"{base}/blobs/{layer['digest']}", token)
        if "sha256:" + hashlib.sha256(data).hexdigest() != layer["digest"]:
            raise RuntimeError(f"layer digest mismatch for {layer['digest']}")
        path.write_bytes(data)
        layers.append(path)
    return layers


def _extract(layer: Path, root: Path) -> None:
    with tarfile.open(layer, "r:*") as tar:
        for member in tar.getmembers():
            name = os.path.normpath(member.name.lstrip("/"))
            if name.startswith(".."):
                continue
            base = os.path.basename(name)
            target = root / name
            if base == ".wh..wh..opq":  # opaque directory: drop lower-layer contents
                for child in target.parent.glob("*"):
                    shutil.rmtree(child, ignore_errors=True) if child.is_dir() and not child.is_symlink() else child.unlink(missing_ok=True)
                continue
            if base.startswith(".wh."):
                gone = target.parent / base[4:]
                if gone.is_dir() and not gone.is_symlink():
                    shutil.rmtree(gone, ignore_errors=True)
                else:
                    gone.unlink(missing_ok=True)
                continue
            member.name = name
            if member.issym() and member.linkname.startswith("/"):
                # Keep absolute links inside the unpacked root instead of pointing at the host.
                member.linkname = os.path.relpath(root / member.linkname.lstrip("/"), target.parent)
            if member.islnk():
                member.linkname = os.path.normpath(member.linkname.lstrip("/"))
            if target.is_symlink() or (target.exists() and not target.is_dir()):
                target.unlink()
            tar.extract(member, root, filter="fully_trusted", set_attrs=not member.isdev())


class Runtime:
    """An unpacked OSRM image root filesystem."""

    def __init__(self, root: Path):
        self.root = root
        loaders = sorted(glob.glob(str(root / "lib*" / "**" / "ld-linux-*.so*"), recursive=True))
        if not loaders:
            raise RuntimeError(f"no dynamic loader in {root}")
        self.loader = loaders[0]
        self.library_path = ":".join(str(root / p) for p in (
            f"lib/{TRIPLET}", f"usr/lib/{TRIPLET}", "usr/local/lib", "lib", "usr/lib") if (root / p).exists())

    @classmethod
    def ensure(cls, local_dir: Path, cache_dir: Path | None = None) -> "Runtime":
        """Unpack the image into ``local_dir``; reuse a tarball in ``cache_dir`` (e.g. a UC Volume) when present."""
        root = Path(local_dir) / f"osrm-{TAG}-{ARCH}"
        marker = root / ".complete"
        if not marker.exists():
            shutil.rmtree(root, ignore_errors=True)
            root.mkdir(parents=True)
            cached = Path(cache_dir) / f"osrm-rootfs-{TAG}-{ARCH}.tar" if cache_dir else None
            if cached and cached.exists():
                with tarfile.open(cached) as tar:
                    tar.extractall(root, filter="fully_trusted")
            else:
                with tempfile.TemporaryDirectory() as tmp:
                    for layer in _pull_layers(Path(tmp)):
                        _extract(layer, root)
                if cached:
                    # Parallel tasks (car + truck graphs) may race to fill the cache: unique temp name, last rename wins.
                    cached.parent.mkdir(parents=True, exist_ok=True)
                    partial = cached.with_name(f"{cached.name}.{os.getpid()}-{time.time_ns()}.partial")
                    try:
                        with tarfile.open(partial, "w") as tar:
                            tar.add(root, arcname=".")
                        os.replace(partial, cached)
                    except OSError as error:
                        print(f"could not cache OSRM runtime at {cached}: {error}", flush=True)
                        with contextlib.suppress(OSError):
                            partial.unlink()
            shutil.copyfile(TRUCK_PROFILE, root / "opt" / "truck.lua")
            marker.write_text(TAG)
        return cls(root)

    def command(self, tool: str, *args: str) -> list[str]:
        return [self.loader, "--library-path", self.library_path, str(self.root / "usr" / "local" / "bin" / tool), *args]

    def run(self, tool: str, *args: str, cwd: Path | None = None) -> None:
        started = time.monotonic()
        print(f"$ {tool} {' '.join(args)}", flush=True)
        subprocess.run(self.command(tool, *args), check=True, cwd=cwd)
        print(f"{tool} finished in {time.monotonic() - started:.1f}s", flush=True)

    def profile(self, name: str) -> Path:
        return self.root / "opt" / f"{name}.lua"


def build_graph(runtime: Runtime, pbf: Path, profile: str, out: Path, threads: int | None = None) -> Path:
    """Extract, partition and customise an MLD graph; returns the ``.osrm`` base path inside ``out``."""
    threads = str(threads or os.cpu_count() or 2)
    out.mkdir(parents=True, exist_ok=True)
    staged = out / "australia.osm.pbf"
    if not staged.exists():
        os.link(pbf, staged) if os.stat(pbf).st_dev == os.stat(out).st_dev else shutil.copyfile(pbf, staged)
    runtime.run("osrm-extract", "-p", str(runtime.profile(profile)), "-t", threads, str(staged))
    base = out / "australia.osrm"
    runtime.run("osrm-partition", "-t", threads, str(base))
    runtime.run("osrm-customize", "-t", threads, str(base))
    staged.unlink()
    (out / ".complete").write_text(profile)
    return base


# Serverless only lets some loopback ports connect (measured: 9000-9009, 15000-15039 and 16000-16009 work;
# 5001+, 8080 and 20000+ are refused), and tasks sharing a VM share its network, so ports must also be free.
PORT_CANDIDATES = (*range(15000, 15040), *range(16000, 16010), *range(9000, 9010))
_claimed: set[int] = set()


def _port_free(port: int) -> bool:
    with socket.socket() as probe:
        try:
            probe.bind(("127.0.0.1", port))
            return True
        except OSError:
            return False


def _start(runtime: Runtime, base: Path, port: int, threads: int, mmap: bool, log_dir: Path):
    args = ["--algorithm", "mld", "--ip", "127.0.0.1", "--port", str(port), "--threads", str(threads),
            "--max-table-size", "1000"]
    if mmap:
        args += ["--mmap", "on"]
    log = open(log_dir / f"osrm-routed-{port}.log", "wb")
    return subprocess.Popen(runtime.command("osrm-routed", *args, str(base)), stdout=log, stderr=subprocess.STDOUT), log


def _stop(process) -> None:
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(30)
        except subprocess.TimeoutExpired:
            process.kill()


def _wait_ready(process, url: str, log_path: Path, timeout: float) -> str:
    """'ready', 'blocked' (bound but unreachable) or 'exited' (e.g. the port was taken); raises on timeout.

    Only probes once this process has logged that it is serving, so another task's server on the same port
    can never be mistaken for ours.
    """
    deadline, bound_at = time.monotonic() + timeout, None
    while time.monotonic() < deadline:
        if process.poll() is not None:
            return "exited"
        if bound_at is None:
            if "waiting for requests" in log_path.read_text(errors="replace"):
                bound_at = time.monotonic()
            else:
                time.sleep(1)
                continue
        try:
            urllib.request.urlopen(f"{url}/nearest/v1/driving/151.2093,-33.8688", timeout=5).read()
            return "ready"
        except urllib.error.HTTPError:
            return "ready"  # the server answered (e.g. NoSegment for the probe point)
        except Exception:
            if time.monotonic() - bound_at > 10:
                return "blocked"
            time.sleep(1)
    raise RuntimeError(f"{url} did not become ready within {timeout:.0f}s:\n{_tail(log_path)}")


def _tail(log_path: Path) -> str:
    return "\n".join(log_path.read_text(errors="replace").splitlines()[-25:])


@contextlib.contextmanager
def serve(runtime: Runtime, graph: Path, port: int | None = None, threads: int = 4, mmap: bool = True,
          timeout: float = 600):
    """Run osrm-routed on loopback for the duration of the block; yields the base URL it is reachable on."""
    base = Path(graph) / "australia.osrm"
    log_dir = Path(tempfile.gettempdir()) / f"fleet-{os.getuid()}"
    log_dir.mkdir(parents=True, exist_ok=True)
    candidates = [port] if port else [p for p in PORT_CANDIDATES if p not in _claimed]
    for candidate in candidates:
        if not port and not _port_free(candidate):
            continue
        process, log = _start(runtime, base, candidate, threads, mmap, log_dir)
        url = f"http://127.0.0.1:{candidate}"
        state = _wait_ready(process, url, Path(log.name), timeout)
        if state == "ready":
            break
        _stop(process)
        log.close()
        print(f"osrm-routed on {candidate}: {state}; trying another port\n{_tail(Path(log.name))}", flush=True)
    else:
        raise RuntimeError(f"osrm-routed could not serve {graph} on any of {candidates}")
    _claimed.add(candidate)
    print(f"OSRM ready at {url} ({graph})", flush=True)
    try:
        yield url
    finally:
        _stop(process)
        _claimed.discard(candidate)
        log.close()


def copy_tree(src: Path, dst: Path) -> Path:
    """Copy a graph directory (Volume <-> local disk) unless an identical complete copy is already there."""
    src, dst = Path(src), Path(dst)
    if (dst / ".complete").exists() and (src / ".complete").exists() and \
            (dst / ".complete").read_text() == (src / ".complete").read_text() and \
            sorted(p.name for p in src.iterdir()) == sorted(p.name for p in dst.iterdir()):
        return dst
    partial = dst.with_name(dst.name + ".partial")
    shutil.rmtree(partial, ignore_errors=True)
    shutil.copytree(src, partial)
    shutil.rmtree(dst, ignore_errors=True)
    os.replace(partial, dst)
    return dst


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    b = sub.add_parser("build")
    b.add_argument("--pbf", type=Path, required=True)
    b.add_argument("--profile", choices=("car", "truck"), required=True)
    b.add_argument("--out", type=Path, required=True)
    s = sub.add_parser("serve")
    s.add_argument("--graph", type=Path, required=True)
    s.add_argument("--port", type=int, help="default: first reachable candidate port")
    for p in (b, s):
        p.add_argument("--runtime-dir", type=Path, default=Path(tempfile.gettempdir()) / f"fleet-{os.getuid()}" / "osrm-runtime")
        p.add_argument("--runtime-cache", type=Path)
    args = parser.parse_args()
    runtime = Runtime.ensure(args.runtime_dir, args.runtime_cache)
    if args.command == "build":
        build_graph(runtime, args.pbf, args.profile, args.out)
    else:
        with serve(runtime, args.graph, args.port) as url:
            print(f"Serving {url}; Ctrl-C to stop", flush=True)
            while True:
                time.sleep(3600)


if __name__ == "__main__":
    main()
