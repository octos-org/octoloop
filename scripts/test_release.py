"""Offline release contract tests. No GitHub writes, registry credentials or external commands."""

import io
import json
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
from urllib.error import HTTPError

import release

SHA = "a" * 40
OTHER = "b" * 40
VERSION = "0.1.0"
TAG = "v" + VERSION


def write_tar(path, entries):
    with tarfile.open(path, "w:gz") as archive:
        for name, data in entries:
            info = tarfile.TarInfo(name)
            info.size = len(data)
            info.mode = 0o755
            archive.addfile(info, io.BytesIO(data))


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def test_tag_must_match_manifest(self):
        self.assertEqual(release.tag_for(VERSION, TAG), TAG)
        for bad in ["v0.1.1", "0.1.0", "v0.1.0\n", "v0.1.0-rc.1", "--force"]:
            with self.subTest(tag=bad), self.assertRaises(SystemExit):
                release.tag_for(VERSION, bad)

    def test_native_probe_requires_a_live_parent(self):
        with (
            patch.object(release.subprocess, "check_output") as smoke,
            patch.object(release.subprocess, "run") as listing,
        ):
            smoke.return_value = b'{"agent":{"state":"alive"}}'
            release.check_process_probe("octoloop", str(self.root))
            listing.assert_not_called()
            for state in ("observation_unknown", "process_missing", "zombie"):
                smoke.return_value = json.dumps({"agent": {"state": state}})
                with self.subTest(state=state), self.assertRaises(SystemExit):
                    release.check_process_probe("octoloop", str(self.root))
            self.assertEqual(listing.call_args.args[0][2], "pid=,lstart=,state=")

    def test_clean_checkout_and_pinned_main(self):
        with (
            patch.object(release, "output", return_value="?? private.key"),
            self.assertRaises(SystemExit),
        ):
            release.checkout()
        main = f"{SHA}\trefs/heads/main"
        tag = f"{OTHER}\trefs/tags/{TAG}"
        with (
            patch.object(release, "checkout", return_value=SHA),
            patch.object(release, "output") as git,
        ):
            git.return_value = main
            self.assertFalse(release.remote(TAG, SHA, allow_missing=True))
            with self.assertRaises(SystemExit):
                release.remote(TAG, SHA)
            git.return_value = main + "\n" + tag
            with self.assertRaises(SystemExit):
                release.remote(TAG, SHA, allow_missing=True)
            git.return_value += f"\n{SHA}\trefs/tags/{TAG}^{{}}"
            self.assertTrue(release.remote(TAG, SHA))
            git.return_value = main.replace(SHA, OTHER)
            with self.assertRaises(SystemExit):
                release.remote(TAG, SHA, allow_missing=True)

    def test_crate_rejects_unexpected_files_or_substituted_source(self):
        path = self.root / "package.crate"
        prefix = f"octoloop-{VERSION}/"

        def pack(sha=SHA, extra=None, templates=()):
            parts = [(".cargo_vcs_info.json", json.dumps({"git": {"sha1": sha}}).encode())]
            parts.extend(
                (name, b"source")
                for name in (
                    "Cargo.toml",
                    "Cargo.toml.orig",
                    "Cargo.lock",
                    "LICENSE",
                    "src/main.rs",
                    "skills/octoloop/AGENTS.md",
                )
            )
            parts.extend((name, b"source") for name in templates)
            if extra:
                parts.append(extra)
            write_tar(path, [(prefix + n, raw) for n, raw in parts])

        with patch.object(release.subprocess, "check_output", return_value=b"source"):
            pack()
            release.check_crate(path, VERSION, SHA)
            templates = [
                f"examples/{kind}-policy/{name}"
                for kind in ("stall", "dispatch")
                for name in ("Cargo.toml.in", "Cargo.lock", "src/main.rs")
            ]
            pack(templates=templates)
            release.check_crate(path, VERSION, SHA)
            pack(templates=templates[:-1])
            with self.assertRaisesRegex(SystemExit, "Incomplete policy templates"):
                release.check_crate(path, VERSION, SHA)
            pack(templates=templates[:-1], extra=(templates[-1], b"substitution"))
            with self.assertRaisesRegex(SystemExit, "Changed crate source"):
                release.check_crate(path, VERSION, SHA)
            for item in [
                ("deploy/edgepod/client.json", b"source"),
                ("examples/stall-policy/Cargo.toml", b"source"),
                ("examples/dispatch-policy/private.json", b"source"),
                ("examples/local-policy/src/main.rs", b"source"),
                ("docs/OUTER_LOOP_REVIEW.md", b"source"),
                ("src/main.rs", b"source"),
                ("src/../../oops.rs", b"source"),
                ("src/other.rs", b"substitution"),
            ]:
                pack(extra=item)
                with self.subTest(path=item[0]), self.assertRaises(SystemExit):
                    release.check_crate(path, VERSION, SHA)
            pack(OTHER)
            with self.assertRaises(SystemExit):
                release.check_crate(path, VERSION, SHA)

    def test_release_requires_all_three_architectures(self):
        headers = [
            bytes.fromhex("cffaedfe0c000001"),
            b"\x7fELF\x02\x01" + bytes(12) + bytes([62, 0]),
            b"\x7fELF\x02\x01" + bytes(12) + bytes([183, 0]),
        ]
        for target, header in zip(release.TARGETS, headers):
            path = self.root / release.archive_name(TAG, target)
            write_tar(path, [("octoloop", header), ("LICENSE", b"license")])
        self.assertEqual(len(release.checksums(self.root, TAG).splitlines()), 3)
        for content in [
            [("octoloop", headers[1]), ("LICENSE", b"license")],
            [("octoloop", headers[2]), ("LICENSE", b"license"), ("other", b"unexpected")],
        ]:
            write_tar(path, content)
            with self.assertRaises(SystemExit):
                release.checksums(self.root, TAG)
        path.unlink()
        with self.assertRaises(SystemExit):
            release.checksums(self.root, TAG)

    def test_registry_errors_never_authorize_republishing(self):
        for code in (401, 403, 429, 503):
            err = HTTPError("https://example.invalid", code, "failed", {}, None)
            with patch.object(release, "fetch", side_effect=err), self.assertRaises(HTTPError):
                release.registered(VERSION, SHA)
        missing = HTTPError("https://example.invalid", 404, "missing", {}, None)
        with patch.object(release, "fetch", side_effect=missing):
            self.assertFalse(release.registered(VERSION, SHA))

    def test_retries_verify_both_channels_before_skipping_upload(self):
        with (
            patch.object(release, "remote") as remote,
            patch.object(release, "verify_download") as verify,
            patch.object(release, "registered", return_value=True),
            patch.object(release, "run") as run,
        ):
            with patch("sys.stdout", new_callable=io.StringIO):
                release.publish_crate(TAG, SHA)
            remote.assert_called_once_with(TAG, SHA)
            verify.assert_called_once_with(TAG)
            run.assert_not_called()

    def test_failed_checks_stop_before_creating_a_tag(self):
        with (
            patch.object(
                release, "output", side_effect=["main", f"https://github.com/{release.REPO}.git"]
            ),
            patch.object(release, "remote", return_value=False),
            patch.object(release, "check_package", side_effect=SystemExit("invalid package")),
            patch.object(release, "run") as run,
        ):
            with self.assertRaises(SystemExit):
                release.publish(TAG, SHA)
            self.assertEqual([c.args[0] for c in run.call_args_list], ["gh"])

    def test_existing_release_requires_source_and_asset_verification(self):
        from subprocess import CompletedProcess

        with (
            patch.object(release, "remote"),
            patch.object(release, "DIST", self.root),
            patch.object(release, "checksums", return_value="checksums"),
            patch.object(release.subprocess, "run") as gh,
            patch.object(release, "verify_download") as verify,
        ):
            for draft, body in [(True, SHA), (False, OTHER)]:
                gh.return_value = CompletedProcess(
                    [], 0, stdout=json.dumps({"isDraft": draft, "body": body})
                )
                with self.assertRaises(SystemExit):
                    release.github_release(TAG, SHA)
            verify.assert_not_called()
            gh.return_value = CompletedProcess(
                [], 0, stdout=json.dumps({"isDraft": False, "body": SHA})
            )
            release.github_release(TAG, SHA)
            verify.assert_called_once_with(TAG)
            self.assertTrue(
                all(c.args[0][:3] == ["gh", "release", "view"] for c in gh.call_args_list)
            )

    def test_crate_upload_waits_for_verified_binaries_and_rechecks_the_tag(self):
        with (
            patch.object(release, "remote", side_effect=[True, SystemExit("moved")]),
            patch.object(release, "verify_download") as verify,
            patch.object(release, "registered", return_value=False),
            patch.object(release, "run") as run,
        ):
            with self.assertRaises(SystemExit):
                release.publish_crate(TAG, SHA)
            verify.assert_called_once_with(TAG)
            run.assert_not_called()

    def test_only_the_exact_tag_workflow_can_authorize_upload(self):
        def row(idx, event="push", head=TAG, sha=SHA):
            return {"databaseId": idx, "headBranch": head, "event": event, "headSha": sha}

        rows = [row(1, event="pull_request"), row(2, head="v0.1.1"), row(3, sha=OTHER), row(4)]
        with (
            patch.object(release, "output", return_value=json.dumps(rows)),
            patch.object(release, "run") as run,
        ):
            release.wait_for_release(TAG, SHA)
            self.assertEqual(run.call_args.args[:4], ("gh", "run", "watch", "4"))
            self.assertIn("--exit-status", run.call_args.args)


if __name__ == "__main__":
    unittest.main()
