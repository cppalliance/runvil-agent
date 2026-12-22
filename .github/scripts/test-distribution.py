import argparse
import functools
import hashlib
import http.server
import os
import pathlib
import shutil
import socketserver
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import urllib.request
import zipfile


def check_action_metadata(repo_root: pathlib.Path) -> None:
    ruby_check = """
      require "yaml"
      data = YAML.safe_load(File.read(ARGV[0]))
      raise "missing name" unless data["name"].is_a?(String) && !data["name"].strip.empty?
      desc = data["description"]
      raise "missing description" unless desc.is_a?(String) && !desc.strip.empty?
      raise "description exceeds 125 chars (#{desc.length})" if desc.length > 125
      branding = data["branding"]
      raise "missing branding" unless branding.is_a?(Hash)
      raise "missing branding.icon" unless branding["icon"].is_a?(String) && !branding["icon"].strip.empty?
      colors = %w[white black yellow blue green orange red purple gray-dark]
      raise "invalid branding.color: #{branding["color"]}" unless colors.include?(branding["color"])
      raise "expected composite action" unless data.dig("runs", "using") == "composite"
      bp = data.dig("outputs", "binary-path", "value")
      raise "missing outputs.binary-path" unless bp.is_a?(String) && !bp.strip.empty?
    """
    subprocess.run(["ruby", "-e", ruby_check, str(repo_root / "action.yml")], check=True)


def pack_archive(src_bin: pathlib.Path, dest_archive: pathlib.Path, bin_name: str, is_windows: bool) -> str:
    if is_windows:
        with zipfile.ZipFile(dest_archive, "w", zipfile.ZIP_DEFLATED) as zf:
            zf.write(src_bin, arcname=bin_name)
    else:
        with tarfile.open(dest_archive, "w:gz") as tf:
            tf.add(src_bin, arcname=bin_name)
    return hashlib.sha256(dest_archive.read_bytes()).hexdigest()


def run_smoke(args: argparse.Namespace) -> None:
    repo_root = pathlib.Path.cwd()
    fixture_root = pathlib.Path(args.fixture_dir)
    if fixture_root.exists() and (not fixture_root.is_dir() or any(fixture_root.iterdir())):
        raise RuntimeError(f"fixture directory must not exist or must be empty: {fixture_root}")

    bin_name = args.bin
    is_windows = args.ext == "zip"
    built_bin = repo_root / "target" / "debug" / bin_name
    assert built_bin.is_file(), f"missing binary {built_bin}"
    archive_name = f"runvil-agent-{args.target}.{args.ext}"

    latest_dir = fixture_root / "download" / "v0.0.0-latest"
    pinned_dir = fixture_root / "download" / "v0.0.0-test"
    bad_dir = fixture_root / "download" / "v0.0.0-bad"
    for d in (latest_dir, pinned_dir, bad_dir):
        d.mkdir(parents=True)

    latest_archive = latest_dir / archive_name
    latest_digest = pack_archive(built_bin, latest_archive, bin_name, is_windows)
    (latest_dir / "SHA256SUMS").write_text(f"{latest_digest}  {archive_name}\n", encoding="utf-8")

    with tempfile.TemporaryDirectory() as stub_tmp:
        stub_rs = pathlib.Path(stub_tmp) / "pinned.rs"
        stub_rs.write_text('fn main() { println!("pinned-v0.0.0-test"); }\n', encoding="utf-8")
        pinned_bin = pathlib.Path(stub_tmp) / f"pinned-{bin_name}"
        subprocess.run(["rustc", str(stub_rs), "-o", str(pinned_bin)], check=True)
        pinned_digest = pack_archive(pinned_bin, pinned_dir / archive_name, bin_name, is_windows)
        (pinned_dir / "SHA256SUMS").write_text(f"{pinned_digest}  {archive_name}\n", encoding="utf-8")

    shutil.copy2(latest_archive, bad_dir / archive_name)
    (bad_dir / "SHA256SUMS").write_text(f"{'0' * 64}  {archive_name}\n", encoding="utf-8")

    server = LocalHTTPServer(("127.0.0.1", 0), make_handler(str(fixture_root)))
    port = server.server_address[1]
    threading.Thread(target=server.serve_forever, daemon=True).start()

    def run_installer(version, install_dir, extra_env=None, modify_path=False):
        env = os.environ.copy()
        env["RUNVIL_RELEASES_BASE_URL"] = f"http://127.0.0.1:{port}"
        env["RUNVIL_AGENT_VERSION"] = version
        env["RUNVIL_INSTALL_DIR"] = str(install_dir)
        if is_windows:
            cmd = ["pwsh", "-NoProfile", "-File", str(repo_root / "install.ps1")]
            if not modify_path:
                cmd.append("-NoModifyPath")
        else:
            if modify_path:
                env.pop("RUNVIL_NO_MODIFY_PATH", None)
            else:
                env["RUNVIL_NO_MODIFY_PATH"] = "1"
            cmd = ["sh", str(repo_root / "install.sh")]
        if extra_env:
            env.update(extra_env)
        return subprocess.run(cmd, env=env, capture_output=True, text=True)

    with tempfile.TemporaryDirectory() as tmp:
        tmp_path = pathlib.Path(tmp)
        try:
            res = run_installer("latest", tmp_path / "latest")
            assert res.returncode == 0, f"latest install failed:\n{res.stdout}\n{res.stderr}"
            subprocess.run([str(tmp_path / "latest" / bin_name), "prompts/briefer.md", "--check"], check=True)

            res = run_installer("0.0.0-test", tmp_path / "pinned")
            assert res.returncode == 0, f"pinned install failed:\n{res.stdout}\n{res.stderr}"
            out = subprocess.run([str(tmp_path / "pinned" / bin_name), "--help"], check=True, capture_output=True, text=True)
            assert out.stdout.strip() == "pinned-v0.0.0-test"

            assert run_installer("v0.0.0-bad", tmp_path / "bad").returncode != 0
            assert not (tmp_path / "bad" / bin_name).exists()

            if not is_windows:
                fake_home = tmp_path / "profile-home"
                fake_home.mkdir()
                (fake_home / ".profile").write_text("if [ -z \"${FAKE_GUARD:-}\" ]; then\nreturn 0\nfi\nexport PATH=/usr/bin:/bin\n", encoding="utf-8")
                dir_a = (fake_home / ".local" / "bin").resolve()
                dir_b = (fake_home / "custom" / "bin").resolve()
                rc_env = {"HOME": str(fake_home), "SHELL": "/bin/sh", "PATH": "/usr/bin:/bin"}
                assert run_installer("0.0.0-test", dir_a, extra_env=rc_env, modify_path=True).returncode == 0
                assert run_installer("latest", dir_b, extra_env=rc_env, modify_path=True).returncode == 0
                assert run_installer("0.0.0-test", dir_a, extra_env=rc_env, modify_path=True).returncode == 0
                probe = subprocess.run(
                    ["sh", "-c", f'FAKE_GUARD=1; . "{fake_home / ".profile"}" && command -v runvil-agent'],
                    env={"PATH": "/usr/bin:/bin", "HOME": str(fake_home)},
                    capture_output=True,
                    text=True,
                )
                assert probe.returncode == 0, probe.stderr
                assert probe.stdout.strip() == str(dir_a / bin_name), f"got {probe.stdout!r}, expected {dir_a / bin_name}"
        finally:
            server.shutdown()
            server.server_close()


class LocalHTTPServer(http.server.ThreadingHTTPServer):
    def server_bind(self):
        socketserver.TCPServer.server_bind(self)
        host, port = self.server_address[:2]
        self.server_name = host
        self.server_port = port


def make_handler(root: str):
    class Handler(http.server.SimpleHTTPRequestHandler):
        def do_HEAD(self):
            if self.path == "/latest":
                self.send_response(302)
                self.send_header("Location", "/tag/v0.0.0-latest")
                self.end_headers()
                return
            super().do_HEAD()

        def do_GET(self):
            if self.path == "/__shutdown":
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b"ok")
                threading.Thread(target=self.server.shutdown, daemon=True).start()
                return
            if self.path == "/latest":
                self.send_response(302)
                self.send_header("Location", "/tag/v0.0.0-latest")
                self.end_headers()
                return
            super().do_GET()

    return functools.partial(Handler, directory=root)


def serve_forever(args: argparse.Namespace) -> None:
    port_file = pathlib.Path(args.port_file)
    server = LocalHTTPServer(("127.0.0.1", 0), make_handler(args.fixture_dir))
    port_file.write_text(str(server.server_address[1]), encoding="utf-8")
    server.serve_forever()
    server.server_close()


def start_server(args: argparse.Namespace) -> None:
    port_file = pathlib.Path(args.port_file)
    log_file = pathlib.Path(f"{args.port_file}.log")
    if port_file.exists():
        port_file.unlink()
    if log_file.exists():
        log_file.unlink()
    child_env = {k: v for k, v in os.environ.items() if k != "RUNNER_TRACKING_ID"}
    with open(log_file, "wb") as log_fh:
        kwargs = {"stdin": subprocess.DEVNULL, "stdout": log_fh, "stderr": log_fh, "close_fds": True, "env": child_env}
        if os.name == "nt":
            kwargs["creationflags"] = subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP
        else:
            kwargs["start_new_session"] = True

        proc = subprocess.Popen(
            [sys.executable, str(pathlib.Path(__file__).resolve()), "serve", "--fixture-dir", args.fixture_dir, "--port-file", str(port_file)],
            **kwargs,
        )
    try:
        deadline = time.monotonic() + 15.0
        while not port_file.exists() or not port_file.read_text(encoding="utf-8").strip():
            if proc.poll() is not None:
                log_text = log_file.read_text(encoding="utf-8", errors="replace") if log_file.exists() else ""
                raise RuntimeError(f"fixture server exited early with code {proc.returncode}:\n{log_text}")
            if time.monotonic() > deadline:
                log_text = log_file.read_text(encoding="utf-8", errors="replace") if log_file.exists() else ""
                raise RuntimeError(f"timed out waiting for fixture server port:\n{log_text}")
            time.sleep(0.1)

        url = f"http://127.0.0.1:{port_file.read_text(encoding='utf-8').strip()}"
        with urllib.request.urlopen(f"{url}/download/v0.0.0-latest/SHA256SUMS", timeout=5) as resp:
            assert resp.status == 200

        github_env = os.environ.get("GITHUB_ENV")
        if github_env:
            with open(github_env, "a", encoding="utf-8") as fh:
                fh.write(f"SMOKE_RELEASES_URL={url}\n")
        else:
            print(url)
    except BaseException:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=5)
        raise


def stop_server(args: argparse.Namespace) -> None:
    url = args.url or os.environ.get("SMOKE_RELEASES_URL", "")
    if not url:
        return
    try:
        urllib.request.urlopen(f"{url}/__shutdown", timeout=5).read()
    except Exception:
        pass


def main() -> None:
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="cmd", required=True)
    sub.add_parser("check-action-metadata")
    p_smoke = sub.add_parser("smoke")
    for flag in ("--target", "--ext", "--bin", "--fixture-dir"):
        p_smoke.add_argument(flag, required=True)
    for name in ("start-server", "serve"):
        p = sub.add_parser(name)
        p.add_argument("--fixture-dir", required=True)
        p.add_argument("--port-file", required=True)
    p_stop = sub.add_parser("stop-server")
    p_stop.add_argument("--url", default="")

    args = parser.parse_args()
    {"check-action-metadata": lambda: check_action_metadata(pathlib.Path.cwd()),
     "smoke": lambda: run_smoke(args),
     "start-server": lambda: start_server(args),
     "serve": lambda: serve_forever(args),
     "stop-server": lambda: stop_server(args)}[args.cmd]()


if __name__ == "__main__":
    main()
