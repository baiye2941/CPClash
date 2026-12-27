"""S3 Docker IPC test: multi-user SO_PEERCRED isolation, negative input safety,
and user-mode <-> privileged service switch & crash reconnection."""

import json
import os
import pwd
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor

MAX_FRAME = 64 * 1024
ALLOWED_COMMANDS = {
    "hello",
    "status",
    "apply_profile",
    "set_takeover_mode",
    "set_routing_mode",
}


def recv_exact(conn: socket.socket, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = conn.recv(n - len(buf))
        if not chunk:
            raise EOFError("closed")
        buf.extend(chunk)
    return bytes(buf)


def send_frame(conn: socket.socket, data: bytes) -> None:
    conn.sendall(struct.pack("<I", len(data)) + data)


def recv_frame(conn: socket.socket, max_len: int = MAX_FRAME) -> bytes:
    (length,) = struct.unpack("<I", recv_exact(conn, 4))
    if length > max_len:
        raise ValueError(f"frame_too_large:{length}")
    return recv_exact(conn, length)


def peer_uid(conn: socket.socket) -> int:
    # struct ucred { pid_t pid; uid_t uid; gid_t gid; }
    raw = conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i"))
    _pid, uid, _gid = struct.unpack("3i", raw)
    return uid


def validate_profile_id(profile_id: str, profiles_root: str) -> str:
    if not profile_id or "/" in profile_id or "\\" in profile_id or ".." in profile_id:
        raise ValueError("invalid_profile_id")
    candidate = os.path.join(profiles_root, f"{profile_id}.yaml")
    if os.path.islink(candidate):
        real_root = os.path.realpath(profiles_root)
        real_target = os.path.realpath(candidate)
        if os.path.commonpath([real_root, real_target]) != real_root:
            raise ValueError("symlink_escape")
    real_root = os.path.realpath(profiles_root)
    real_target = os.path.realpath(candidate)
    if os.path.commonpath([real_root, real_target]) != real_root:
        raise ValueError("path_traversal")
    return real_target


def run_server(sock_path: str, allowed_uid: int, mode_label: str, profiles_root: str) -> None:
    if os.path.exists(sock_path):
        os.unlink(sock_path)
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(sock_path)
    os.chmod(sock_path, 0o660 if mode_label == "privileged" else 0o600)
    srv.listen(32)
    sem = threading.Semaphore(16)
    stop = threading.Event()

    def _sig(_signum, _frame):
        stop.set()
        try:
            srv.close()
        except OSError:
            pass

    signal.signal(signal.SIGTERM, _sig)

    def handle(conn: socket.socket):
        acquired = sem.acquire(blocking=False)
        if not acquired:
            try:
                send_frame(conn, json.dumps({"ok": False, "error": "overloaded"}).encode())
            except OSError:
                pass
            conn.close()
            return
        try:
            conn.settimeout(2.0)
            uid = peer_uid(conn)
            if uid != allowed_uid:
                send_frame(conn, json.dumps({"ok": False, "error": f"unauthorized_uid:{uid}"}).encode())
                return
            raw = recv_frame(conn, MAX_FRAME)
            msg = json.loads(raw.decode("utf-8"))
            cmd = msg.get("cmd")
            if cmd not in ALLOWED_COMMANDS:
                send_frame(conn, json.dumps({"ok": False, "error": "command_forbidden"}).encode())
                return
            if cmd == "hello":
                send_frame(conn, json.dumps({"ok": True, "mode": mode_label, "version": 1}).encode())
            elif cmd == "status":
                send_frame(conn, json.dumps({"ok": True, "mode": mode_label, "takeover": "ManualPort" if mode_label == "user" else "Tun"}).encode())
            elif cmd == "apply_profile":
                pid = str(msg.get("profile_id", ""))
                validate_profile_id(pid, profiles_root)
                send_frame(conn, json.dumps({"ok": True, "applied": pid}).encode())
            else:
                send_frame(conn, json.dumps({"ok": True}).encode())
        except ValueError as exc:
            try:
                send_frame(conn, json.dumps({"ok": False, "error": str(exc)}).encode())
            except OSError:
                pass
        except Exception as exc:
            try:
                send_frame(conn, json.dumps({"ok": False, "error": f"bad_request:{exc}"}).encode())
            except OSError:
                pass
        finally:
            conn.close()
            sem.release()

    while not stop.is_set():
        try:
            conn, _ = srv.accept()
        except OSError:
            break
        threading.Thread(target=handle, args=(conn,), daemon=True).start()


def ipc_call(sock_path: str, payload: dict) -> dict:
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as c:
        c.settimeout(3.0)
        c.connect(sock_path)
        send_frame(c, json.dumps(payload).encode("utf-8"))
        return json.loads(recv_frame(c, MAX_FRAME).decode("utf-8"))


def wait_sock(sock_path: str, timeout: float = 5.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if os.path.exists(sock_path):
            try:
                r = ipc_call(sock_path, {"cmd": "hello"})
                if r.get("ok"):
                    return
            except OSError:
                pass
        time.sleep(0.02)
    raise TimeoutError(f"socket {sock_path} did not become ready")


def drop_privs(username: str):
    pw = pwd.getpwnam(username)

    def _preexec():
        os.setgid(pw.pw_gid)
        os.setuid(pw.pw_uid)

    return _preexec


def run_as_user_py(username: str, code: str) -> subprocess.CompletedProcess:
    return subprocess.run(
        [sys.executable, "-c", code],
        preexec_fn=drop_privs(username),
        capture_output=True,
        text=True,
    )


def main():
    if len(sys.argv) == 6 and sys.argv[1] == "--serve":
        run_server(sys.argv[2], int(sys.argv[3]), sys.argv[4], sys.argv[5])
        return

    ua = pwd.getpwnam("user_a")
    ub = pwd.getpwnam("user_b")
    tmpdir = tempfile.mkdtemp(prefix="cpclash-s3-")
    os.chmod(tmpdir, 0o755)
    user_dir = os.path.join(tmpdir, "user_a_ipc")
    os.makedirs(user_dir, mode=0o700)
    os.chown(user_dir, ua.pw_uid, ua.pw_gid)
    user_sock = os.path.join(user_dir, "cpclashd.sock")

    svc_dir = os.path.join(tmpdir, "svc_ipc")
    os.makedirs(svc_dir, mode=0o755)
    svc_sock = os.path.join(svc_dir, "cpclashd.sock")

    profiles_dir = os.path.join(tmpdir, "profiles")
    os.makedirs(profiles_dir, mode=0o755)
    with open(os.path.join(profiles_dir, "valid.yaml"), "w", encoding="utf-8") as f:
        f.write("mixed-port: 7890\n")
    os.symlink("/etc/passwd", os.path.join(profiles_dir, "evil.yaml"))

    user_srv = subprocess.Popen(
        [sys.executable, __file__, "--serve", user_sock, str(ua.pw_uid), "user", profiles_dir],
        preexec_fn=drop_privs("user_a"),
    )
    svc_srv = None
    results = {}
    try:
        # Wait for user socket
        deadline = time.monotonic() + 5.0
        while not os.path.exists(user_sock) and time.monotonic() < deadline:
            time.sleep(0.02)

        # 1. user_a authorized access
        r_ok = run_as_user_py(
            "user_a",
            f"import json, socket, struct; c=socket.socket(socket.AF_UNIX); c.connect({user_sock!r}); "
            "b=json.dumps({'cmd':'hello'}).encode(); c.sendall(struct.pack('<I',len(b))+b); "
            "n=struct.unpack('<I',c.recv(4))[0]; print(c.recv(n).decode())",
        )
        assert r_ok.returncode == 0 and '"ok": true' in r_ok.stdout, f"user_a failed: {r_ok.stdout} {r_ok.stderr}"
        results["user_a_hello"] = "PASS"

        # 2. user_b denied on user_a 0700 dir
        r_ub = run_as_user_py(
            "user_b",
            f"import socket; c=socket.socket(socket.AF_UNIX); c.connect({user_sock!r})",
        )
        assert r_ub.returncode != 0 and "PermissionError" in r_ub.stderr, f"user_b unexpectedly connected: {r_ub.stderr}"
        results["user_b_dir_denied"] = "PASS"

        # 3. Root starts privileged service accessible to user_a UID only (0660 -> chown user_a for socket group test)
        svc_srv = subprocess.Popen(
            [sys.executable, __file__, "--serve", svc_sock, str(ua.pw_uid), "privileged", profiles_dir]
        )
        deadline = time.monotonic() + 5.0
        while not os.path.exists(svc_sock) and time.monotonic() < deadline:
            time.sleep(0.02)
        os.chown(svc_sock, 0, ua.pw_gid)
        os.chmod(svc_sock, 0o660)

        # 4. user_b denied on privileged socket by SO_PEERCRED / permissions
        r_ub_svc = run_as_user_py(
            "user_b",
            f"import json, socket, struct; c=socket.socket(socket.AF_UNIX); c.connect({svc_sock!r}); "
            "b=json.dumps({'cmd':'hello'}).encode(); c.sendall(struct.pack('<I',len(b))+b); "
            "n=struct.unpack('<I',c.recv(4))[0]; print(c.recv(n).decode())",
        )
        assert r_ub_svc.returncode != 0 or '"ok": false' in r_ub_svc.stdout
        results["user_b_privileged_denied"] = "PASS"

        # Direct SO_PEERCRED check with world-writable temp socket to prove SO_PEERCRED itself rejects user_b
        os.chmod(svc_sock, 0o666)
        r_peercred = run_as_user_py(
            "user_b",
            f"import json, socket, struct; c=socket.socket(socket.AF_UNIX); c.connect({svc_sock!r}); "
            "b=json.dumps({'cmd':'hello'}).encode(); c.sendall(struct.pack('<I',len(b))+b); "
            "n=struct.unpack('<I',c.recv(4))[0]; print(c.recv(n).decode())",
        )
        os.chmod(svc_sock, 0o660)
        assert f"unauthorized_uid:{ub.pw_uid}" in r_peercred.stdout, f"SO_PEERCRED failed: {r_peercred.stdout}"
        results["so_peercred_reject"] = "PASS"

        # 5. Negative input safety tests (as user_a against privileged service)
        def call_as_a(payload: dict) -> dict:
            code = (
                f"import json, socket, struct; c=socket.socket(socket.AF_UNIX); c.connect({svc_sock!r}); "
                f"b=json.dumps({payload!r}).encode(); c.sendall(struct.pack('<I',len(b))+b); "
                "n=struct.unpack('<I',c.recv(4))[0]; print(c.recv(n).decode())"
            )
            res = run_as_user_py("user_a", code)
            assert res.returncode == 0, f"call_as_a err: {res.stderr}"
            return json.loads(res.stdout)

        assert call_as_a({"cmd": "core.raw", "args": "id"})["error"] == "command_forbidden"
        results["forbid_core_raw"] = "PASS"

        assert call_as_a({"cmd": "apply_profile", "profile_id": "../../etc/passwd"})["error"] == "invalid_profile_id"
        results["reject_path_traversal"] = "PASS"

        assert call_as_a({"cmd": "apply_profile", "profile_id": "evil"})["error"] == "symlink_escape"
        results["reject_symlink_escape"] = "PASS"

        # Oversized frame > 64 KiB
        r_big = run_as_user_py(
            "user_a",
            f"import socket, struct; c=socket.socket(socket.AF_UNIX); c.connect({svc_sock!r}); "
            "c.sendall(struct.pack('<I', 1024*1024)); "
            "hdr=c.recv(4); n=struct.unpack('<I',hdr)[0]; print(c.recv(n).decode())",
        )
        assert "frame_too_large" in r_big.stdout, f"oversized frame not rejected: {r_big.stdout} {r_big.stderr}"
        results["reject_oversized_frame"] = "PASS"

        # 6. Dual-mode switch: user -> privileged
        t_switch = time.monotonic()
        r_u = run_as_user_py(
            "user_a",
            f"import json, socket, struct; c=socket.socket(socket.AF_UNIX); c.connect({user_sock!r}); "
            "b=json.dumps({'cmd':'status'}).encode(); c.sendall(struct.pack('<I',len(b))+b); "
            "n=struct.unpack('<I',c.recv(4))[0]; print(c.recv(n).decode())",
        )
        r_p = call_as_a({"cmd": "status"})
        switch_ms = (time.monotonic() - t_switch) * 1000.0
        assert json.loads(r_u.stdout)["mode"] == "user" and r_p["mode"] == "privileged"
        results["dual_mode_switch_ms"] = round(switch_ms, 2)

        # 7. Flood / concurrency survival (100 rapid concurrent requests)
        def _flood(_):
            return call_as_a({"cmd": "hello"})

        with ThreadPoolExecutor(max_workers=25) as pool:
            outs = list(pool.map(_flood, range(100)))
        ok_cnt = sum(1 for o in outs if o.get("ok"))
        over_cnt = sum(1 for o in outs if o.get("error") == "overloaded")
        assert ok_cnt + over_cnt == 100 and ok_cnt > 0
        results["flood_100"] = f"PASS (ok={ok_cnt}, overloaded={over_cnt})"

        # 8. SIGKILL privileged service -> restart -> reconnect timing
        svc_srv.kill()
        svc_srv.wait(timeout=3.0)
        t_rec = time.monotonic()
        svc_srv = subprocess.Popen(
            [sys.executable, __file__, "--serve", svc_sock, str(ua.pw_uid), "privileged", profiles_dir]
        )
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            if os.path.exists(svc_sock):
                try:
                    os.chown(svc_sock, 0, ua.pw_gid)
                    os.chmod(svc_sock, 0o660)
                    r = call_as_a({"cmd": "hello"})
                    if r.get("ok"):
                        break
                except Exception:
                    pass
            time.sleep(0.01)
        rec_ms = (time.monotonic() - t_rec) * 1000.0
        results["sigkill_reconnect_ms"] = round(rec_ms, 2)

        print("=== S3_JSON_SUMMARY ===")
        print(json.dumps(results, indent=2))
    finally:
        for p in (user_srv, svc_srv):
            if p is not None and p.poll() is None:
                p.terminate()
                try:
                    p.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    p.kill()
        shutil.rmtree(tmpdir, ignore_errors=True)


if __name__ == "__main__":
    main()
