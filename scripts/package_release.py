"""Build and check a release archive for the current platform. Publishes nothing.

    python -B scripts/package_release.py                  # build into target/dist
    python -B scripts/package_release.py --checksums      # then write SHA256SUMS

Run it on each platform and collect the archives in one directory before the
second command. See docs/releasing.md. Only the standard library is needed.
"""

import argparse
import gzip
import hashlib
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile
import time
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DOCUMENTS = ("README.md", "CHANGELOG.md", "SECURITY.md")


def run(*command, **options):
    return subprocess.run(command, cwd=ROOT, check=True, stdout=subprocess.PIPE, encoding="utf-8", **options).stdout


def build(host):
    home = os.environ.get("CARGO_HOME") or str(Path.home() / ".cargo")
    # Panic messages carry source paths. Without this they show the builder's home directory.
    flags = [f"--remap-path-prefix={home}=/cargo", f"--remap-path-prefix={ROOT}=/ferrumdb"]
    if "windows-msvc" in host:
        # No separate Visual C++ runtime installation is needed.
        flags += ["-C", "target-feature=+crt-static"]
    target = ROOT / "target" / "package"
    environment = {**os.environ, "CARGO_ENCODED_RUSTFLAGS": "\x1f".join(flags), "CARGO_TARGET_DIR": str(target)}
    run("cargo", "build", "--release", "--locked", "--bin", "ferrumdb",
        "--config", "profile.release.strip=true", env=environment)
    return target / "release" / ("ferrumdb.exe" if "windows" in host else "ferrumdb")


def check(program, version):
    """The binary leaks no local path, reports its version, and serves and stops."""
    content = program.read_bytes().lower()
    # Paths such as /root or /src in a container are not personal, and are common substrings.
    for private in (path for path in {Path.home(), ROOT} if len(path.parts) > 2):
        for form in {str(private), private.as_posix()}:
            if form.lower().encode() in content:
                raise SystemExit(f"the program contains the local path {form}")
    if run(str(program), "--version").strip() != f"FerrumDB v{version}":
        raise SystemExit("unexpected --version output")
    with tempfile.TemporaryDirectory() as directory:
        server = subprocess.Popen([str(program), "--port", "0", "--interactive"], cwd=directory, encoding="utf-8",
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        try:
            server.stdout.readline()
            address = server.stdout.readline().split()[-1]
            run(str(program), "--health-check", address, timeout=10)
            output, _ = server.communicate("quit\n", timeout=20)
        finally:
            server.kill()
            server.wait()
        if server.returncode or not output.startswith("Shutdown graceful"):
            raise SystemExit(f"the program did not stop gracefully: {output}")


def licenses(host):
    """License texts of everything compiled into the program."""
    tree = run("cargo", "tree", "--locked", "-e", "normal", "--target", host, "--prefix", "none", "-f", "{p}")
    linked = {tuple(line.split()[:2]) for line in tree.splitlines()}
    packages = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1"))["packages"]
    parts = ["Third-party software compiled into this program.\n"]
    for package in sorted(packages, key=lambda p: p["name"]):
        if package["source"] is None or (package["name"], "v" + package["version"]) not in linked:
            continue
        files = [f for f in sorted(Path(package["manifest_path"]).parent.iterdir())
                 if f.is_file() and re.match(r"licen[cs]e|copying|notice", f.name, re.I)]
        if not files:
            raise SystemExit(f"no license file in {package['name']}")
        parts.append(f"{'=' * 78}\n{package['name']} {package['version']} ({package['license']})\n")
        parts += [f"--- {f.name}\n\n{f.read_text(encoding='utf-8').strip()}\n" for f in files]
    return "\n".join(parts).encode()


def rust_notice():
    """The notice for the Rust standard library, which every Rust program contains."""
    for notice in Path(run("rustc", "--print", "sysroot").strip()).glob("share/doc/**/COPYRIGHT-library.html"):
        return notice.read_bytes()
    raise SystemExit("the toolchain has no COPYRIGHT-library.html")


def pack(path, name, files, modified):
    if path.suffix == ".zip":
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
            for file, content in files.items():
                entry = zipfile.ZipInfo(f"{name}/{file}", time.gmtime(modified)[:6])
                entry.compress_type = zipfile.ZIP_DEFLATED
                archive.writestr(entry, content)
        return
    with path.open("wb") as raw, gzip.GzipFile("", "wb", fileobj=raw, mtime=modified) as packed:
        with tarfile.open(fileobj=packed, mode="w") as archive:
            for file, content in files.items():
                entry = tarfile.TarInfo(f"{name}/{file}")
                entry.size, entry.mtime = len(content), modified
                entry.mode = 0o755 if file == "ferrumdb" else 0o644
                archive.addfile(entry, io.BytesIO(content))


def package(output, allow_dirty):
    dirty = bool(run("git", "status", "--porcelain").strip())
    if dirty and not allow_dirty:
        raise SystemExit("the working tree has changes. Commit them, or use --allow-dirty for a trial build")
    compiler = run("rustc", "-vV")
    host = re.search(r"^host: (.+)$", compiler, re.M).group(1)
    version = json.loads(run("cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"))["packages"][0][
        "version"]
    commit, modified = run("git", "log", "-1", "--format=%H %ct").split()
    program = build(host)
    check(program, version)
    files = {program.name: program.read_bytes()}
    for document in DOCUMENTS:
        files[document] = (ROOT / document).read_bytes()
    if (ROOT / "LICENSE").exists():
        files["LICENSE"] = (ROOT / "LICENSE").read_bytes()
    else:
        print("WARNING: no LICENSE file. Do not publish this archive before the owner has chosen one.")
    files["THIRD-PARTY-LICENSES.txt"] = licenses(host)
    files["RUST-STANDARD-LIBRARY-LICENSES.html"] = rust_notice()
    state = "with uncommitted changes" if dirty else "clean"
    files["BUILD-INFO.txt"] = f"commit: {commit} ({state})\n{compiler}".encode()
    name = f"ferrumdb-{version}-{host}"
    output.mkdir(parents=True, exist_ok=True)
    path = output / (name + (".zip" if "windows" in host else ".tar.gz"))
    pack(path, name, files, int(modified))
    print(f"{path.name}: {path.stat().st_size:,} bytes, {len(files)} files, commit {commit[:7]} ({state})")


def checksums(output):
    archives = sorted(p for p in output.iterdir() if p.name.endswith((".zip", ".tar.gz")))
    if not archives:
        raise SystemExit(f"no archives in {output}")
    lines = [f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n" for p in archives]
    (output / "SHA256SUMS").write_bytes("".join(lines).encode())
    print("".join(lines), end="")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--output", type=Path, default=ROOT / "target" / "dist")
    parser.add_argument("--checksums", action="store_true", help="write SHA256SUMS for the archives already there")
    parser.add_argument("--allow-dirty", action="store_true", help="trial build with uncommitted changes")
    options = parser.parse_args()
    if options.checksums:
        checksums(options.output)
    else:
        package(options.output, options.allow_dirty)


if __name__ == "__main__":
    sys.exit(main())
