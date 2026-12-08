"""Shared helpers for the fleet bundle's serverless job tasks.

Serverless Python tasks execute the entry file without ``__file__``, so every entry script receives ``--repo``
(the bundle's synced files root) and calls :func:`bootstrap` before importing repo modules.
"""

from __future__ import annotations

import argparse
import contextlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path


def bootstrap() -> Path:
    """Put the repo's pipeline/ directory on sys.path; returns the repo root."""
    argv = sys.argv
    repo = next((argv[i + 1] for i, a in enumerate(argv[:-1]) if a == "--repo"), None)
    if repo is None:
        raise SystemExit("--repo <bundle files path> is required")
    root = Path(repo)
    path = str(root / "pipeline")
    if path not in sys.path:
        sys.path.insert(0, path)
    return root


def parser(description: str, run: bool = True) -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description=description)
    p.add_argument("--repo", type=Path, required=True)
    p.add_argument("--catalog", required=True)
    p.add_argument("--schema", required=True)
    if run:
        p.add_argument("--run", required=True)
    else:
        p.set_defaults(run="")
    return p


def local_dir(*parts: str) -> Path:
    base = Path("/local_disk0") if os.access("/local_disk0", os.W_OK) else Path(tempfile.gettempdir())
    # Serverless tasks of one job can share a VM under different Unix users: keep a per-user tree.
    path = base.joinpath(f"fleet-{os.getuid()}", *parts)
    path.mkdir(parents=True, exist_ok=True)
    return path


@dataclass(frozen=True)
class Paths:
    catalog: str
    schema: str
    run: str

    @classmethod
    def of(cls, args) -> "Paths":
        return cls(args.catalog, args.schema, args.run)

    @property
    def fq(self) -> str:
        return f"{self.catalog}.{self.schema}"

    @property
    def assets(self) -> Path:
        return Path(f"/Volumes/{self.catalog}/{self.schema}/assets")

    @property
    def raw(self) -> Path:
        return Path(f"/Volumes/{self.catalog}/{self.schema}/raw/{self.run}")

    @property
    def osm(self) -> Path:
        return self.assets / "osm"

    @property
    def osrm(self) -> Path:
        return self.assets / "osrm"

    @property
    def bin(self) -> Path:
        return self.assets / "bin"

    @property
    def run_dir(self) -> Path:
        return self.assets / "runs" / self.run

    @property
    def live_dir(self) -> Path:
        return self.assets / "live" / self.run

    @property
    def current(self) -> Path:
        """Pointer the live job waits for: written last by fleet_generate."""
        return self.assets / "CURRENT.json"

    def shard_dir(self, shard: int) -> Path:
        return self.raw / f"shard-{shard:02d}"

    def shard_dirs(self) -> list[Path]:
        return sorted(p for p in self.raw.glob("shard-*") if (p / "_SUCCESS").exists())


def log(message: str) -> None:
    print(f"[{time.strftime('%H:%M:%S')}] {message}", flush=True)


def run(cmd: list[str], **kw) -> None:
    log("$ " + " ".join(str(c) for c in cmd))
    subprocess.run([str(c) for c in cmd], check=True, **kw)


def copy_tree_parallel(src: Path, dst: Path, workers: int = 16) -> None:
    """Copy a directory tree with concurrent file writes.

    Volume writes go through a network file mount where each file has a fixed round-trip cost (~1 s for a
    5 MB file), so copying one file at a time ran at ~3 MB/s; concurrent writers overlap that latency.
    """
    from concurrent.futures import ThreadPoolExecutor

    files = [p for p in src.rglob("*") if p.is_file()]
    for directory in sorted({dst / p.parent.relative_to(src) for p in files} | {dst}):
        directory.mkdir(parents=True, exist_ok=True)
    with ThreadPoolExecutor(max_workers=workers) as pool:
        for _ in pool.map(lambda p: shutil.copyfile(p, dst / p.relative_to(src)), files):
            pass


def save(local: Path, target: Path) -> Path:
    """Copy a file or directory to a Volume path atomically (write .partial, then rename)."""
    target.parent.mkdir(parents=True, exist_ok=True)
    partial = target.with_name(target.name + ".partial")
    if partial.is_dir():
        shutil.rmtree(partial)
    elif partial.exists():
        partial.unlink()
    started = time.monotonic()
    if local.is_dir():
        copy_tree_parallel(local, partial)
        if target.exists():
            shutil.rmtree(target)
    else:
        shutil.copyfile(local, partial)
    os.replace(partial, target)
    size = sum(p.stat().st_size for p in target.rglob("*") if p.is_file()) if target.is_dir() else target.stat().st_size
    log(f"copied {target.name} to {target.parent} ({size / 2**20:,.0f} MiB in {time.monotonic() - started:.0f}s)")
    return target


def fetch(source: Path, name: str | None = None) -> Path:
    """Copy a Volume file to local disk (once per task) and return the local path."""
    dest = local_dir("inputs") / (name or source.name)
    if not dest.exists() or dest.stat().st_size != source.stat().st_size:
        shutil.copyfile(source, dest.with_suffix(dest.suffix + ".partial"))
        os.replace(dest.with_suffix(dest.suffix + ".partial"), dest)
    return dest


def fleetsim(paths: Paths, repo: Path) -> Path:
    from ensure_fleetsim import ensure_binary

    return ensure_binary(paths.bin, repo / "sim")


@contextlib.contextmanager
def osrm_servers(paths: Paths, threads: int = 2):
    """Copy both graphs from the Volume to local disk and serve them; yields (car_url, truck_url)."""
    import osrm_local

    runtime = osrm_local.Runtime.ensure(local_dir("osrm-runtime"), paths.osrm)
    with contextlib.ExitStack() as stack:
        urls = {}
        for profile in ("car", "truck"):
            graph = osrm_local.copy_tree(paths.osrm / profile, local_dir("osrm") / profile)
            urls[profile] = stack.enter_context(osrm_local.serve(runtime, graph, threads=threads))
        yield urls["car"], urls["truck"]


def write_json(path: Path, data) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    partial = path.with_name(path.name + ".partial")
    partial.write_text(json.dumps(data, indent=2))
    os.replace(partial, path)


def task_value(key: str, value) -> None:
    try:
        from databricks.sdk.runtime import dbutils

        dbutils.jobs.taskValues.set(key=key, value=value)
    except Exception as error:  # local runs
        log(f"task value {key}={value!r} not set: {error}")
