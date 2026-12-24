"""Build a private offline kit from a trusted local OctoLoop executable and bundled examples."""

import argparse
import hashlib
import json
import os
import runpy
import shutil
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent


def build(binary, destination):
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise ValueError("the local OctoLoop executable is missing")
    destination.parent.mkdir(parents=True, mode=0o700, exist_ok=True)
    if destination.resolve() != destination or destination.exists() or destination.is_symlink():
        raise ValueError("kit path exists or is linked")
    with tempfile.TemporaryDirectory(dir=destination.parent, prefix=".build-") as tmp:
        folder = Path(tmp) / "kit"
        folder.mkdir(mode=0o700)
        shutil.copyfile(binary, folder / "octoloop")
        (folder / "octoloop").chmod(0o700)
        examples = HERE / "examples"
        (folder / "examples/plans").mkdir(parents=True)
        for source in [*examples.glob("*.py"), *examples.glob("plans/*.json")]:
            if not source.is_file() or source.resolve() != source:
                raise ValueError("unexpected example")
            shutil.copyfile(source, folder / "examples" / source.relative_to(examples))
        manifest = {
            str(p.relative_to(folder)): hashlib.sha256(p.read_bytes()).hexdigest()
            for p in sorted(folder.rglob("*"))
            if p.is_file()
        }
        (folder / "checksums.json").write_text(json.dumps(manifest, indent=2) + "\n")
        folder.rename(destination)


if __name__ == "__main__":
    os.umask(0o077)
    client = runpy.run_path(str(HERE / "octoloop-edgepod"))
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", type=Path, default=client["DEFAULT_CONFIG"])
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    output = (
        Path.home()
        / ".local/share/octoloop-edgepod"
        / client["read_config"](args.config)["release"]
    )
    try:
        build(args.binary, output)
    except (OSError, ValueError) as e:
        raise SystemExit(f"Cannot create offline kit ({e})") from e
    print(output)
