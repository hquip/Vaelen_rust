"""Install the native CLI and exercise a checksum-pinned tool from a local server."""

import hashlib
import json
import os
import platform
import shutil
import subprocess
import sys
import threading
import zipfile
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


class FixtureHandler(SimpleHTTPRequestHandler):
    def copyfile(self, source, outputfile):
        try:
            super().copyfile(source, outputfile)
        except (BrokenPipeError, ConnectionResetError):
            if self.headers.get("Range") != "bytes=0-0":
                raise


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main():
    build, work = (Path(arg).resolve() for arg in sys.argv[1:])
    scripts = Path(__file__).resolve().parent
    os_name = platform.system().lower()
    arch = {"x86_64": "amd64", "amd64": "amd64", "arm64": "arm64", "aarch64": "arm64"}[
        platform.machine().lower()
    ]
    windows = os_name == "windows"
    exe = ".exe" if windows else ""
    asset = f"vsm-{os_name}-{arch}{exe}"
    dist = work / "release assets"
    bin_dir = work / "installed bin"
    home = work / "vsm-home"
    plugins = home / "plugins"
    dist.mkdir(parents=True)
    plugins.mkdir(parents=True)
    bin_dir.mkdir()
    shutil.copyfile(build / f"vsm{exe}", dist / asset)
    manifest = dist / "SHA256SUMS"
    cli = bin_dir / f"vsm{exe}"
    version = subprocess.check_output([build / f"vsm{exe}", "--version"], text=True).strip()
    tag = version.removeprefix("vsm ")
    env = {
        **os.environ,
        "PATH": os.pathsep.join((str(bin_dir), os.environ["PATH"])),
        "VSM_ASSETS_DIR": str(dist),
        "VSM_HOME": str(home),
        "VSM_INSTALL_DIR": str(bin_dir),
        "VSM_PROJECT_BOUNDARY": str(work),
        "VSM_VERSION": tag,
        "VSM_MIRROR": "off",
        "NO_PROXY": "127.0.0.1",
    }
    if windows:
        installer_cwd = dist
        env["VSM_TEST_INSTALL_SCRIPT"] = str(scripts / "install.ps1")
        env["VSM_TEST_INSTALL_LOCATION"] = str(work)
        install = [
            "pwsh", "-NoProfile", "-Command",
            "$ErrorActionPreference = 'Stop'; "
            "Set-Location -LiteralPath $env:VSM_TEST_INSTALL_LOCATION; "
            "if ([IO.Directory]::GetCurrentDirectory() -eq (Get-Location).ProviderPath) "
            "{ throw 'Expected different process and PowerShell directories' }; "
            "& $env:VSM_TEST_INSTALL_SCRIPT -Version $env:VSM_VERSION "
            "-InstallDir 'installed bin'",
        ]
    else:
        installer_cwd = work
        install = ["bash", scripts / "install.sh"]

    if windows:
        bad_provider = subprocess.run([
            "pwsh", "-NoProfile", "-Command",
            "& $env:VSM_TEST_INSTALL_SCRIPT -Version $env:VSM_VERSION "
            "-InstallDir 'HKCU:\\Software\\VaelenInstallerTest'",
        ], cwd=installer_cwd, env=env, capture_output=True, timeout=30)
        assert bad_provider.returncode != 0 and b"must use the FileSystem provider" in bad_provider.stderr, bad_provider

    online_env = {**env, "VSM_VERSION": "v2.0.1-rc.1", "VSM_ASSETS_DIR": ""}
    online = subprocess.run(install, cwd=installer_cwd, env=online_env, capture_output=True, timeout=30)
    assert online.returncode != 0 and b"stable" in online.stderr, online

    def run(*args, cwd=work, **options):
        return subprocess.run(args, cwd=cwd, env=env, check=True, timeout=120, **options)

    cli.write_text("previous executable", encoding="ascii")
    manifest.write_text(f"{'0' * 64}  {asset}\n", encoding="ascii")
    bad = subprocess.run(install, cwd=installer_cwd, env=env, capture_output=True, timeout=30)
    assert bad.returncode != 0 and b"SHA256 verification failed" in bad.stderr, bad
    assert cli.read_text(encoding="ascii") == "previous executable"
    manifest.write_text(f"{sha256(dist / asset)}  {asset}\n", encoding="ascii")
    run(*install, cwd=installer_cwd)
    if windows:
        assert not (installer_cwd / bin_dir.name).exists(), "Installed relative to the process directory"
    (backup,) = bin_dir.glob(f"vsm{exe}.old.*")
    assert backup.read_text(encoding="ascii") == "previous executable"
    assert run(cli, "--version", capture_output=True, encoding="utf-8").stdout.strip() == version
    print(f"Verified {version}, checksum rejection, and upgrade backup", flush=True)
    run(cli, "help", "install")

    source = work / "fixture.rs"
    source.write_text('fn main() { println!("VSM fixture ran"); }\n', encoding="ascii")
    fixture = work / f"fixture{exe}"
    run("rustc", source, "-o", fixture)
    archive = dist / "fixture-1.0.0.zip"
    with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as zip_file:
        zip_file.write(fixture, f"fixture/bin/fixture{exe}")

    handler = partial(FixtureHandler, directory=dist)
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        server_thread = threading.Thread(target=server.serve_forever, daemon=True)
        server_thread.start()
        target = f"{os_name}/{arch}"
        plugin = {
            "name": "fixture",
            "source": {"type": "github-releases", "repo": "unused/metadata"},
            "url": f"http://127.0.0.1:{server.server_port}/fixture-{{version}}.zip",
            "assets": {target: "unused"},
            "bin": "bin",
            "env": {},
            "checksums": {f"1.0.0/{target}": sha256(archive)},
        }
        (plugins / "fixture.json").write_text(json.dumps(plugin), encoding="utf-8")
        try:
            run(cli, "install", "fixture", "1.0.0", "--require-checksum")
        finally:
            server.shutdown()
            server_thread.join()

    run(cli, "use", "fixture", "1.0.0")
    listing = run(cli, "list", "fixture", "--json", capture_output=True, encoding="utf-8")
    assert json.loads(listing.stdout) == [
        {"tool": "fixture", "current": "1.0.0", "installed": ["1.0.0"]}
    ], listing.stdout
    run(cli, "exec", "fixture")
    run(cli, "doctor")
    print("Verified fixture install, use, list, exec, and doctor", flush=True)


if __name__ == "__main__":
    main()
