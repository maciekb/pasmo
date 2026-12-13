"""Build and package pasmo on its target OS. Public macOS signing is opt-in."""

import argparse
import hashlib
import json
import os
import platform
from pathlib import Path
import re
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[1]
LICENSES = ROOT / "packaging" / "licenses"

# MIT-only archives that omit the repository license. Keep the upstream
# attribution rather than applying the application's MIT copyright to them.
MIT_NOTICES = {
    "https://github.com/madsmtm/objc2": "MIT-sheldon",
    "http://github.com/SSheldon/rust-block": "MIT-sheldon",
    "http://github.com/SSheldon/rust-dispatch": "MIT-sheldon",
    "http://github.com/SSheldon/rust-objc-foundation": "MIT-sheldon",
    "http://github.com/SSheldon/rust-objc-exception": "MIT-sheldon",
    "http://github.com/SSheldon/rust-objc-id": "MIT-sheldon",
    "https://github.com/SSheldon/malloc_buf": "MIT-malloc_buf",
    "https://github.com/harfbuzz/harfrust": "MIT-harfrust",
    "https://github.com/longbridge/rust-i18n": "MIT-rust-i18n",
    "https://github.com/DioxusLabs/taffy": "MIT-taffy",
    "https://github.com/Riey/xim-rs": "MIT-xim",
    # The published crate supplies authors and SPDX terms, no copyright line.
    "https://gitlab.redox-os.org/redox-os/seahash": "MIT",
}


def run(*args):
    subprocess.run(args, check=True)


def output(*args):
    return subprocess.check_output(args, text=True, encoding="utf-8")


def license_files(package):
    root = Path(package["manifest_path"]).parent
    terms = ("COPYING", "LICENSE", "LICENCE")
    names = terms + ("NOTICE", "COPYRIGHT")
    files = {f for f in root.iterdir() if f.name.upper().startswith(names) and f.is_file()}
    if package["license_file"]:
        files.add(root / package["license_file"])
    for file in sorted(files):
        yield file.name, file

    has_terms = package["license_file"] or any(f.name.upper().startswith(terms) for f in files)
    name = package["name"]
    license_id = package["license"]
    if name == "gpui-kit-assets":
        if root / "LICENSE-LUCIDE" not in files or license_id != "Apache-2.0":
            raise ValueError("Review GPUI Kit code and icon licenses")
        yield "GPUI Kit code (Apache-2.0)", LICENSES / "Apache-2.0.txt"
    elif name == "hidapi":
        if not has_terms:
            raise ValueError("Missing Rust hidapi wrapper license")
        yield "Native HIDAPI (BSD-3-Clause)", root / "etc/hidapi/LICENSE-bsd.txt"
    elif license_id == "MPL-2.0":
        # Some archives provide only the short Exhibit A notice.
        yield "MPL-2.0", LICENSES / "MPL-2.0.txt"
    elif not has_terms:
        # Cargo historically accepted "/" in place of " OR ".
        choices = set((license_id or "").replace("/", " OR ").split(" OR "))
        if "Apache-2.0" in choices and choices <= {"Apache-2.0", "MIT", "Zlib", "LGPL-2.1-or-later"}:
            fallback = "Apache-2.0"
        elif license_id == "Unlicense":
            fallback = "Unlicense"
        elif license_id == "MIT" and package["repository"] in MIT_NOTICES:
            fallback = MIT_NOTICES[package["repository"]]
        else:
            raise ValueError(f"Review missing license text: {name} {package['version']}")
        yield fallback, LICENSES / f"{fallback}.txt"


def notices(path):
    host = next(line[6:] for line in output("rustc", "-vV").splitlines() if line.startswith("host: "))
    meta = json.loads(output("cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", host))
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {p["id"]: p for p in meta["resolve"]["nodes"]}
    todo = list(meta["workspace_members"])
    used = set()
    while todo:
        pkg = todo.pop()
        if pkg in used:
            continue
        used.add(pkg)
        for dep in nodes[pkg]["deps"]:
            if any(k["kind"] is None for k in dep["dep_kinds"]):
                todo.append(dep["pkg"])
    sections = []
    texts = {}
    for key in sorted(used - set(meta["workspace_members"])):
        p = packages[key]
        if not p["license"] and not p["license_file"]:
            raise ValueError(f"Review missing license: {p['name']}")
        source = f"https://crates.io/api/v1/crates/{p['name']}/{p['version']}/download"
        references = []
        for label, file in license_files(p):
            text = file.read_text(encoding="utf-8").strip()
            if not text:
                raise ValueError(f"Empty license text for {p['name']}: {file.name}")
            number = texts.setdefault(text, len(texts) + 1)
            references.append(f"{label} [{number}]")
        sections.append(f"{p['name']} {p['version']}  {p['license'] or p['license_file']}\n{', '.join(p['authors'])}\nSource: {source}\n{'  '.join(references)}")
    sections.extend(f"[{number}]\n{text}" for text, number in texts.items())
    path.write_text("pasmo — third-party notices and corresponding source archives\n\n" + "\n\n".join(sections), encoding="utf-8")


def local_identity():
    path = ROOT / "packaging" / "macos-identity.local"
    try:
        fingerprint = path.read_text(encoding="utf-8").strip()
    except FileNotFoundError:
        return "-"
    if not re.fullmatch(r"[0-9a-fA-F]{40}", fingerprint):
        raise ValueError(f"Expected a single signing certificate SHA-1 fingerprint in {path}")
    return fingerprint


def macos(directory, notarize, version):
    app = directory / "pasmo.app"
    base, _, prerelease = version.partition("-")
    if prerelease:
        stage, number = prerelease.split(".")
        suffix = {"alpha": "a", "beta": "b", "rc": "fc"}[stage]
        plist = app / "Contents/Info.plist"
        run("plutil", "-replace", "CFBundleShortVersionString", "-string", base, plist)
        run("plutil", "-replace", "CFBundleVersion", "-string", base + suffix + number, plist)
    identity = os.environ["PASMO_SIGN_IDENTITY"] if notarize else local_identity()
    run("codesign", "--force", "--sign", identity, *(["--options", "runtime", "--timestamp"] if notarize else []), app)
    run("codesign", "--verify", "--strict", app)
    run("plutil", "-lint", app / "Contents/Info.plist")
    archive = directory / "pasmo-macos.zip"

    def compress():
        run("ditto", "-c", "-k", "--keepParent", app, archive)

    compress()
    if notarize:
        run("xcrun", "notarytool", "submit", archive, "--keychain-profile", os.environ["PASMO_NOTARY_PROFILE"], "--wait")
        run("xcrun", "stapler", "staple", app)
        run("xcrun", "stapler", "validate", app)
        run("spctl", "--assess", "--type", "execute", app)
        compress()
    run("unzip", "-tq", archive)
    return archive


def main():
    os.chdir(ROOT)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--debug", action="store_true")
    parser.add_argument("--notarize", action="store_true", help="Sign with Developer ID and submit to Apple")
    args = parser.parse_args()
    if args.notarize and (sys.platform != "darwin" or args.debug or not all(os.environ.get(k) for k in ("PASMO_SIGN_IDENTITY", "PASMO_NOTARY_PROFILE"))):
        parser.error("Notarization requires a macOS release build, PASMO_SIGN_IDENTITY and PASMO_NOTARY_PROFILE")
    config = tomllib.loads(Path("Packager.toml").read_text(encoding="utf-8"))
    version = tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    if config["version"] != version:
        parser.error("Packager.toml and Cargo.toml versions differ")
    fmt = {"darwin": "app", "linux": "deb", "win32": "nsis"}[sys.platform]
    if fmt == "deb":
        # Debian sorts a tilde before the final version, unlike a hyphen.
        config["version"] = version.replace("-", "~", 1)
    directory = Path("target") / ("debug" if args.debug else "release")
    run("cargo", "build", "--locked", "-p", "pasmo", *([] if args.debug else ["--release"]))
    notice = directory / "ThirdPartyNotices.txt"
    notices(notice)
    config["resources"] = [
        {"src": "LICENSE", "target": "LICENSE.txt"},
        {"src": notice.as_posix(), "target": notice.name},
    ]
    run("cargo", "packager", "-c", json.dumps(config), "-o", directory, "-f", fmt)
    if sys.platform == "darwin":
        package = macos(directory, args.notarize, version)
    elif not args.debug:
        extension = "deb" if fmt == "deb" else "exe"
        package, = directory.glob(f"pasmo_{config['version']}_*.{extension}")
    if not args.debug:
        arch = {"arm64": "arm64", "aarch64": "arm64", "amd64": "x86_64", "x86_64": "x86_64"}[platform.machine().lower()]
        system = {"darwin": "macos", "linux": "linux", "win32": "windows"}[sys.platform]
        renamed = directory / f"pasmo-{version}-{system}-{arch}{package.suffix}"
        package.replace(renamed)
        package = renamed
    if not args.debug:
        with package.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        package.with_name(package.name + ".sha256").write_text(
            f"{digest}  {package.name}\n", encoding="utf-8", newline="\n"
        )


if __name__ == "__main__":
    main()
