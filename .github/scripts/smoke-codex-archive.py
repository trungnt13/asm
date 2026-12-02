import argparse
import hashlib
import json
import os
import re
import selectors
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from asm_release_archives import LINUX_MUSL, PACKAGE_PREFIXES, RELEASE_TARGETS
from asm_release_archives import SINGLE_BINARIES

repo_root = Path(__file__).resolve().parents[2]
os.environ.setdefault("CODEX_REPO_ROOT", str(repo_root))
sys.path.insert(0, str(repo_root / "scripts"))

from codex_package.layout import validate_package_dir
from codex_package.targets import PACKAGE_VARIANTS
from codex_package.targets import TARGET_SPECS

GNU_VOICE_TARGET = "x86_64-unknown-linux-gnu"
VOICE_DIR = "codex-resources/voice"
VOICE_HELPER = f"{VOICE_DIR}/bin/codex-voice-host"
VOICE_NOTICES = {
    "NOTICE.md",
    "sources.json",
    "licenses/LGPL-2.1.txt",
    "licenses/Opus.txt",
    "licenses/PCRE2.md",
    "licenses/libffi.txt",
    "licenses/proxy-libintl.txt",
    "licenses/sljit.txt",
    "licenses/zlib.txt",
}


def verify_voice_package(package, version):
    sys.path.insert(0, str(repo_root / "third_party/voice"))
    from linux_runtime import SYSTEM_IMPORTS, finalize_copy, inspect
    from package_runtime import runtime_files
    from runtime import digest

    voice = package / VOICE_DIR
    commit = subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=repo_root, text=True
    ).strip()
    libraries = runtime_files(voice, GNU_VOICE_TARGET, public_release=True)
    receipt = json.loads((voice / "runtime.json").read_text())
    expected = {f"{VOICE_DIR}/{name}": checksum for name, checksum in libraries.items()}
    for name in VOICE_NOTICES:
        checksum = digest(voice / name)
        if checksum != digest(repo_root / "third_party/voice" / name):
            raise SystemExit(f"Voice notice differs from the candidate: {name}")
        expected[f"{VOICE_DIR}/{name}"] = checksum
    expected.update(
        {name: digest(package / name) for name in ("bin/codex", VOICE_HELPER)}
    )
    manifest_fields = json.loads(
        (voice / "manifest.json").read_text(), object_pairs_hook=list
    )
    manifest = dict(manifest_fields)
    digest_fields = manifest.pop("sha256")
    voice_files = {
        path.relative_to(package).as_posix()
        for path in voice.rglob("*")
        if path.is_file()
    }
    if (
        receipt["sourceCommit"] != commit
        or len(manifest_fields) != 6
        or type(manifest["schemaVersion"]) is not int
        or len(digest_fields) != len(expected)
        or dict(digest_fields) != expected
        or voice_files
        != expected.keys() - {"bin/codex"} | {f"{VOICE_DIR}/manifest.json"}
        or manifest
        != {
            "schemaVersion": 1,
            "buildCommit": commit,
            "appTarget": LINUX_MUSL,
            "voiceTarget": GNU_VOICE_TARGET,
            "appVersion": version,
        }
    ):
        raise SystemExit("Voice package does not match the exact candidate and runtime")
    binaries = {
        voice / name: inspect(voice / name, GNU_VOICE_TARGET)
        for name in libraries
        if name != "runtime.json"
    }
    imports = SYSTEM_IMPORTS | {metadata.identity for metadata in binaries.values()}
    for path, metadata in binaries.items():
        if not set(metadata.imports) <= imports:
            raise SystemExit(f"Missing packaged library dependency for {path.name}")
        finalize_copy(path, metadata, {})
    return commit, [
        VOICE_HELPER,
        *(path.relative_to(package).as_posix() for path in binaries),
    ]


def smoke_voice_runtime(executable, commit):
    environment = {
        "GST_PLUGIN_PATH": "",
        "GST_PLUGIN_PATH_1_0": "",
        "GST_PLUGIN_SYSTEM_PATH": "",
        "GST_PLUGIN_SYSTEM_PATH_1_0": "",
        "GST_REGISTRY": "/dev/null",
        "GST_REGISTRY_UPDATE": "no",
        "GST_REGISTRY_FORK": "no",
    }
    with (
        subprocess.Popen(
            [executable], stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=environment
        ) as process,
        selectors.DefaultSelector() as ready,
    ):
        ready.register(process.stdout, selectors.EVENT_READ)
        os.set_blocking(process.stdout.fileno(), False)
        try:
            for message, expected in (
                ({"type": "hello", "protocol": 1, "buildCommit": commit}, "ready"),
                ({"type": "initializeRuntime"}, "runtimeReady"),
                ({"type": "close"}, "closed"),
            ):
                payload = json.dumps(message).encode()
                process.stdin.write(struct.pack(">I", len(payload)) + payload)
                process.stdin.flush()
                if not ready.select(timeout=15):
                    raise SystemExit("Voice helper did not reply")
                # Each short reply is one atomic pipe write; reject partial frames.
                header = process.stdout.read1(4)
                if len(header) != 4:
                    raise SystemExit("Voice helper sent an invalid frame header")
                (length,) = struct.unpack(">I", header)
                if not 0 < length <= 128 * 1024 or json.loads(
                    process.stdout.read1(length)
                ) != {"type": expected}:
                    raise SystemExit(f"Voice helper did not report {expected}")
            if process.wait(timeout=10) != 0:
                raise SystemExit("Voice helper did not close cleanly")
        finally:
            if process.poll() is None:
                process.kill()
    print("voice=runtime-ready (no audio devices opened)")


def main():
    parser = argparse.ArgumentParser(description="Verify the six ASM release archives.")
    parser.add_argument("dist", type=Path)
    parser.add_argument("target", choices=RELEASE_TARGETS)
    parser.add_argument("--inspect-only", action="store_true")
    args = parser.parse_args()
    archives = {
        prefix: args.dist / f"{prefix}-{args.target}.tar.gz"
        for prefix in (*PACKAGE_PREFIXES.values(), *SINGLE_BINARIES)
    }
    if {path.name for path in args.dist.glob("*.tar.gz")} != {
        path.name for path in archives.values()
    }:
        raise SystemExit(f"Expected exactly six {args.target} archives in {args.dist}")
    version = tomllib.loads((repo_root / "codex-rs/Cargo.toml").read_text())[
        "workspace"
    ]["package"]["version"]
    executable_hashes = {}
    for variant, prefix in PACKAGE_PREFIXES.items():
        for executable, digest in smoke_package(
            archives[prefix], args.target, variant, version, args.inspect_only
        ).items():
            if executable_hashes.setdefault(executable, digest) != digest:
                raise SystemExit(f"{executable} differs between the two packages")
    for prefix, (binary, member) in SINGLE_BINARIES.items():
        smoke_single(
            archives[prefix],
            member,
            binary,
            executable_hashes[f"bin/{binary}"],
            args.target,
            version,
            args.inspect_only,
        )


def smoke_package(archive_path, release_target, variant, version, inspect_only):
    target = release_target.removesuffix("-v3")
    spec = TARGET_SPECS[target]
    has_voice = spec.is_linux and variant == "codex"
    required_dirs = {"bin", "codex-resources", "codex-path"}
    executables = {
        f"bin/{variant}",
        "bin/codex-code-mode-host",
        "bin/codex-exec-server",
        "codex-path/rg",
    }
    if spec.is_linux:
        executables.add("codex-resources/bwrap")
    required_files = executables | {"codex-package.json"}
    if has_voice:
        required_dirs.update(
            f"{VOICE_DIR}{suffix}"
            for suffix in ("", "/bin", "/lib", "/lib/gstreamer-1.0", "/licenses")
        )
        executables.add(VOICE_HELPER)
        required_files.update(
            {
                VOICE_HELPER,
                *(
                    f"{VOICE_DIR}/{name}"
                    for name in VOICE_NOTICES | {"manifest.json", "runtime.json"}
                ),
            }
        )
    with tarfile.open(archive_path, "r:gz") as archive:
        members = archive.getmembers()
        if has_voice:
            required_files.update(
                member.name
                for member in members
                if re.fullmatch(
                    rf"{VOICE_DIR}/lib/(?:gstreamer-1\.0/)?[A-Za-z0-9_+.-]+\.so(?:\.[0-9]+)*",
                    member.name,
                )
            )
        if (
            {member.name for member in members} != required_dirs | required_files
            or len(members) != len(required_dirs | required_files)
            or any(
                not member.isdir()
                if member.name in required_dirs
                else (
                    not member.isfile()
                    or member.size == 0
                    or (member.name in executables and not member.mode & 0o111)
                )
                for member in members
            )
            or any(
                (member.name == "codex-package.json" and member.size > 4096)
                or (
                    member.name
                    in {f"{VOICE_DIR}/manifest.json", f"{VOICE_DIR}/runtime.json"}
                    and member.size > 1024 * 1024
                )
                for member in members
            )
        ):
            raise SystemExit(f"Invalid full package archive: {archive_path}")
        with tempfile.TemporaryDirectory() as temporary_dir:
            package = Path(temporary_dir)
            # Only exact regular files and directories above can reach extraction.
            for member in members:
                path = package / member.name
                if member.isdir():
                    path.mkdir(parents=True, exist_ok=True)
                else:
                    path.parent.mkdir(parents=True, exist_ok=True)
                    with (
                        archive.extractfile(member) as source,
                        path.open("wb") as output,
                    ):
                        shutil.copyfileobj(source, output)
                    os.chmod(path, member.mode & 0o777)
            validate_package_dir(package, PACKAGE_VARIANTS[variant], spec)
            metadata_fields = json.loads(
                (package / "codex-package.json").read_text(), object_pairs_hook=list
            )
            expected_metadata = {
                "layoutVersion": 1,
                "version": version,
                "target": target,
                "variant": variant,
                "entrypoint": f"bin/{variant}",
                "execServer": "bin/codex-exec-server",
                "resourcesDir": "codex-resources",
                "pathDir": "codex-path",
            }
            if (
                len(metadata_fields) != len(expected_metadata)
                or dict(metadata_fields) != expected_metadata
                or type(dict(metadata_fields)["layoutVersion"]) is not int
            ):
                raise SystemExit(
                    "Package metadata does not match the candidate contract"
                )
            voice_commit, voice_binaries = None, []
            if has_voice:
                voice_commit, voice_binaries = verify_voice_package(package, version)
            if not inspect_only:
                smoke_resources(
                    package, executables, spec.is_linux, voice_binaries, voice_commit
                )
            executable_hashes = {}
            for name in sorted(executables - {VOICE_HELPER}):
                with (package / name).open("rb") as source:
                    executable_hashes[name] = hashlib.file_digest(
                        source, "sha256"
                    ).hexdigest()
                if not inspect_only and name.startswith("bin/"):
                    smoke_executable(
                        package / name, Path(name).name, release_target, version
                    )
            if not inspect_only and variant == "codex-app-server":
                smoke_headless_stdio(package)
            print(
                f"archive={archive_path} bytes={archive_path.stat().st_size} version={version} package=complete"
            )
            return executable_hashes


def smoke_single(archive_path, member, binary, digest, target, version, inspect_only):
    with tempfile.TemporaryDirectory() as temporary_dir:
        path = Path(temporary_dir) / member
        with tarfile.open(archive_path, "r:gz") as archive:
            entry = archive.next()
            if (
                entry is None
                or entry.name != member
                or not entry.isfile()
                or entry.mode != 0o755
                or entry.size == 0
            ):
                raise SystemExit(f"Invalid single-binary archive: {archive_path}")
            with archive.extractfile(entry) as source:
                if inspect_only:
                    actual = hashlib.file_digest(source, "sha256").hexdigest()
                else:
                    path.parent.mkdir(parents=True, exist_ok=True)
                    with path.open("wb") as output:
                        shutil.copyfileobj(source, output)
                    with path.open("rb") as extracted:
                        actual = hashlib.file_digest(extracted, "sha256").hexdigest()
            if archive.next() is not None:
                raise SystemExit(
                    f"Extra member in single-binary archive: {archive_path}"
                )
        if actual != digest:
            raise SystemExit(f"{archive_path} does not match {binary} in its package")
        if not inspect_only:
            path.chmod(0o755)
            smoke_executable(path, binary, target, version)
        print(
            f"archive={archive_path} bytes={archive_path.stat().st_size} binary_bytes={entry.size} matches_package=yes"
        )


def smoke_executable(executable, binary, target, version):
    expected_name = binary
    if binary == "codex":
        expected_name = {
            LINUX_MUSL: "asm (PGO)",
            f"{LINUX_MUSL}-v3": "asm (x86-64-v3, PGO)",
        }.get(target, "asm")
    if binary != "codex-code-mode-host":
        reported_version = subprocess.check_output(
            [executable, "--version"], text=True, timeout=30
        ).strip()
        if reported_version != f"{expected_name} {version}":
            raise SystemExit(
                f"Wrong version for {binary}: {reported_version}; expected {expected_name} {version}"
            )
    output = subprocess.check_output([executable, "--help"], text=True, timeout=30)
    if not any(line.startswith("Usage:") for line in output.splitlines()):
        raise SystemExit(f"{binary} help lacks Usage")
    print(f"binary={binary} bytes={executable.stat().st_size} help=ok")


def smoke_headless_stdio(package):
    with tempfile.TemporaryDirectory() as temporary_dir:
        workspace = Path(temporary_dir).resolve()
        home, temp = workspace / "home", workspace / "tmp"
        home.mkdir()
        temp.mkdir()
        environment = {
            "HOME": str(home),
            "CODEX_HOME": str(home),
            "TMPDIR": str(temp),
            "PATH": "/usr/bin:/bin",
        }
        with (
            ThreadPoolExecutor(max_workers=1) as reader,
            subprocess.Popen(
                [package / "bin/codex-app-server", "-c", "analytics.enabled=false"],
                cwd=workspace,
                env=environment,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                text=True,
            ) as process,
        ):

            def send(message):
                process.stdin.write(json.dumps(message) + "\n")
                process.stdin.flush()

            def read_result(request_id):
                deadline = time.monotonic() + 30
                while True:
                    line = reader.submit(process.stdout.readline).result(
                        timeout=max(0, deadline - time.monotonic())
                    )
                    if not line:
                        raise SystemExit(
                            "Headless app-server closed its JSON-RPC stream"
                        )
                    response = json.loads(line)
                    if response.get("id") == request_id:
                        if "result" not in response:
                            raise SystemExit(
                                f"Headless app-server RPC failed: {response}"
                            )
                        return response["result"]

            try:
                send(
                    {
                        "id": 1,
                        "method": "initialize",
                        "params": {
                            "clientInfo": {"name": "asm-package-smoke", "version": "1"},
                        },
                    }
                )
                if read_result(1)["codexHome"] != str(home):
                    raise SystemExit(
                        "Headless app-server did not use the isolated CODEX_HOME"
                    )
                send({"method": "initialized"})
                # This known read-only command also runs in build containers without mount namespaces.
                send(
                    {
                        "id": 2,
                        "method": "command/exec",
                        "params": {
                            "command": [
                                "/bin/sh",
                                "-c",
                                "command -v rg && rg --version",
                            ],
                            "sandboxPolicy": {"type": "externalSandbox"},
                            "timeoutMs": 15000,
                        },
                    }
                )
                result = read_result(2)
                lines = result["stdout"].splitlines()
                if (
                    result["exitCode"] != 0
                    or len(lines) < 2
                    or Path(lines[0]).resolve() != (package / "codex-path/rg").resolve()
                    or not lines[1].startswith("ripgrep ")
                ):
                    raise SystemExit(
                        f"Headless app-server did not run its bundled ripgrep: {result}"
                    )
                process.stdin.close()
                if process.wait(timeout=30) != 0:
                    raise SystemExit("Headless app-server did not shut down cleanly")
            finally:
                if process.poll() is None:
                    process.kill()
    print("headless=stdio-initialized shell=bundled-ripgrep")


def smoke_resources(package, executables, is_linux, voice_binaries, voice_commit):
    if is_linux:
        for name in sorted(executables | set(voice_binaries)):
            executable = package / name
            headers = subprocess.check_output(
                [
                    "readelf",
                    "--file-header",
                    "--program-headers",
                    "--wide",
                    executable,
                ],
                text=True,
            )
            if not all(
                value in headers for value in ("ELF64", "Advanced Micro Devices X86-64")
            ):
                raise SystemExit(f"{name} is not an expected x86_64 executable")
            versions = subprocess.check_output(
                ["readelf", "--version-info", "--wide", executable], text=True
            )
            glibc_versions = set(re.findall(r"Name: (GLIBC_\S+)", versions))
            dependencies = subprocess.check_output(
                ["readelf", "--dynamic", "--wide", executable], text=True
            )
            libraries = re.findall(r"\(NEEDED\).*?\[(.*?)\]", dependencies)
            if name not in voice_binaries:
                if re.search(r"\bINTERP\b", headers) or libraries or glibc_versions:
                    raise SystemExit(f"{name} is not static")
            elif any(
                not re.fullmatch(r"GLIBC_[0-9]+(?:\.[0-9]+)+", value)
                or tuple(int(part) for part in value[6:].split(".")) > (2, 35)
                for value in glibc_versions
            ):
                raise SystemExit(
                    f"{name} exceeds the voice glibc 2.35 baseline: {sorted(glibc_versions)}"
                )
            elif not glibc_versions or (
                name == VOICE_HELPER and "/lib64/ld-linux-x86-64.so.2" not in headers
            ):
                raise SystemExit(f"{name} is not an expected GNU voice binary")
            print(f"{name} glibc_versions={sorted(glibc_versions)} needed={libraries}")
        if voice_binaries:
            smoke_voice_runtime(package / VOICE_HELPER, voice_commit)
    else:
        for name in sorted(executables):
            architectures = subprocess.check_output(
                ["lipo", "-archs", package / name], text=True, timeout=30
            ).split()
            if "arm64" not in architectures:
                raise SystemExit(f"{name} lacks native arm64 code")
    subprocess.run([package / "codex-path/rg", "--version"], check=True, timeout=30)
    if is_linux:
        output = subprocess.check_output(
            [package / "codex-resources/bwrap", "--help"], text=True, timeout=30
        )
        if not all(option in output for option in ("--argv0", "--perms", "--as-pid-1")):
            raise SystemExit("Bundled Bubblewrap lacks required sandbox options")


if __name__ == "__main__":
    main()
