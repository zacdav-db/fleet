"""Find or build the fleetsim binary for this machine's architecture.

Binaries are cached as ``<cache_dir>/fleetsim-<arch>-<source hash>`` (for example on a UC Volume),
so a job on new compute only compiles when the simulator source changes or the architecture differs.

    python3 pipeline/ensure_fleetsim.py --source sim --cache /Volumes/<catalog>/<schema>/assets/bin
"""

import argparse
import hashlib
import os
import platform
import shutil
import subprocess
import tempfile
from pathlib import Path

RUSTUP = "https://sh.rustup.rs"


def source_hash(source: Path) -> str:
    digest = hashlib.sha256()
    files = [source / "Cargo.toml", source / "Cargo.lock"]
    files += sorted(p for p in (source / "src").rglob("*") if p.is_file())
    files += sorted(p for p in (source / "data").rglob("*") if p.is_file())
    for path in files:
        digest.update(path.relative_to(source).as_posix().encode())
        digest.update(b"\0")
        digest.update(path.read_bytes())
        digest.update(b"\0")
    return digest.hexdigest()[:16]


def binary_name(source: Path) -> str:
    return f"fleetsim-{platform.machine()}-{source_hash(source)}"


def _cargo(env: dict) -> str:
    found = shutil.which("cargo", path=env.get("PATH"))
    if found:
        return found
    cargo_home = Path(env["CARGO_HOME"])
    installer = cargo_home.parent / "rustup-init.sh"
    installer.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(["curl", "--proto", "=https", "--tlsv1.2", "-sSf", "-o", str(installer), RUSTUP], check=True)
    subprocess.run(["sh", str(installer), "-y", "--profile", "minimal", "--no-modify-path"], check=True, env=env)
    return str(cargo_home / "bin" / "cargo")


def build(source: Path, dest: Path) -> Path:
    """Compile a release binary from ``source`` and atomically place it at ``dest``."""
    work = Path(tempfile.mkdtemp(prefix="fleetsim-build-"))
    env = dict(os.environ)
    env.setdefault("CARGO_HOME", str(Path.home() / ".cargo"))
    env.setdefault("RUSTUP_HOME", str(Path.home() / ".rustup"))
    env["PATH"] = f"{env['CARGO_HOME']}/bin:{env.get('PATH', '')}"
    # Workspace files and Volumes are not ideal build roots; copy the crate to local disk first.
    crate = work / "sim"
    shutil.copytree(source, crate, ignore=shutil.ignore_patterns("target"))
    cargo = _cargo(env)
    subprocess.run([cargo, "build", "--release", "--locked", "--manifest-path", str(crate / "Cargo.toml")],
                   check=True, env={**env, "CARGO_TARGET_DIR": str(work / "target")})
    built = work / "target" / "release" / "fleetsim"
    dest.parent.mkdir(parents=True, exist_ok=True)
    partial = dest.with_name(dest.name + f".partial-{os.getpid()}")
    shutil.copyfile(built, partial)
    partial.chmod(0o755)
    os.replace(partial, dest)
    shutil.rmtree(work, ignore_errors=True)
    return dest


def ensure_binary(cache_dir: Path, source: Path) -> Path:
    """Return a runnable fleetsim for this architecture, building and caching it if needed."""
    cached = Path(cache_dir) / binary_name(Path(source))
    if not cached.exists():
        print(f"Building {cached.name} from {source}", flush=True)
        build(Path(source), cached)
    else:
        print(f"Using cached {cached}", flush=True)
    # Volumes may not preserve the exec bit or allow exec; run from a local copy.
    local = Path(tempfile.gettempdir()) / f"fleet-{os.getuid()}" / cached.name
    local.parent.mkdir(parents=True, exist_ok=True)
    if not local.exists():
        shutil.copyfile(cached, local)
    local.chmod(0o755)
    return local


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--source", type=Path, required=True, help="the repo's sim/ crate directory")
    parser.add_argument("--cache", type=Path, required=True)
    args = parser.parse_args()
    print(ensure_binary(args.cache, args.source))


if __name__ == "__main__":
    main()
