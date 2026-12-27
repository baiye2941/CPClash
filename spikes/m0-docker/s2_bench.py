"""S2 Benchmark: Concord linux-gnu vs linux-musl (jemalloc) sidecar under constrained Docker."""

import base64
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
import shutil
import socket
import statistics
import subprocess
import tempfile
import threading
import time
import urllib.parse

from concord_ipc import ConcordSession, read_proc_metrics

SS_PORT = 18388
MIXED_PORT = 17890
HTTP_PORT = 18080
CHUNK_SIZE = 1024 * 1024
SS_KEY_B64 = base64.b64encode(b"0123456789abcdef").decode("ascii")
ZERO_CHUNK = b"A" * CHUNK_SIZE


class FastOriginServer(ThreadingHTTPServer):
    request_queue_size = 1024
    allow_reuse_address = True
    daemon_threads = True


class OriginHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, format, *args):
        return

    def do_GET(self):
        parsed = urllib.parse.urlparse(self.path)
        if parsed.path == "/ping":
            body = b"pong"
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(body)
        elif parsed.path == "/stream":
            qs = urllib.parse.parse_qs(parsed.query)
            mb = int(qs.get("mb", ["64"])[0])
            total = mb * CHUNK_SIZE
            self.send_response(200)
            self.send_header("Content-Length", str(total))
            self.send_header("Connection", "close")
            self.end_headers()
            for _ in range(mb):
                self.wfile.write(ZERO_CHUNK)
            self.wfile.flush()
        else:
            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()


def wait_port(port: int, timeout: float = 10.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.5):
                return
        except OSError:
            time.sleep(0.02)
    raise TimeoutError(f"port {port} did not open within {timeout}s")


def http_via_proxy_ping(proxy_port: int = MIXED_PORT, timeout: float = 5.0) -> bytes:
    with socket.create_connection(("127.0.0.1", proxy_port), timeout=timeout) as s:
        s.settimeout(timeout)
        req = (
            f"GET http://127.0.0.1:{HTTP_PORT}/ping HTTP/1.1\r\n"
            f"Host: 127.0.0.1:{HTTP_PORT}\r\n"
            "Connection: close\r\n\r\n"
        ).encode("ascii")
        s.sendall(req)
        data = b""
        while True:
            chunk = s.recv(4096)
            if not chunk:
                break
            data += chunk
        if b"200 OK" not in data or not data.endswith(b"pong"):
            raise RuntimeError(f"unexpected proxy ping response: {data[:120]!r}")
        return data


def http_via_proxy_stream(mb: int = 64, proxy_port: int = MIXED_PORT) -> int:
    with socket.create_connection(("127.0.0.1", proxy_port), timeout=30.0) as s:
        s.settimeout(30.0)
        req = (
            f"GET http://127.0.0.1:{HTTP_PORT}/stream?mb={mb} HTTP/1.1\r\n"
            f"Host: 127.0.0.1:{HTTP_PORT}\r\n"
            "Connection: close\r\n\r\n"
        ).encode("ascii")
        s.sendall(req)
        header_buf = b""
        while b"\r\n\r\n" not in header_buf:
            chunk = s.recv(4096)
            if not chunk:
                raise EOFError("stream closed before headers")
            header_buf += chunk
        _, body = header_buf.split(b"\r\n\r\n", 1)
        total = len(body)
        expected = mb * CHUNK_SIZE
        buf = bytearray(256 * 1024)
        while total < expected:
            n = s.recv_into(buf)
            if n == 0:
                break
            total += n
        if total != expected:
            raise RuntimeError(f"stream truncated: got {total}/{expected} bytes")
        return total


def wait_proxy_ready(proxy_port: int = MIXED_PORT, timeout: float = 10.0) -> None:
    deadline = time.monotonic() + timeout
    last_err = None
    while time.monotonic() < deadline:
        try:
            http_via_proxy_ping(proxy_port, timeout=1.0)
            return
        except Exception as exc:
            last_err = exc
            time.sleep(0.01)
    raise TimeoutError(f"proxy not ready: {last_err}")


def pct(values: list[float], p: float) -> float:
    s = sorted(values)
    idx = min(len(s) - 1, max(0, round((len(s) - 1) * p)))
    return s[idx]


def setup_concord_session(binary: str, sock_path: str, home_dir: str, profile_path: str, workers: int) -> ConcordSession:
    sess = ConcordSession(
        binary=binary,
        sock_path=sock_path,
        env={"TOKIO_WORKER_THREADS": str(workers)},
    )
    sess.start(timeout=10.0)
    sess.call(
        "core.hello",
        {
            "protocol": {"min": 1, "max": 1},
            "client": {"name": "cpclash-s2", "version": "0.1.0"},
            "capabilities": [],
        },
    )
    sess.call("core.init", {"home": home_dir})
    sess.call(
        "config.apply",
        {
            "source": {
                "whole": {
                    "path": profile_path,
                    "selection": {},
                }
            }
        },
    )
    sess.call("engine.start")
    return sess


def bench_variant(label: str, binary: str, workers: int, workdir: str, client_profile: str) -> dict:
    print(f"\n=== S2 Variant: {label} (workers={workers}) ===", flush=True)
    home_dir = os.path.join(workdir, f"home-{label}-{workers}")
    os.makedirs(home_dir, exist_ok=True)
    sock_path = os.path.join(workdir, f"{label}-{workers}.sock")

    # 1. Profile dry-run check (concord -t -c)
    t0 = time.monotonic()
    chk = subprocess.run(
        [binary, "-t", "-c", client_profile],
        capture_output=True,
        text=True,
    )
    if chk.returncode != 0:
        raise RuntimeError(f"concord -t failed (rc={chk.returncode}): stdout={chk.stdout} stderr={chk.stderr}")
    check_ms = (time.monotonic() - t0) * 1000.0
    check_json = json.loads(chk.stdout.strip() or "{}")
    print(f"  concord -t: {check_ms:.2f} ms, warnings={len(check_json.get('warnings', []))}", flush=True)

    # 2. Startup latency (5 rounds)
    startup_ms: list[float] = []
    for r in range(5):
        t_start = time.monotonic()
        sess = setup_concord_session(binary, sock_path, home_dir, client_profile, workers)
        wait_proxy_ready(MIXED_PORT)
        elapsed = (time.monotonic() - t_start) * 1000.0
        startup_ms.append(elapsed)
        if r < 4:
            sess.close()
    print(
        f"  startup (5 runs): median={statistics.median(startup_ms):.2f} ms, p95={pct(startup_ms, 0.95):.2f} ms",
        flush=True,
    )

    # Keep the 5th session for idle / throughput / concurrency / crash recovery
    assert sess.proc is not None
    pid = sess.proc.pid

    # 3. Idle baseline (15s)
    time.sleep(1.0)
    m0 = read_proc_metrics(pid)
    time.sleep(15.0)
    m1 = read_proc_metrics(pid)
    idle_cpu_ms = (m1["cpu_s"] - m0["cpu_s"]) * 1000.0
    print(
        f"  idle (15s): PSS={m1['pss_mib']:.2f} MiB, USS={m1['uss_mib']:.2f} MiB, "
        f"RSS={m1['rss_mib']:.2f} MiB, threads={m1['threads']}, cpu={idle_cpu_ms:.1f} ms",
        flush=True,
    )

    # 4. Throughput (2 x 64 MiB = 128 MiB through local Shadowsocks 2022)
    c0 = read_proc_metrics(pid)
    t0 = time.monotonic()
    total_bytes = http_via_proxy_stream(64) + http_via_proxy_stream(64)
    dt = time.monotonic() - t0
    c1 = read_proc_metrics(pid)
    gib = total_bytes / (1024 ** 3)
    mib_s = (total_bytes / (1024 ** 2)) / dt
    cpu_s_per_gib = (c1["cpu_s"] - c0["cpu_s"]) / gib
    print(
        f"  throughput (128 MiB SS2022): {mib_s:.1f} MiB/s, CPU={cpu_s_per_gib:.2f} s/GiB",
        flush=True,
    )

    # 5. Concurrency burst (1,000 proxy connections) + releaseMemory recovery
    def _one_conn(_):
        http_via_proxy_ping(MIXED_PORT, timeout=10.0)

    with ThreadPoolExecutor(max_workers=100) as pool:
        futs = [pool.submit(_one_conn, i) for i in range(1000)]
        done = 0
        peak_pss = 0.0
        peak_uss = 0.0
        for f in futs:
            f.result()
            done += 1
            if done % 250 == 0:
                mm = read_proc_metrics(pid)
                peak_pss = max(peak_pss, mm["pss_mib"])
                peak_uss = max(peak_uss, mm["uss_mib"])
    m_after = read_proc_metrics(pid)
    peak_pss = max(peak_pss, m_after["pss_mib"])
    peak_uss = max(peak_uss, m_after["uss_mib"])

    sess.call("core.releaseMemory")
    time.sleep(3.0)
    m_settled = read_proc_metrics(pid)
    print(
        f"  1k conns burst: peak PSS={peak_pss:.2f} MiB / USS={peak_uss:.2f} MiB -> "
        f"after release+3s PSS={m_settled['pss_mib']:.2f} MiB / USS={m_settled['uss_mib']:.2f} MiB",
        flush=True,
    )

    # 6. Crash recovery (SIGKILL -> respawn -> first HTTP 200)
    recovery_ms: list[float] = []
    for _ in range(3):
        sess.close(kill=True)
        t_rec = time.monotonic()
        sess = setup_concord_session(binary, sock_path, home_dir, client_profile, workers)
        wait_proxy_ready(MIXED_PORT)
        recovery_ms.append((time.monotonic() - t_rec) * 1000.0)
    sess.close()
    print(
        f"  SIGKILL recovery (3 runs): median={statistics.median(recovery_ms):.2f} ms, max={max(recovery_ms):.2f} ms",
        flush=True,
    )

    return {
        "label": label,
        "workers": workers,
        "check_ms": round(check_ms, 2),
        "startup_median_ms": round(statistics.median(startup_ms), 2),
        "startup_p95_ms": round(pct(startup_ms, 0.95), 2),
        "idle_pss_mib": round(m1["pss_mib"], 2),
        "idle_uss_mib": round(m1["uss_mib"], 2),
        "idle_rss_mib": round(m1["rss_mib"], 2),
        "idle_threads": m1["threads"],
        "idle_cpu_15s_ms": round(idle_cpu_ms, 1),
        "throughput_mib_s": round(mib_s, 1),
        "cpu_s_per_gib": round(cpu_s_per_gib, 2),
        "burst_1k_peak_pss_mib": round(peak_pss, 2),
        "burst_1k_peak_uss_mib": round(peak_uss, 2),
        "after_release_pss_mib": round(m_settled["pss_mib"], 2),
        "after_release_uss_mib": round(m_settled["uss_mib"], 2),
        "recovery_median_ms": round(statistics.median(recovery_ms), 2),
        "recovery_max_ms": round(max(recovery_ms), 2),
    }


def main():
    workdir = tempfile.mkdtemp(prefix="cpclash-s2-")
    origin = FastOriginServer(("127.0.0.1", HTTP_PORT), OriginHandler)
    origin_thread = threading.Thread(target=origin.serve_forever, daemon=True)
    origin_thread.start()

    server_profile = os.path.join(workdir, "server.yaml")
    client_profile = os.path.join(workdir, "client.yaml")
    server_home = os.path.join(workdir, "server-home")
    os.makedirs(server_home, exist_ok=True)

    with open(server_profile, "w", encoding="utf-8") as f:
        f.write(
            f"""log-level: error
listeners:
  - name: ss-in
    type: shadowsocks
    listen: 127.0.0.1
    port: {SS_PORT}
    cipher: 2022-blake3-aes-128-gcm
    password: {SS_KEY_B64}
rules:
  - MATCH,DIRECT
"""
        )

    with open(client_profile, "w", encoding="utf-8") as f:
        f.write(
            f"""mixed-port: {MIXED_PORT}
allow-lan: false
mode: rule
log-level: error
proxies:
  - name: local-ss
    type: ss
    server: 127.0.0.1
    port: {SS_PORT}
    cipher: 2022-blake3-aes-128-gcm
    password: {SS_KEY_B64}
proxy-groups:
  - name: Proxy
    type: select
    proxies:
      - local-ss
rules:
  - MATCH,Proxy
"""
        )

    gnu_bin = "/concord/concord-gnu"
    server_proc = subprocess.Popen(
        [gnu_bin, "run", "-c", server_profile, "-d", server_home],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
    )
    results = []
    try:
        wait_port(SS_PORT, timeout=10.0)
        for workers in (2, 4):
            results.append(bench_variant("linux-gnu", gnu_bin, workers, workdir, client_profile))
        print("\n=== S2_JSON_SUMMARY ===")
        print(json.dumps(results, indent=2))
    finally:
        server_proc.terminate()
        try:
            server_proc.wait(timeout=3.0)
        except subprocess.TimeoutExpired:
            server_proc.kill()
        origin.shutdown()
        shutil.rmtree(workdir, ignore_errors=True)


if __name__ == "__main__":
    main()
