"""Minimal Concord desktop IPC client implementing concord-ipc/1 handshake
and u32-LE length-prefixed JSON-RPC 2.0 frames over a Unix domain socket."""

import hmac
import hashlib
import json
import os
import secrets
import socket
import struct
import subprocess
import time

LABEL = b"concord-ipc/1"
NONCE_LEN = 16
PROOF_LEN = 32


def _read_exact(sock: socket.socket, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise EOFError(f"socket closed after {len(buf)}/{n} bytes")
        buf.extend(chunk)
    return bytes(buf)


def _send_frame(sock: socket.socket, body: bytes) -> None:
    sock.sendall(struct.pack("<I", len(body)) + body)


def _recv_frame(sock: socket.socket, expected_len: int | None = None) -> bytes:
    header = _read_exact(sock, 4)
    (length,) = struct.unpack("<I", header)
    if expected_len is not None and length != expected_len:
        raise ValueError(f"unexpected frame length {length}, expected {expected_len}")
    return _read_exact(sock, length)


def _proof(token: bytes, role_byte: int, initiator: bytes, responder: bytes) -> bytes:
    mac = hmac.new(token, LABEL, hashlib.sha256)
    mac.update(bytes([role_byte]))
    mac.update(initiator)
    mac.update(responder)
    return mac.digest()


def respond_handshake(sock: socket.socket, token_hex: str) -> None:
    """Host listens, Concord dials and initiates the handshake."""
    token = token_hex.encode("ascii")
    theirs = _recv_frame(sock, NONCE_LEN)
    ours = secrets.token_bytes(NONCE_LEN)
    reply = ours + _proof(token, 2, theirs, ours)
    _send_frame(sock, reply)
    claimed = _recv_frame(sock, PROOF_LEN)
    expected = _proof(token, 1, theirs, ours)
    if not hmac.compare_digest(claimed, expected):
        raise PermissionError("concord-ipc/1 handshake verification failed")


class ConcordSession:
    def __init__(self, binary: str, sock_path: str, env: dict | None = None, stderr_file=None):
        self.binary = binary
        self.sock_path = sock_path
        self.token_hex = secrets.token_hex(16)
        self._next_id = 1
        self._listener: socket.socket | None = None
        self.conn: socket.socket | None = None
        self.proc: subprocess.Popen | None = None
        self.env = env
        self.stderr_file = stderr_file

    def start(self, timeout: float = 10.0) -> None:
        if os.path.exists(self.sock_path):
            os.unlink(self.sock_path)
        listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        listener.bind(self.sock_path)
        os.chmod(self.sock_path, 0o600)
        listener.listen(1)
        listener.settimeout(timeout)
        self._listener = listener

        run_env = os.environ.copy()
        if self.env:
            run_env.update(self.env)

        self.proc = subprocess.Popen(
            [self.binary, self.sock_path],
            stdin=subprocess.PIPE,
            stdout=subprocess.DEVNULL,
            stderr=self.stderr_file if self.stderr_file is not None else subprocess.PIPE,
            env=run_env,
        )
        assert self.proc.stdin is not None
        self.proc.stdin.write((self.token_hex + "\n").encode("ascii"))
        self.proc.stdin.flush()

        conn, _ = listener.accept()
        conn.settimeout(timeout)
        respond_handshake(conn, self.token_hex)
        self.conn = conn

    def send_raw(self, obj: dict) -> None:
        assert self.conn is not None
        body = json.dumps(obj).encode("utf-8")
        _send_frame(self.conn, body)

    def recv_raw(self) -> dict:
        assert self.conn is not None
        body = _recv_frame(self.conn)
        return json.loads(body.decode("utf-8"))

    def call(self, method: str, params: dict | None = None, timeout: float = 15.0) -> dict:
        assert self.conn is not None
        req_id = self._next_id
        self._next_id += 1
        req = {"jsonrpc": "2.0", "id": req_id, "method": method}
        if params is not None:
            req["params"] = params
        self.conn.settimeout(timeout)
        self.send_raw(req)
        deadline = time.monotonic() + timeout
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(f"RPC {method} timed out waiting for id={req_id}")
            self.conn.settimeout(remaining)
            msg = self.recv_raw()
            if msg.get("id") == req_id:
                if "error" in msg and msg["error"] is not None:
                    raise RuntimeError(f"RPC {method} error: {msg['error']}")
                return msg.get("result", {})

    def close(self, kill: bool = False, wait_timeout: float = 5.0) -> None:
        if self.conn is not None:
            try:
                self.conn.close()
            except OSError:
                pass
            self.conn = None
        if self._listener is not None:
            try:
                self._listener.close()
            except OSError:
                pass
            self._listener = None
        if self.proc is not None:
            if kill:
                try:
                    self.proc.kill()
                except ProcessLookupError:
                    pass
            else:
                try:
                    if self.proc.stdin:
                        self.proc.stdin.close()
                except OSError:
                    pass
                try:
                    self.proc.terminate()
                except ProcessLookupError:
                    pass
            try:
                self.proc.wait(timeout=wait_timeout)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=3.0)
            self.proc = None
        if os.path.exists(self.sock_path):
            try:
                os.unlink(self.sock_path)
            except OSError:
                pass


def read_proc_metrics(pid: int) -> dict:
    pss_kib = rss_kib = priv_clean = priv_dirty = 0
    with open(f"/proc/{pid}/smaps_rollup", "r", encoding="utf-8") as f:
        for line in f:
            if line.startswith("Pss:"):
                pss_kib = int(line.split()[1])
            elif line.startswith("Rss:"):
                rss_kib = int(line.split()[1])
            elif line.startswith("Private_Clean:"):
                priv_clean = int(line.split()[1])
            elif line.startswith("Private_Dirty:"):
                priv_dirty = int(line.split()[1])
    with open(f"/proc/{pid}/stat", "r", encoding="utf-8") as f:
        stat = f.read()
    after = stat[stat.rfind(")") + 1 :].split()
    utime = int(after[11])
    stime = int(after[12])
    clk_tck = os.sysconf(os.sysconf_names["SC_CLK_TCK"])
    threads = vol_ctxt = nonvol_ctxt = 0
    with open(f"/proc/{pid}/status", "r", encoding="utf-8") as f:
        for line in f:
            if line.startswith("Threads:"):
                threads = int(line.split()[1])
            elif line.startswith("voluntary_ctxt_switches:"):
                vol_ctxt = int(line.split()[1])
            elif line.startswith("nonvoluntary_ctxt_switches:"):
                nonvol_ctxt = int(line.split()[1])
    return {
        "pss_mib": pss_kib / 1024.0,
        "uss_mib": (priv_clean + priv_dirty) / 1024.0,
        "rss_mib": rss_kib / 1024.0,
        "cpu_s": (utime + stime) / clk_tck,
        "threads": threads,
        "vol_ctxt": vol_ctxt,
        "nonvol_ctxt": nonvol_ctxt,
    }
