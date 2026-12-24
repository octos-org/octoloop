# Releasing OctoLoop

OctoLoop ships as one executable per platform. The Rust crate includes the CLI sources, the dashboard and the embedded Skill reference bundle. The optional EdgePod adapter, site configuration, legacy review logs and integration tests stay outside the crate.

## Preflight

Use a clean checkout and a Rust toolchain that supports the workspace. The release script uses Python 3.9+ and the standard library. Publishing also needs Git, the GitHub CLI with push and Actions access to `octos-org/octoloop`, and a crates.io login for local publication. Do not put a token in the checkout, shell arguments or a workflow file.

```sh
python3 -B scripts/test_release.py
scripts/verify.sh --release-check
./scripts/release.py check
```

The release check uses the default Rust toolchain, Rust 1.89.0 with Clippy and Rust 1.85.0. It covers the default and `relax` configurations. The package check builds a fresh crate, compares its sources with Git, verifies its recorded commit and runs `--version` from the unpacked source. Cargo may report that integration tests are excluded from the upload. Run them from the repository.

To preview one native binary, run `./scripts/release.py build aarch64-apple-darwin` on Apple Silicon, or substitute `x86_64-unknown-linux-gnu` or `aarch64-unknown-linux-gnu` on the corresponding Linux host. The build removes local path prefixes and tests the CLI, Skill installation and live process monitoring in an empty home directory. The host needs the system `ps` command. The resulting tarball is under `target/dist/`.

## One-command release

Review the change to `package.version` in `Cargo.toml` and the corresponding `Cargo.lock` entry in a PR. After CI passes and the PR merges, update a clean local `main` to the exact upstream commit. For version 0.1.0 run the following once.

```sh
./scripts/release.py publish v0.1.0
```

1. The script verifies the version, current upstream `main`, local branch, push destination, package contents and availability of the registry version. A conflicting version or tag stops the release.
2. It pushes only the requested tag, without force. The tag starts [Release](https://github.com/octos-org/octoloop/actions/workflows/release.yml). PRs and manual runs on branches only verify and build.
3. Native Linux x86-64, Linux ARM64 and macOS ARM64 runners build the same commit. A separate job runs the checks and verifies the crate. Only a matching tag can publish the archives and `SHA256SUMS`. The macOS and Linux packages contain `octoloop` and `LICENSE`.
4. The local command waits for that exact tag workflow, downloads and verifies the three assets, and publishes with Cargo if the version is absent. It checks the registry checksum, provenance and source files after publication. A published version cannot be replaced with different contents.

The first crates.io release uses local Cargo authentication. For subsequent CI-only releases, configure [Trusted Publishing](https://crates.io/docs/trusted-publishing) for `octos-org/octoloop` and workflow `release.yml` with no environment, then enable the repository **variable** `CRATES_IO_TRUSTED_PUBLISHING=true`. This allows the dedicated tag job to request a short-lived publishing token. The same command continues to work and verifies the published crate. Keep the variable unset for local Cargo publishing.

## Recovery

If a tag exists, inspect the matching workflow before retrying. Re-run failed jobs from Actions or dispatch `release.yml` **at the existing tag**. A manual run on `main` cannot upload. If only Cargo failed, fix local authentication or registry availability and repeat the same release command from the same commit. An identical published crate is checked and skipped. Any tag mismatch, changed upstream `main` or unexpected registry contents needs investigation. Do not move a release tag or overwrite a public asset.

## Verify an installed release

Download `SHA256SUMS` and the archive for your platform from the same GitHub release. This example checks the macOS archive before extracting it into a new directory.

```sh
set -eu
file=octoloop-v0.1.0-aarch64-apple-darwin.tar.gz
grep -F "  $file" SHA256SUMS | shasum -a 256 -c -
mkdir octoloop-0.1.0
tar -xzf "$file" -C octoloop-0.1.0
./octoloop-0.1.0/octoloop --version
```

Linux users can substitute the Linux filename and use `sha256sum -c -`. The source installation is `cargo install octoloop --version 0.1.0 --locked`. Both forms report the release version and the first 12 characters of the source commit. A plain source archive without Git metadata reports only the version.
