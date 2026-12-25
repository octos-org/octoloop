#!/usr/bin/env python3
"""Release OctoLoop. The check command never pushes tags or uploads packages."""

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
REPO = "octos-org/octoloop"
TARGETS = ("aarch64-apple-darwin", "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu")
DIST = ROOT / "target" / "dist"
SUMS = "SHA256SUMS"
# These are the only example files embedded at build time. Keep the allowlist
# closed to site configurations, compiled outputs and extra policy programs.
POLICY_TEMPLATES = {
    f"examples/{kind}-policy/{file}"
    for kind in ("dispatch", "stall")
    for file in ("Cargo.toml.in", "Cargo.lock", "src/main.rs")
}


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def output(*cmd):
    return subprocess.check_output(cmd, text=True).strip()


def run(*cmd, **kw):
    subprocess.run(cmd, check=True, **kw)


def metadata():
    data = json.loads(output("cargo", "metadata", "--format-version=1", "--no-deps", "--locked"))
    (package,) = data["packages"]
    require(package["name"] == "octoloop", "Wrong Cargo package")
    return package["version"], Path(data["target_directory"])


def tag_for(version, requested):
    tag = "v" + version
    require(
        re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag) and tag == requested,
        f"The release tag must match Cargo.toml exactly ({tag})",
    )
    return tag


def checkout():
    require(
        not output("git", "status", "--porcelain", "--untracked-files=all"),
        "Use a clean checkout, including untracked files",
    )
    return output("git", "rev-parse", "--verify", "HEAD")


def remote(tag, sha, *, allow_missing=False):
    """Check both refs against the canonical repository. Never move an existing tag."""
    require(checkout() == sha, "Checkout changed")
    refs = output(
        "git",
        "ls-remote",
        f"https://github.com/{REPO}.git",
        "refs/heads/main",
        f"refs/tags/{tag}",
        f"refs/tags/{tag}^{{}}",
    )
    by_ref = {ref: oid for oid, ref in (line.split() for line in refs.splitlines())}
    require(by_ref.get("refs/heads/main") == sha, "Release must match current upstream main")
    key = f"refs/tags/{tag}"
    target = by_ref.get(key + "^{}", by_ref.get(key))
    require(
        target == sha or (allow_missing and target is None),
        "Missing tag or tag targets another commit",
    )
    return target is not None


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def check_crate(path, version, sha):
    prefix = f"octoloop-{version}/"
    with tarfile.open(path, "r:gz") as archive:
        names = set()
        for entry in archive:
            name = entry.name[len(prefix) :]
            require(
                entry.name.startswith(prefix)
                and entry.isfile()
                and name not in names
                and not set(name.split("/")) & {"", ".", ".."},
                "Invalid crate entry",
            )
            names.add(name)
            if name == ".cargo_vcs_info.json":
                info = json.load(archive.extractfile(entry))["git"]
                require(
                    info.get("sha1") == sha and not info.get("dirty"),
                    "Crate provenance does not match this commit",
                )
                continue
            if name == "Cargo.toml":
                continue  # Cargo normalizes the manifest and ships the original separately.
            source = "Cargo.toml" if name == "Cargo.toml.orig" else name
            require(
                re.fullmatch(r"src/.+\.rs|docs/(?:OCTOLOOP_|OLP_)[^/]+\.md", source)
                or source in POLICY_TEMPLATES
                or source
                in {
                    "Cargo.toml",
                    "Cargo.lock",
                    "LICENSE",
                    "README.md",
                    "build.rs",
                    "src/olp/dashboard.html",
                    "skills/octoloop/AGENTS.md",
                    "docs/OUTER_LOOP_PROTOCOL.md",
                },
                f"Unexpected crate file {name}",
            )
            expected = subprocess.check_output(["git", "show", f"{sha}:{source}"])
            require(archive.extractfile(entry).read() == expected, f"Changed crate source {source}")
        # Older crates had no policy templates. Once present they form a
        # single bundle, and every member must match its pinned source.
        if names & POLICY_TEMPLATES:
            require(POLICY_TEMPLATES <= names, "Incomplete policy templates")
        require(
            {
                ".cargo_vcs_info.json",
                "Cargo.toml",
                "Cargo.toml.orig",
                "Cargo.lock",
                "src/main.rs",
                "LICENSE",
                "skills/octoloop/AGENTS.md",
            }
            <= names,
            "Incomplete crate",
        )
        print(f"Verified {len(names)} files in {path.name} at {sha[:12]}", flush=True)


def check_package(version, sha):
    _, target = metadata()
    run("cargo", "package", "--locked")
    check_crate(target / "package" / f"octoloop-{version}.crate", version, sha)
    # Cargo verifies the extracted source tree. Check its provenance at runtime too.
    manifest = target / "package" / f"octoloop-{version}" / "Cargo.toml"
    report = output(
        "cargo",
        "run",
        "--quiet",
        "--locked",
        "--manifest-path",
        manifest,
        "--target-dir",
        target / "package-check",
        "--bin",
        "octoloop",
        "--",
        "--version",
    )
    require(report == f"octoloop {version} ({sha[:12]})", "Incorrect packaged --version")


def archive_name(tag, target):
    return f"octoloop-{tag}-{target}.tar.gz"


def check_process_probe(binary, directory):
    """Require the native CLI to identify its live parent with the platform's ps."""
    pid = str(os.getpid())
    env = {"HOME": directory, "TMPDIR": directory, "PATH": "/usr/bin:/bin", "LC_ALL": "C"}
    snapshot = subprocess.check_output(
        [
            binary,
            "olp-runtime-watch",
            "--once",
            "--agent",
            "release_test",
            "--agent-pid",
            pid,
            "--repo",
            directory,
            "--task",
            "smoke",
        ],
        cwd=directory,
        env=env,
        timeout=20,
    )
    if json.loads(snapshot)["agent"]["state"] != "alive":
        # Diagnose only this test process. Never print command lines or the environment.
        listing = subprocess.run(
            ["ps", "-o", "pid=,lstart=,state=", "-p", pid],
            env=env,
            check=False,
            capture_output=True,
            timeout=5,
        )
        sys.exit(
            f"Live process not recognized (ps exit {listing.returncode}, "
            f"stderr {len(listing.stderr)} bytes, row {listing.stdout[:128]!r})"
        )


def build(version, sha, target):
    host = output("rustc", "-vV").split("host: ")[1].splitlines()[0]
    require(host == target, f"Build and smoke-test {target} on a native runner")
    _, cargo_target = metadata()
    home = Path.home()
    paths = {
        ROOT,
        home,
        cargo_target,
        Path(os.environ.get("CARGO_HOME", home / ".cargo")).resolve(),
    }
    # rustc applies the last matching prefix. Encode flags to preserve spaces in paths.
    flags = [f"--remap-path-prefix={p}=/build" for p in sorted(paths, key=lambda p: len(str(p)))]
    env = dict(
        os.environ,
        CARGO_ENCODED_RUSTFLAGS="\x1f".join(flags),
        CARGO_PROFILE_RELEASE_STRIP="symbols",
    )
    run("cargo", "build", "--release", "--locked", "--bin", "octoloop", "--target", target, env=env)
    binary = cargo_target / target / "release/octoloop"
    raw = binary.read_bytes()
    require(all(os.fsencode(p) + b"/" not in raw for p in paths), "Build path in release binary")
    with tempfile.TemporaryDirectory() as directory:
        clean = {"HOME": directory, "PATH": directory, "TMPDIR": directory}

        def smoke(*args):
            return subprocess.check_output([binary, *args], cwd=directory, env=clean, text=True)

        report = smoke("--version").strip()
        require(report.startswith(f"octoloop {version} ({sha[:12]} "), "Wrong binary version")
        require("octoloop commands" in smoke("--help"), "Missing standalone CLI help")
        smoke("skill", "install", "--agents")
        require((Path(directory) / ".agents/skills/octoloop/SKILL.md").is_file(), "Missing skill")
        check_process_probe(binary, directory)
    DIST.mkdir(parents=True, exist_ok=True)
    path = DIST / archive_name("v" + version, target)
    with tarfile.open(path, "w:gz") as archive:
        for src in (binary, ROOT / "LICENSE"):
            info = tarfile.TarInfo(src.name)
            info.mode = 0o755 if src == binary else 0o644
            info.size = src.stat().st_size
            with src.open("rb") as stream:
                archive.addfile(info, stream)
    print(digest(path), path.name)


def checksums(folder, tag):
    """Verify the expected set without extracting or executing downloaded files."""
    lines = []
    for target in TARGETS:
        path = folder / archive_name(tag, target)
        require(path.is_file() and not path.is_symlink(), f"Missing regular file {path.name}")
        with tarfile.open(path, "r:gz") as archive:
            members = archive.getmembers()
            require(
                [m.name for m in members] == ["octoloop", "LICENSE"]
                and all(m.isfile() for m in members)
                and members[0].mode == 0o755,
                f"Invalid archive {path.name}",
            )
            header = archive.extractfile(members[0]).read(20)
            if target.endswith("-darwin"):
                require(header[:8] == bytes.fromhex("cffaedfe0c000001"), "Expected macOS ARM64")
            else:
                arch = 62 if target.startswith("x86_64") else 183
                require(
                    header[:6] == b"\x7fELF\x02\x01"
                    and int.from_bytes(header[18:20], "little") == arch,
                    f"Wrong Linux architecture in {path.name}",
                )
        lines.append(f"{digest(path)}  {path.name}\n")
    return "".join(lines)


def github_release(tag, sha):
    remote(tag, sha)
    files = [DIST / archive_name(tag, t) for t in TARGETS]
    manifest = DIST / SUMS
    manifest.write_text(checksums(DIST, tag))
    existing = subprocess.run(
        ["gh", "release", "view", tag, "--repo", REPO, "--json", "isDraft,body"],
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        check=False,
        text=True,
    )
    if existing.returncode == 0:
        record = json.loads(existing.stdout)
        require(not record["isDraft"] and sha in record["body"], "Inspect the existing release")
        verify_download(tag)
        return
    run(
        "gh",
        "release",
        "create",
        tag,
        "--repo",
        REPO,
        "--verify-tag",
        "--title",
        f"OctoLoop {tag}",
        "--notes",
        "Download the archive for your platform and verify its SHA-256 digest with "
        "`SHA256SUMS`. Extract `octoloop` into a directory on PATH and run `octoloop --version`.\n\n"
        f"Once indexed on [crates.io](https://crates.io/crates/octoloop/{tag[1:]}), "
        f"install from source with `cargo install octoloop --version {tag[1:]} --locked`.\n\n"
        f"Source commit `{sha}`.",
        *files,
        manifest,
    )
    verify_download(tag)


def verify_download(tag):
    with tempfile.TemporaryDirectory() as tmp:
        run(
            "gh",
            "release",
            "download",
            tag,
            "--repo",
            REPO,
            "--dir",
            tmp,
            "--pattern",
            "octoloop-*.tar.gz",
            "--pattern",
            SUMS,
        )
        require(
            (Path(tmp) / SUMS).read_text() == checksums(Path(tmp), tag),
            "GitHub release checksum mismatch",
        )
    print(f"Verified https://github.com/{REPO}/releases/tag/{tag}", flush=True)


def fetch(url):
    request = urllib.request.Request(url, headers={"User-Agent": f"OctoLoop release ({REPO})"})
    with urllib.request.urlopen(request, timeout=45) as response:
        return response.read()


def registered(version, sha):
    """A retry can only reuse a published version with exactly the same source."""
    try:
        info = json.loads(fetch(f"https://crates.io/api/v1/crates/octoloop/{version}"))["version"]
    except urllib.error.HTTPError as exc:
        if exc.code == 404:
            return False
        raise
    require(info["num"] == version and not info["yanked"], "Unavailable crate version")
    name = f"octoloop-{version}.crate"
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / name
        path.write_bytes(fetch(f"https://static.crates.io/crates/octoloop/{name}"))
        require(digest(path) == info["checksum"], "crates.io checksum mismatch")
        check_crate(path, version, sha)
    return True


def publish_crate(tag, sha):
    remote(tag, sha)
    verify_download(tag)
    version = tag[1:]
    if not registered(version, sha):
        remote(tag, sha)
        run("cargo", "publish", "--locked", "--registry", "crates-io")
        for delay in (1, 2, 4, 8, 16, 30):
            time.sleep(delay)
            if registered(version, sha):
                break
        else:
            sys.exit("Upload returned successfully but the version is not yet visible on crates.io")
    print(f"Verified https://crates.io/crates/octoloop/{version}")


def wait_for_release(tag, sha):
    # A tag push can take a moment to appear in Actions. Ignore PR workflows
    # and other tags on the same commit.
    for _ in range(30):
        runs = json.loads(
            output(
                "gh",
                "run",
                "list",
                "--repo",
                REPO,
                "--workflow",
                "release.yml",
                "--commit",
                sha,
                "--json",
                "databaseId,headBranch,event,headSha",
            )
        )
        for row in runs:
            if (
                row["headBranch"] == tag
                and row["headSha"] == sha
                and row["event"] in ("push", "workflow_dispatch")
            ):
                run(
                    "gh",
                    "run",
                    "watch",
                    str(row["databaseId"]),
                    "--repo",
                    REPO,
                    "--exit-status",
                    "--interval",
                    "15",
                )
                return
        time.sleep(4)
    sys.exit(f"No tag workflow found. Check Actions or dispatch release.yml at {tag}.")


def publish(tag, sha):
    require(output("git", "branch", "--show-current") == "main", "Run publish from main")
    url = output("git", "remote", "get-url", "--push", "origin").removesuffix(".git")
    require(
        url
        in {f"https://github.com/{REPO}", f"git@github.com:{REPO}", f"ssh://git@github.com/{REPO}"},
        "Unexpected push destination",
    )
    run("gh", "api", "user", "--silent", "--hostname", "github.com")
    tagged = remote(tag, sha, allow_missing=True)
    check_package(tag[1:], sha)
    registered(tag[1:], sha)  # Detect a conflicting version before creating a public tag.
    if not tagged:
        remote(tag, sha, allow_missing=True)
        run("git", "push", "--no-follow-tags", "origin", f"{sha}:refs/tags/{tag}")
    remote(tag, sha)
    wait_for_release(tag, sha)
    publish_crate(tag, sha)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    commands.add_parser("check", help="build and audit the distributable crate without uploading")
    commands.add_parser("build", help="build one native archive").add_argument(
        "target", choices=TARGETS
    )
    for action, description in [
        ("publish", "release clean main to GitHub and crates.io"),
        ("github", "CI only: publish the three verified archives"),
        ("crate", "CI only: publish with trusted publishing"),
    ]:
        commands.add_parser(action, help=description).add_argument("tag")
    args = parser.parse_args()
    os.chdir(ROOT)
    version, _ = metadata()
    sha = checkout()
    if args.action == "check":
        check_package(version, sha)
    elif args.action == "build":
        build(version, sha, args.target)
    else:
        tag = tag_for(version, args.tag)
        if args.action == "publish":
            publish(tag, sha)
        else:
            require(
                os.environ.get("GITHUB_REPOSITORY") == REPO
                and os.environ.get("GITHUB_REF") == f"refs/tags/{tag}"
                and os.environ.get("GITHUB_SHA") == sha
                and os.environ.get("GITHUB_EVENT_NAME") in {"push", "workflow_dispatch"},
                "Publish jobs require the matching GitHub tag and commit",
            )
            (github_release if args.action == "github" else publish_crate)(tag, sha)


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as exc:
        sys.exit(f"{exc.cmd[0]} failed (exit {exc.returncode})")
    except (OSError, ValueError, KeyError, tarfile.TarError) as exc:
        sys.exit(f"Release check failed: {exc}")
