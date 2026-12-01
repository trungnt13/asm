"""Publish checked platforms without replacing assets; promote complete releases."""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

from asm_release_archives import LINUX_MUSL, LINUX_MUSL_V3, MACOS_ARM64, archive_names

RELEASE_TARGETS = (MACOS_ARM64, LINUX_MUSL)
V3_TARGET = LINUX_MUSL_V3
ROOT = Path(os.environ.get("GITHUB_WORKSPACE", Path(__file__).resolve().parents[2]))


def api(repository, endpoint, *, payload=None, optional=False):
    command = ["gh", "api", f"repos/{repository}/{endpoint}"]
    if payload is not None:
        method = "PATCH" if endpoint.startswith("releases/") else "POST"
        command += ["--method", method, "--input", "-"]
    result = subprocess.run(
        command,
        input=json.dumps(payload) if payload is not None else None,
        text=True,
        capture_output=True,
        check=False,
    )
    if result.returncode:
        if optional and "(HTTP 404)" in result.stderr:
            return None
        raise ValueError(f"GitHub API {endpoint}: {result.stderr.strip()}")
    return json.loads(result.stdout)


def release_for_tag(repository, tag):
    release = api(repository, f"releases/tags/{tag}", optional=True)
    if release is not None:
        return release
    # The by-tag endpoint omits drafts; authenticated release listings include them.
    matches = []
    page = 1
    while True:
        releases = api(repository, f"releases?per_page=100&page={page}")
        matches.extend(release for release in releases if release["tag_name"] == tag)
        if len(matches) > 1:
            raise ValueError(f"multiple releases use tag {tag}")
        if len(releases) < 100:
            return matches[0] if matches else None
        page += 1


def verify_tag(repository, tag, sha, *, create=False):
    reference = api(repository, f"git/ref/tags/{tag}", optional=True)
    if reference is None:
        if not create:
            raise ValueError(f"missing tag {tag}")
        reference = api(
            repository, "git/refs", payload={"ref": f"refs/tags/{tag}", "sha": sha}
        )
    target = reference["object"]
    seen = set()
    while target["type"] == "tag":
        if target["sha"] in seen:
            raise ValueError("cyclic annotated tag")
        seen.add(target["sha"])
        target = api(repository, f"git/tags/{target['sha']}")["object"]
    if target["type"] != "commit" or target["sha"] != sha:
        raise ValueError(f"{tag} does not resolve to candidate {sha}; never moving it")


def platform_names(target):
    return (*archive_names(target), f"SHA256SUMS-{target}")


V3_ASSETS = frozenset(platform_names(V3_TARGET))


def asset_metadata(release, *, complete):
    base_assets = {"install.sh"}
    for target in RELEASE_TARGETS:
        base_assets.update(platform_names(target))
    assets = release.get("assets", [])
    by_name = {asset["name"]: asset for asset in assets}
    names = set(by_name)
    if len(by_name) != len(assets) or not names <= base_assets | V3_ASSETS:
        raise ValueError("release has duplicate or unexpected assets")
    base = names - V3_ASSETS
    if (complete or names & V3_ASSETS) and base != base_assets:
        raise ValueError("release does not contain the complete base assets")
    for target in (*RELEASE_TARGETS, V3_TARGET):
        manifest = f"SHA256SUMS-{target}"
        if manifest in names and any(
            by_name.get(name, {}).get("state") != "uploaded"
            for name in (*platform_names(target), "install.sh")
        ):
            raise ValueError(f"{manifest} advertised before all payloads were uploaded")
    return by_name


def file_digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def verify_asset(path, asset):
    if asset.get("state") != "uploaded":
        raise ValueError(
            f"asset {path.name} has not finished uploading; never replacing it"
        )
    digest = asset.get("digest", "")
    if not isinstance(digest, str) or not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        raise ValueError(f"missing GitHub SHA-256 digest for {path.name}")
    actual = file_digest(path)
    if path.stat().st_size != asset["size"] or digest != f"sha256:{actual}":
        raise ValueError(f"GitHub size or SHA-256 mismatch for {path.name}")


def write_target_manifest(directory, target, installer):
    (directory / "install.sh").write_bytes(installer)
    manifest = f"SHA256SUMS-{target}"
    (directory / manifest).write_text(
        "".join(
            f"{file_digest(directory / name)}  {name}\n"
            for name in (*archive_names(target), "install.sh")
        ),
        encoding="utf-8",
    )
    return manifest


def verify_files(directory, installer, target):
    if (directory / "install.sh").read_bytes() != installer:
        raise ValueError("installer differs from the candidate commit")
    names = (*archive_names(target), "install.sh")
    manifest = f"SHA256SUMS-{target}"
    checksums = {}
    for line in (directory / manifest).read_text(encoding="utf-8").splitlines():
        match = re.fullmatch(r"([0-9a-f]{64})  ([A-Za-z0-9_.-]+)", line)
        if not match or match.group(2) in checksums:
            raise ValueError(f"invalid or duplicate {manifest} entry")
        checksums[match.group(2)] = match.group(1)
    if checksums != {name: file_digest(directory / name) for name in names}:
        raise ValueError(f"{manifest} does not match its exact payloads")
    inspect_archives(directory, target)


def inspect_archives(directory, target):
    subprocess.run(
        [
            sys.executable,
            ROOT / ".github/scripts/smoke-codex-archive.py",
            directory,
            target,
            "--inspect-only",
        ],
        cwd=ROOT / "codex-rs",
        check=True,
    )


def smoke_archives(directory, target, tag):
    subprocess.run(
        [
            sys.executable,
            ROOT / ".github/scripts/smoke-codex-archive.py",
            directory,
            target,
        ],
        cwd=ROOT / "codex-rs",
        check=True,
    )
    if target in (LINUX_MUSL, V3_TARGET):
        subprocess.run(
            [
                "bash",
                ROOT / ".github/scripts/smoke-ubuntu-archive.sh",
                directory,
                target,
                tag.removeprefix("v"),
            ],
            cwd=ROOT / "codex-rs",
            check=True,
        )


def verify_remote(
    repository,
    tag,
    sha,
    release,
    installer,
    *,
    published,
    target=None,
    require_latest=True,
):
    verify_tag(repository, tag, sha)
    if release.get("tag_name") != tag or release.get("prerelease") is not False:
        raise ValueError("release tag or normal-release flag is incorrect")
    if published:
        if release.get("draft") is not False:
            raise ValueError("release is still a draft")
        if require_latest and api(repository, "releases/latest")["id"] != release["id"]:
            raise ValueError("release is not Latest")
    assets = asset_metadata(release, complete=target is None)
    if target is not None:
        targets = (target,)
    elif f"SHA256SUMS-{V3_TARGET}" in assets:
        targets = (*RELEASE_TARGETS, V3_TARGET)
    else:
        targets = RELEASE_TARGETS
    for target in targets:
        with tempfile.TemporaryDirectory(prefix="asm-release-verify-") as temporary_dir:
            directory = Path(temporary_dir)
            download_verified_assets(
                repository, assets, directory, ("install.sh", *platform_names(target))
            )
            verify_files(directory, installer, target)


def download_verified_assets(repository, assets, directory, names):
    for name in names:
        asset = assets[name]
        with (directory / name).open("wb") as output:
            subprocess.run(
                [
                    "gh",
                    "api",
                    f"repos/{repository}/releases/assets/{asset['id']}",
                    "-H",
                    "Accept: application/octet-stream",
                ],
                stdout=output,
                check=True,
            )
        verify_asset(directory / name, asset)


def upload_missing(repository, tag, release, directory, names):
    assets = asset_metadata(release, complete=False)
    for name in names:
        if name in assets:
            verify_asset(directory / name, assets[name])
    for name in names:
        if name not in assets:
            subprocess.run(
                [
                    "gh",
                    "release",
                    "upload",
                    tag,
                    str(directory / name),
                    "-R",
                    repository,
                ],
                check=True,
            )
    return api(repository, f"releases/{release['id']}")


def initialize(repository, tag, sha, release, installer):
    verify_tag(repository, tag, sha, create=True)
    if release is None:
        release = api(
            repository,
            "releases",
            payload={
                "tag_name": tag,
                "target_commitish": sha,
                "name": f"ASM {tag}",
                "body": (
                    "ASM is a personal fork of OpenAI Codex. Use the full CLI package for "
                    "install.sh, the app-server package for headless use, or matching "
                    "individual executable archives. Platform checksum assets mark "
                    "packages ready for installation; Latest requires both platforms. "
                    "Use install.sh for external updates. macOS ARM64 is unsigned and "
                    "unnotarized. The Linux x86_64 CLI is static musl. Voice requires "
                    "glibc 2.35+ and host audio support; it is unavailable on plain Alpine. "
                    "Use a system shell.\n\n"
                    f"Source commit: {sha}"
                ),
                "generate_release_notes": True,
                "draft": True,
                "prerelease": False,
                "make_latest": "false",
            },
        )
    if release.get("tag_name") != tag or release.get("prerelease") is not False:
        raise ValueError("existing release has incompatible metadata")
    with tempfile.TemporaryDirectory(prefix="asm-installer-") as temporary_dir:
        directory = Path(temporary_dir)
        (directory / "install.sh").write_bytes(installer)
        return upload_missing(repository, tag, release, directory, ("install.sh",))


def publish_target(repository, tag, sha, release, installer, target):
    if release is None:
        raise ValueError("initialize the candidate before platform publication")
    verify_tag(repository, tag, sha)
    if release.get("tag_name") != tag or release.get("prerelease") is not False:
        raise ValueError("existing release has incompatible metadata")
    manifest = f"SHA256SUMS-{target}"
    assets = asset_metadata(release, complete=False)
    if manifest not in assets:
        directory = ROOT / "dist"
        manifest = write_target_manifest(directory, target, installer)
        names = archive_names(target)
        verify_files(directory, installer, target)
        release = upload_missing(repository, tag, release, directory, names)
        # Download and smoke the uploaded bytes before appending the readiness marker.
        with tempfile.TemporaryDirectory(prefix="asm-uploaded-") as temporary_dir:
            downloaded = Path(temporary_dir)
            assets = asset_metadata(release, complete=False)
            download_verified_assets(
                repository, assets, downloaded, (*names, "install.sh")
            )
            for name in (*names, "install.sh"):
                verify_asset(directory / name, assets[name])
            smoke_archives(downloaded, target, tag)
        release = upload_missing(repository, tag, release, directory, (manifest,))
    verify_remote(
        repository,
        tag,
        sha,
        release,
        installer,
        published=None,
        target=target,
        require_latest=False,
    )
    verified_assets = asset_metadata(release, complete=False)
    if release.get("draft"):
        api(
            repository,
            f"releases/{release['id']}",
            payload={
                "tag_name": tag,
                "draft": False,
                "prerelease": False,
                "make_latest": "false",
            },
        )
    release = api(repository, f"releases/{release['id']}")
    verify_tag(repository, tag, sha)
    if release.get("tag_name") != tag:
        raise ValueError("release tag changed during platform publication")
    current_assets = asset_metadata(release, complete=False)
    if release.get("draft") is not False or release.get("prerelease") is not False:
        raise ValueError("platform release was not published as a normal release")
    for name in (*platform_names(target), "install.sh"):
        if any(
            current_assets.get(name, {}).get(field) != verified_assets[name].get(field)
            for field in ("id", "name", "size", "digest", "state")
        ):
            raise ValueError(f"verified asset {name} changed during publication")
    print(f"Published verified {target} for {tag}; existing assets preserved")


def publish_v3(repository, tag, sha, release, installer, archive, base_run_id):
    if (
        release is None
        or release.get("draft") is not False
        or release.get("prerelease") is not False
    ):
        raise ValueError("Linux v3 supplements a completed normal release")
    assets = asset_metadata(release, complete=True)
    names = archive_names(V3_TARGET)
    if archive.name != names[0]:
        raise ValueError(f"expected archive named {names[0]}")
    if (
        subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=ROOT, text=True
        ).strip()
        != sha
    ):
        raise ValueError(
            "check out the exact release commit before publishing Linux v3"
        )
    if subprocess.check_output(
        ["git", "status", "--porcelain", "--untracked-files=no"], cwd=ROOT
    ):
        raise ValueError(
            "tracked checkout changes must not affect release verification"
        )
    subprocess.run(
        [
            sys.executable,
            ROOT / ".github/scripts/prepare-fork-release.py",
            "verify-base",
            base_run_id,
            tag,
            sha,
        ],
        cwd=ROOT,
        check=True,
    )

    manifest = f"SHA256SUMS-{V3_TARGET}"
    if manifest not in assets and release.get("immutable"):
        raise ValueError("cannot append Linux v3 assets to an immutable GitHub release")
    for name in V3_ASSETS & assets.keys():
        if assets[name].get("state") != "uploaded":
            raise ValueError(
                f"asset {name} has not finished uploading; never replacing it"
            )

    with tempfile.TemporaryDirectory(prefix="asm-publish-v3-") as temporary_dir:
        directory = Path(temporary_dir)
        for name in names:
            source = archive.parent / name
            staged = directory / name
            shutil.copyfile(source, staged)
            receipt = source.with_name(f"{name}.provenance").read_bytes()
            if receipt != f"{sha}\n{file_digest(staged)}\n".encode():
                raise ValueError(
                    f"Linux v3 provenance does not match the candidate: {name}"
                )
        if manifest in assets:
            for name in names:
                verify_asset(directory / name, assets[name])
            verify_remote(
                repository,
                tag,
                sha,
                release,
                installer,
                published=True,
                target=V3_TARGET,
                require_latest=False,
            )
            print(
                f"Already published and verified Linux v3 for {tag}; no release edits"
            )
            return
        verify_remote(
            repository,
            tag,
            sha,
            release,
            installer,
            published=True,
            require_latest=False,
        )
        write_target_manifest(directory, V3_TARGET, installer)
        verify_files(directory, installer, V3_TARGET)
        smoke_archives(directory, V3_TARGET, tag)
        release = upload_missing(repository, tag, release, directory, names)
        assets = asset_metadata(release, complete=True)
        downloaded = directory / "uploaded"
        downloaded.mkdir()
        download_verified_assets(repository, assets, downloaded, (*names, "install.sh"))
        for name in (*names, "install.sh"):
            verify_asset(directory / name, assets[name])
        smoke_archives(downloaded, V3_TARGET, tag)
        release = upload_missing(repository, tag, release, directory, (manifest,))
        current = asset_metadata(release, complete=True)
        verify_asset(directory / manifest, current[manifest])
        for name in (*names, "install.sh"):
            verify_asset(downloaded / name, current[name])
    verify_tag(repository, tag, sha)
    print(f"Published verified Linux v3 for {tag}; base release assets preserved")


def finalize(repository, tag, sha, release, installer):
    if release is None or release.get("draft") is not False:
        raise ValueError("platform publication must complete before finalization")
    verified = asset_metadata(release, complete=True)
    verify_remote(
        repository, tag, sha, release, installer, published=True, require_latest=False
    )
    release = api(
        repository,
        f"releases/{release['id']}",
        payload={"tag_name": tag, "make_latest": "true"},
    )
    promoted = asset_metadata(release, complete=True)
    identity_fields = ("id", "name", "size", "digest", "state")
    if (
        release.get("tag_name") != tag
        or release.get("draft") is not False
        or release.get("prerelease") is not False
        or api(repository, "releases/latest")["id"] != release["id"]
        or promoted.keys() != verified.keys()
        or any(
            promoted[name][field] != verified[name][field]
            for name in verified
            for field in identity_fields
        )
    ):
        raise ValueError("verified release or assets changed during Latest promotion")
    verify_tag(repository, tag, sha)
    print(f"Promoted complete verified release {tag} to Latest at {sha}")


def restore_target(repository, tag, sha, release, target):
    if release is None:
        return False, False, False
    verify_tag(repository, tag, sha)
    if release.get("tag_name") != tag or release.get("prerelease") is not False:
        raise ValueError("existing release has incompatible metadata")
    assets = asset_metadata(release, complete=False)
    if f"SHA256SUMS-{target}" in assets:
        return True, False, False
    archives = archive_names(target)
    present = set(archives) & assets.keys()
    if not present:
        return False, False, False
    if len(present) != len(archives):
        return False, False, True
    directory = ROOT / "dist"
    directory.mkdir(exist_ok=True)
    download_verified_assets(repository, assets, directory, archives)
    return False, True, False


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "command",
        choices=(
            "initialize",
            "restore-target",
            "publish-target",
            "publish-v3",
            "finalize",
            "verify",
        ),
    )
    parser.add_argument(
        "--archive",
        type=Path,
        help="Archive for publish-v3 (with neighboring .provenance)",
    )
    parser.add_argument(
        "--base-run-id",
        help="Successful release workflow run for the exact tag and commit",
    )
    arguments = parser.parse_args()
    if arguments.command == "publish-v3":
        if arguments.archive is None or not re.fullmatch(
            r"[1-9][0-9]*", arguments.base_run_id or ""
        ):
            parser.error("publish-v3 requires --archive and a positive --base-run-id")
    elif arguments.archive is not None or arguments.base_run_id is not None:
        parser.error("--archive and --base-run-id are only for publish-v3")
    if not os.environ.get("GH_TOKEN"):
        raise ValueError("GH_TOKEN is required")
    repository = os.environ["GITHUB_REPOSITORY"]
    tag = os.environ["RELEASE_TAG"]
    sha = os.environ["RELEASE_SHA"]
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repository):
        raise ValueError("invalid GITHUB_REPOSITORY")
    if not re.fullmatch(
        r"v[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.-]+)?"
        r"(?:\+[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*)?",
        tag,
    ):
        raise ValueError("invalid RELEASE_TAG")
    if not re.fullmatch(r"[0-9a-f]{40}", sha):
        raise ValueError("RELEASE_SHA must be a full commit SHA")
    if arguments.command in {"restore-target", "publish-target"}:
        target = os.environ["TARGET"]
        if target not in RELEASE_TARGETS:
            raise ValueError("unsupported publication target")
    if not subprocess.check_output(
        [
            "git",
            "ls-tree",
            "--name-only",
            sha,
            ".github/scripts/package-asm-release.py",
        ],
        cwd=ROOT,
    ):
        raise ValueError("Release source predates the ASM archive layout")
    candidate_cargo = subprocess.check_output(
        ["git", "show", f"{sha}:codex-rs/Cargo.toml"], cwd=ROOT, text=True
    )
    version = tomllib.loads(candidate_cargo)["workspace"]["package"]["version"]
    if tag != f"v{version}":
        raise ValueError(f"candidate Cargo version {version} disagrees with {tag}")
    installer = subprocess.check_output(
        ["git", "show", f"{sha}:scripts/install/install.sh"], cwd=ROOT
    )
    release = release_for_tag(repository, tag)
    if arguments.command == "publish-v3":
        publish_v3(
            repository,
            tag,
            sha,
            release,
            installer,
            arguments.archive,
            arguments.base_run_id,
        )
        return
    if arguments.command == "initialize":
        initialize(repository, tag, sha, release, installer)
        return
    if arguments.command in {"restore-target", "publish-target"}:
        if arguments.command == "restore-target":
            uploaded, recovered, partial = restore_target(
                repository, tag, sha, release, target
            )
            with open(os.environ["GITHUB_OUTPUT"], "a") as stream:
                print(f"uploaded={str(uploaded).lower()}", file=stream)
                print(f"recovered={str(recovered).lower()}", file=stream)
                print(f"partial={str(partial).lower()}", file=stream)
        else:
            publish_target(repository, tag, sha, release, installer, target)
        return
    if arguments.command == "finalize":
        finalize(repository, tag, sha, release, installer)
        return
    if arguments.command == "verify":
        if release is None:
            raise ValueError("release has not been published")
        verify_remote(repository, tag, sha, release, installer, published=True)
        print(f"Verified published Latest release {tag} at {sha}")
        return


if __name__ == "__main__":
    try:
        main()
    except (KeyError, OSError, ValueError, subprocess.CalledProcessError) as error:
        raise SystemExit(f"Fork release publication failed: {error}") from error
