#!/usr/bin/env python3
"""Measures Zoi on a large system, by hand.

Makes a registry and a store of installed packages in a temporary directory,
runs the commands users wait for, and prints how long each took:

    just build
    scripts/bench.py                         # makes about 3 GB of files
    scripts/bench.py --files 50000           # a tenth of the files
    scripts/bench.py --zoi old/zoi --keep /tmp/bench --only read

Compare two builds with the same options on an otherwise idle machine. With
--strace it counts files opened, writes, syncs and programs started instead:
those numbers depend little on the machine, but strace slows Zoi down, so no
times are shown.

Zoi gets a home, a root and databases of its own below that directory, and is
offline: nothing of this system is changed. Set TMPDIR to make it on another
disk (/tmp is often in memory). The registry is a local directory: syncing it
looks at every recipe each time. Its packages have no dependencies, except the
one the install measures.

Needs Python 3.9 on Linux or macOS, and no root.
"""

import argparse
import hashlib
import io
import json
import os
import platform
import re
import shutil
import sqlite3
import statistics
import subprocess
import sys
import tarfile
import tempfile
import time
from pathlib import Path

HANDLE = "bench"
REPO = "core"
# How many packages the installs, removals and updates change.
INSTALL = 100
UPDATE = 200
# What strace counts, by what the calls mean.
SYSCALLS = {
    "opens": ("open", "openat", "openat2"),
    "writes": ("write", "pwrite64", "writev", "pwritev"),
    "syncs": ("fsync", "fdatasync"),
    "programs": ("execve",),
}


def zoi_platform():
    """This machine as Zoi names it."""
    system = {"Darwin": "macos"}.get(platform.system(), "linux")
    machine = platform.machine()
    arch = {"x86_64": "amd64", "aarch64": "arm64"}.get(machine, machine)
    return f"{system}-{arch}"


def package_name(number):
    """The name of a package: `bench-00042`."""
    return f"bench-{number:05}"


def package_files(number, count):
    """The files of a package, below its directory in the store."""
    name = package_name(number)
    return [f"share/{name}/d{i // 50}/file-{i:04}.txt" for i in range(count)]


def recipe(name, version, dependencies=()):
    """A recipe without anything to build."""
    text = f"""metadata({{
  name = "{name}",
  repo = "{REPO}",
  version = "{version}",
  description = "Benchmark package {name}",
  license = "MIT",
  maintainer = {{ name = "bench", email = "bench@example.com" }},
  types = {{ "pre-compiled" }},
}})
"""
    if dependencies:
        listed = ", ".join(f'"zoi:@{REPO}/{d}"' for d in dependencies)
        text += f"dependencies({{ runtime = {{ {listed} }} }})\n"
    return text


def zstd_stored(data):
    """`data` as a zstd frame of uncompressed blocks.

    Python has no zstd before 3.14, and an archive need not be small here.
    """
    frame = bytearray(b"\x28\xb5\x2f\xfd\xe0")
    frame += len(data).to_bytes(8, "little")
    size = 128 * 1024
    for start in range(0, len(data), size):
        block = data[start : start + size]
        last = start + size >= len(data)
        frame += (len(block) << 3 | last).to_bytes(3, "little") + block
    return bytes(frame)


class Fixture:
    """The registry, the installed packages and the environment for Zoi."""

    def __init__(self, root, options):
        self.root = root
        self.options = options
        self.per_package = options.files // options.installed
        self.registry = root / "registry"
        self.db = root / "db"
        self.store = root / "data/zoi/pkgs/store"
        # Zoi keeps archives outside the root it installs into.
        self.archives = root / "cache/zoi/archives"
        self.env = {
            "PATH": os.environ.get("PATH", ""),
            "HOME": str(root / "home"),
            "XDG_DATA_HOME": "/data",
            "XDG_STATE_HOME": "/state",
            "XDG_CONFIG_HOME": "/config",
            "XDG_CACHE_HOME": str(root / "cache"),
            "ZOI_DB_DIR": str(self.db),
            "LC_ALL": "C",
            "NO_COLOR": "1",
        }

    def make(self):
        """Writes everything but the databases, which Zoi makes."""
        for path in (self.registry, self.db, self.store, self.archives):
            path.mkdir(parents=True)
        (self.root / "home").mkdir()
        config = self.root / "config/zoi"
        config.mkdir(parents=True)
        # JSON is YAML too.
        (config / "config.yaml").write_text(
            json.dumps(
                {
                    "default_registry": {
                        "handle": HANDLE,
                        "url": str(self.registry),
                    },
                    "repos": [REPO],
                    "telemetry_enabled": False,
                }
            )
        )
        url = "https://example.invalid/{name}-{full_version}-{platform}.zpa"
        (self.registry / "repo.yaml").write_text(
            json.dumps(
                {
                    "name": HANDLE,
                    "handle": HANDLE,
                    "description": "Generated by scripts/bench.py",
                    "pkg": [{"type": "main", "url": url}],
                }
            )
        )
        for number in range(self.options.packages):
            self.publish(number, "1.0.0", self.dependencies(number))
        for number in range(self.options.installed):
            self.install(number)
        for number in self.to_install():
            self.archive(number, "1.0.0")

    def to_install(self):
        """The packages the install adds: none is installed before."""
        first = self.options.installed
        return range(first, first + INSTALL)

    def dependencies(self, number):
        """The first package to install needs the others."""
        wanted = self.to_install()
        if number != wanted[0]:
            return []
        return [package_name(other) for other in wanted[1:]]

    def publish(self, number, version, dependencies=()):
        """Puts a package into the registry."""
        name = package_name(number)
        directory = self.registry / REPO / name
        directory.mkdir(parents=True, exist_ok=True)
        text = recipe(name, version, dependencies)
        (directory / f"{name}.pkg.lua").write_text(text)

    def install(self, number):
        """Puts a package into the store, as an install leaves it."""
        name = package_name(number)
        source = f"#{HANDLE}@{REPO}/{name}"
        digest = hashlib.sha512(source.encode()).hexdigest()
        package = self.store / f"{digest[:32]}-{name}"
        version = package / "1.0.0-1"
        installed = []
        digests = {}
        for file in package_files(number, self.per_package):
            path = version / file
            path.parent.mkdir(parents=True, exist_ok=True)
            content = file.encode()
            path.write_bytes(content)
            sha512 = hashlib.sha512(content).hexdigest()
            installed.append(str(path))
            digests[str(path)] = f"sha512-{sha512}"
        version.mkdir(parents=True, exist_ok=True)
        (version / "package.pkg.lua").write_text(recipe(name, "1.0.0"))
        manifest = {
            "name": name,
            "version": "1.0.0",
            "revision": "1",
            "repo": REPO,
            "repo_type": "official",
            "registry_handle": HANDLE,
            "package_type": "package",
            "description": f"Benchmark package {name}",
            "reason": "Direct",
            "scope": "user",
            "platform": zoi_platform(),
            "installed_files": installed,
            "file_digests": digests,
        }
        (version / "manifest.json").write_text(json.dumps(manifest, indent=2))
        (package / "latest").symlink_to("1.0.0-1")

    def archive(self, number, version):
        """Puts a package's archive into the cache, as a download does."""
        name = package_name(number)
        files, pool, contents = [], {}, {}
        for file in package_files(number, self.per_package):
            content = f"{file} {version}".encode()
            digest = "sha512-" + hashlib.sha512(content).hexdigest()
            dest = "${pkgstore}/" + file
            files.append({"dest": dest, "hash": digest, "mode": 0o644})
            pool[digest] = {"size": len(content)}
            contents[f"pool/{digest}"] = content
        manifest = {
            "version": "2",
            "pool": pool,
            "mappings": {"": {"scopes": {"user": {"files": files}}}},
        }
        lua = recipe(name, version, self.dependencies(number))
        entries = {
            f"{name}.pkg.lua": lua.encode(),
            "manifest.json": json.dumps(manifest).encode(),
            **contents,
        }
        buffer = io.BytesIO()
        with tarfile.open(
            fileobj=buffer, mode="w", format=tarfile.GNU_FORMAT
        ) as tar:
            for entry, content in entries.items():
                info = tarfile.TarInfo(entry)
                info.size = len(content)
                info.mode = 0o644
                tar.addfile(info, io.BytesIO(content))
        file_name = f"{name}-{version}-1-{zoi_platform()}.zpa"
        (self.archives / file_name).write_bytes(zstd_stored(buffer.getvalue()))

    def fill_databases(self):
        """Adds the file lists a sync gets from a registry that publishes
        them, and the rows the installs left."""
        with_files = range(self.options.installed)
        registry = self.db / f"{HANDLE}.db"
        connection = sqlite3.connect(registry)
        ids = dict(connection.execute("SELECT name, id FROM packages"))
        connection.executemany(
            "INSERT INTO package_files (package_id, path) VALUES (?, ?)",
            (
                (ids[package_name(number)], "${pkgstore}/" + file)
                for number in with_files
                for file in package_files(number, self.per_package)
            ),
        )
        connection.commit()
        connection.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        connection.close()

        local = self.db / "local.db"
        for old in self.db.glob("local.db*"):
            old.unlink()
        shutil.copyfile(registry, local)
        connection = sqlite3.connect(local)
        connection.execute("PRAGMA foreign_keys = ON")
        connection.execute(
            "DELETE FROM packages WHERE name >= ?",
            (package_name(self.options.installed),),
        )
        connection.execute(
            "UPDATE packages SET scope = 'user', reason = 'direct'"
        )
        connection.execute("DELETE FROM index_cache")
        connection.commit()
        connection.close()

    def publish_updates(self):
        """Publishes a new version of some of the installed packages."""
        for number in range(UPDATE):
            self.publish(number, "2.0.0")
            self.archive(number, "2.0.0")


class Bench:
    """Runs Zoi in a fixture and prints what each command cost."""

    def __init__(self, fixture, options):
        self.fixture = fixture
        self.options = options
        self.log = fixture.root / "zoi.log"
        self.failed = 0
        columns = SYSCALLS if options.strace else ("median", "fastest")
        print(f"{'':32}" + "".join(f"{c:>11}" for c in columns), flush=True)

    def zoi(self, arguments, trace=None):
        """Runs Zoi once and returns its exit code and the seconds."""
        command = [str(self.options.zoi), "--offline", "--root"]
        command += [str(self.fixture.root), *arguments]
        if trace:
            calls = ",".join("?" + c for g in SYSCALLS.values() for c in g)
            command = [
                "strace",
                "-f",
                "-c",
                "-U",
                "name,calls",
                "-e",
                f"trace={calls}",
                "-o",
                str(trace),
                *command,
            ]
        with open(self.log, "a", encoding="utf-8") as log:
            log.write(f"\n$ {' '.join(command)}\n")
            log.flush()
            start = time.perf_counter()
            code = subprocess.run(
                command,
                env=self.fixture.env,
                cwd=self.fixture.root / "home",
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=subprocess.STDOUT,
                check=False,
            ).returncode
            return code, time.perf_counter() - start

    def measure(self, label, arguments, runs=1, expected=(0,)):
        """Runs a command `runs` times (once with strace) and prints it."""
        if self.options.strace:
            trace = self.fixture.root / "strace.txt"
            code, _ = self.zoi(arguments, trace)
            codes = [code]
            counts = {
                name: int(calls)
                for name, calls in re.findall(
                    r"^\s*(\w+)\s+(\d+)\s*$", trace.read_text(), re.MULTILINE
                )
            }
            columns = [
                f"{sum(counts.get(call, 0) for call in calls):>11}"
                for calls in SYSCALLS.values()
            ]
        else:
            results = [self.zoi(arguments) for _ in range(runs)]
            codes = [code for code, _ in results]
            times = [seconds for _, seconds in results]
            columns = [
                f"{value:>10.3f}s"
                for value in (statistics.median(times), min(times))
            ]
        bad = [code for code in codes if code not in expected]
        note = f"  FAILED (exit code {bad[0]})" if bad else ""
        self.failed += bool(bad)
        print(f"{label:32}" + "".join(columns) + note, flush=True)

    def read(self):
        """The commands that change nothing."""
        runs = self.options.runs
        name = package_name(self.options.installed // 2)
        file = package_files(self.options.installed - 1, self.per_package())[0]
        last = next(self.fixture.store.glob(f"*-{self.last_installed()}"))
        path = str(last / "1.0.0-1" / file)
        for label, arguments, expected in (
            ("version", ["version"], (0,)),
            (
                "complete an installed package",
                ["complete", "bash", "3", "zoi", "uninstall", "bench-01"],
                (0,),
            ),
            (
                "command-not-found",
                ["command-not-found", "no-such-command"],
                (0, 1, 127),
            ),
            ("search", ["search", "benchmark"], (0,)),
            ("search --files", ["search", "--files", "file-0000"], (0,)),
            ("show", ["show", f"@{REPO}/{name}"], (0,)),
            ("list", ["list"], (0,)),
            ("files", ["files", name], (0,)),
            ("provides", ["provides", "file-0000.txt"], (0,)),
            ("owner", ["owner", path], (0,)),
            ("owner, of no package", ["owner", str(self.log)], (0, 1)),
            ("sync", ["sync", "--no-pm"], (0,)),
            (
                "update --all, nothing to do",
                ["--yes", "update", "--all", "--scope", "user"],
                (0,),
            ),
        ):
            self.measure(label, arguments, runs, expected)

    def change(self):
        """The commands that change packages: each can run only once."""
        first = package_name(self.fixture.to_install()[0])
        user = ["--scope", "user"]
        self.measure(
            f"install, {INSTALL} packages",
            ["--yes", "install", f"@{REPO}/{first}", *user],
        )
        removed = [
            f"@{REPO}/{package_name(n)}" for n in self.fixture.to_install()
        ]
        self.measure(
            f"uninstall, {INSTALL} packages",
            ["--yes", "uninstall", *removed, *user],
        )
        self.fixture.publish_updates()
        self.measure(f"sync, {UPDATE} new versions", ["sync", "--no-pm"])
        self.measure(
            f"update --all, {UPDATE} packages",
            ["--yes", "update", "--all", *user],
        )

    def per_package(self):
        """How many files each package has."""
        return self.fixture.per_package

    def last_installed(self):
        """The name of the last installed package."""
        return package_name(self.options.installed - 1)


def parse_options():
    """The command line, checked."""
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    add = parser.add_argument
    add("--zoi", type=Path, default=Path("target/release/zoi"))
    add("--packages", type=int, default=5000, help="in the registry")
    add("--installed", type=int, default=2000, help="of them installed")
    add("--files", type=int, default=500_000, help="of all installed packages")
    add("--runs", type=int, default=5, help="of what changes nothing")
    add("--only", choices=("read", "change"), help="run only these commands")
    add("--strace", action="store_true", help="count system calls instead")
    add(
        "--keep",
        type=Path,
        metavar="DIR",
        help="make everything in DIR, which must not exist, and keep it",
    )
    options = parser.parse_args()
    if platform.system() not in ("Linux", "Darwin"):
        parser.error("this needs Linux or macOS")
    if os.geteuid() == 0:
        parser.error("do not run this as root: Zoi would use other paths")
    options.zoi = options.zoi.resolve()
    if not os.access(options.zoi, os.X_OK):
        parser.error(f"{options.zoi} is missing: run `just build` or set --zoi")
    if options.strace and not shutil.which("strace"):
        parser.error("strace is not installed")
    if options.installed < UPDATE:
        parser.error(f"--installed must be at least {UPDATE}")
    if options.packages < options.installed + INSTALL:
        parser.error(f"--packages must be at least {INSTALL} over --installed")
    if options.files < options.installed:
        parser.error("--files must be at least one per installed package")
    if options.runs < 1:
        parser.error("--runs must be at least 1")
    return options


def run(root, options):
    """Makes the fixture in `root` and measures. Returns the exit code."""
    fixture = Fixture(root, options)
    print(
        f"Making {options.packages} packages, {options.installed} of them "
        f"installed with {fixture.per_package} files each, in {root}...",
        flush=True,
    )
    fixture.make()
    bench = Bench(fixture, options)
    bench.measure("first sync", ["sync", "--no-pm"])
    if bench.failed:
        print(bench.log.read_text(encoding="utf-8"), file=sys.stderr)
        return 1
    fixture.fill_databases()
    # The first commands build Zoi's caches, which is not what is measured.
    bench.zoi(["list"])
    bench.zoi(["--yes", "update", "--all", "--scope", "user"])
    if options.only != "change":
        bench.read()
    if options.only != "read":
        bench.change()
    if bench.failed:
        print(f"{bench.failed} command(s) failed. The end of Zoi's output:")
        print("\n".join(bench.log.read_text("utf-8").splitlines()[-40:]))
    return 1 if bench.failed else 0


def main():
    """Runs the benchmark."""
    options = parse_options()
    if options.keep:
        options.keep.mkdir(parents=True)
        root = options.keep.resolve()
        code = run(root, options)
        print(f"Kept: {root} (Zoi's output is in zoi.log)")
        return code
    with tempfile.TemporaryDirectory(prefix="zoi-bench-") as directory:
        return run(Path(directory).resolve(), options)


if __name__ == "__main__":
    sys.exit(main())
