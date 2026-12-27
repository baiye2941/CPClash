"""S4 Linux TUN transaction test inside Docker (--cap-add=NET_ADMIN --device /dev/net/tun):
- Unrelated dummy99 interface/route protection check
- 20x idempotent tun.start / tun.stop cycles with snapshot diff
- SIGKILL during Active TUN + leftover inspection + RecoveryRequired targeted cleanup
- Interface down/up flap check"""

import json
import os
import shutil
import statistics
import subprocess
import tempfile
import time

from concord_ipc import ConcordSession

TUN_NAME = "utun_cpclash"
DUMMY_NAME = "dummy99"
DUMMY_ROUTE = "10.99.1.0/24"


def run_cmd(cmd: list[str], check: bool = True) -> str:
    res = subprocess.run(cmd, capture_output=True, text=True, check=check)
    return res.stdout.strip()


def snapshot() -> dict:
    links = sorted(
        line.split(":")[1].strip().split("@")[0]
        for line in run_cmd(["ip", "-o", "link", "show"]).splitlines()
        if ":" in line
    )
    routes = sorted(
        line.strip()
        for line in run_cmd(["ip", "route", "show", "table", "all"], check=False).splitlines()
        if line.strip() and "broadcast" not in line and "local" not in line and "fe80::" not in line
    )
    rules = sorted(
        line.strip()
        for line in run_cmd(["ip", "rule", "show"]).splitlines()
        if line.strip()
    )
    return {"links": links, "routes": routes, "rules": rules}


def diff_snap(base: dict, cur: dict) -> dict:
    return {
        "links_added": sorted(set(cur["links"]) - set(base["links"])),
        "links_removed": sorted(set(base["links"]) - set(cur["links"])),
        "routes_added": sorted(set(cur["routes"]) - set(base["routes"])),
        "routes_removed": sorted(set(cur["routes"]) - set(base["routes"])),
        "rules_added": sorted(set(cur["rules"]) - set(base["rules"])),
        "rules_removed": sorted(set(cur["rules"]) - set(base["rules"])),
    }


def is_empty_diff(d: dict) -> bool:
    return all(len(v) == 0 for v in d.values())


def setup_concord_tun(binary: str, sock_path: str, home_dir: str, profile_path: str) -> ConcordSession:
    sess = ConcordSession(binary=binary, sock_path=sock_path, env={"TOKIO_WORKER_THREADS": "2"})
    sess.start(timeout=10.0)
    sess.call(
        "core.hello",
        {
            "protocol": {"min": 1, "max": 1},
            "client": {"name": "cpclash-s4", "version": "0.1.0"},
            "capabilities": [],
        },
    )
    sess.call("core.init", {"home": home_dir})
    sess.call(
        "config.apply",
        {"source": {"whole": {"path": profile_path, "selection": {}}}},
    )
    sess.call("engine.start")
    return sess


def pct(values: list[float], p: float) -> float:
    s = sorted(values)
    idx = min(len(s) - 1, max(0, round((len(s) - 1) * p)))
    return s[idx]


def cleanup_registered_tun_resources(base: dict) -> dict:
    """Targeted RecoveryRequired cleanup: only remove registered cpclash TUN iface/routes/rules,
    never touch unrelated dummy99."""
    cur = snapshot()
    d = diff_snap(base, cur)
    if TUN_NAME in d["links_added"]:
        run_cmd(["ip", "link", "del", TUN_NAME], check=False)
    for r in d["routes_added"]:
        if TUN_NAME in r:
            parts = r.split()
            if parts and parts[0] != DUMMY_ROUTE:
                run_cmd(["ip", "route", "del"] + parts, check=False)
    for rule in d["rules_added"]:
        # Only delete non-baseline fwmark/lookup rules if present
        tokens = rule.split()
        if len(tokens) >= 2 and tokens[0].endswith(":"):
            prio = tokens[0][:-1]
            if prio.isdigit() and int(prio) not in (0, 32766, 32767):
                run_cmd(["ip", "rule", "del", "priority", prio], check=False)
    return diff_snap(base, snapshot())


def main():
    binary = "/concord/concord-gnu"
    workdir = tempfile.mkdtemp(prefix="cpclash-s4-")
    home_dir = os.path.join(workdir, "home")
    os.makedirs(home_dir, exist_ok=True)
    sock_path = os.path.join(workdir, "concord-s4.sock")
    profile_path = os.path.join(workdir, "tun-profile.yaml")

    with open(profile_path, "w", encoding="utf-8") as f:
        f.write(
            f"""mixed-port: 17891
allow-lan: false
mode: rule
log-level: error
dns:
  enable: true
  enhanced-mode: fake-ip
  nameserver:
    - 127.0.0.1
tun:
  enable: false
  device: {TUN_NAME}
  stack: system
  auto-route: true
  auto-detect-interface: true
rules:
  - MATCH,DIRECT
"""
        )

    # Create unrelated dummy interface & route to verify anti-collateral-damage
    run_cmd(["ip", "link", "add", DUMMY_NAME, "type", "dummy"])
    run_cmd(["ip", "addr", "add", "10.99.0.1/24", "dev", DUMMY_NAME])
    run_cmd(["ip", "link", "set", DUMMY_NAME, "up"])
    run_cmd(["ip", "route", "add", DUMMY_ROUTE, "dev", DUMMY_NAME])

    base = snapshot()
    assert DUMMY_NAME in base["links"], "dummy99 failed to initialize"
    print(f"Baseline links={base['links']}, dummy_route_present={any(DUMMY_ROUTE in r for r in base['routes'])}", flush=True)

    sess = setup_concord_tun(binary, sock_path, home_dir, profile_path)
    start_ms: list[float] = []
    stop_ms: list[float] = []
    dirty_cycles = 0
    first_active_diff = None

    try:
        # 1. 20x idempotent tun.start / tun.stop cycles
        for i in range(1, 21):
            t0 = time.monotonic()
            sess.call(
                "tun.start",
                {
                    "source": {"kind": "device", "name": TUN_NAME},
                    "mtu": 1500,
                    "address": ["198.18.0.1/30"],
                    "dns": ["198.18.0.2"],
                },
            )
            start_ms.append((time.monotonic() - t0) * 1000.0)
            active_snap = snapshot()
            active_diff = diff_snap(base, active_snap)
            if i == 1:
                first_active_diff = active_diff
                print(f"Cycle 1 active diff: {json.dumps(active_diff)}", flush=True)
            assert TUN_NAME in active_snap["links"], f"cycle {i}: {TUN_NAME} missing while active"
            assert DUMMY_NAME in active_snap["links"], f"cycle {i}: {DUMMY_NAME} vanished!"

            t1 = time.monotonic()
            sess.call("tun.stop")
            stop_ms.append((time.monotonic() - t1) * 1000.0)
            time.sleep(0.05)
            after_diff = diff_snap(base, snapshot())
            if not is_empty_diff(after_diff):
                dirty_cycles += 1
                print(f"Cycle {i} residual diff after tun.stop: {json.dumps(after_diff)}", flush=True)
        print(
            f"20x cycles done: dirty_cycles={dirty_cycles}, "
            f"start median={statistics.median(start_ms):.2f}ms p95={pct(start_ms, 0.95):.2f}ms, "
            f"stop median={statistics.median(stop_ms):.2f}ms p95={pct(stop_ms, 0.95):.2f}ms",
            flush=True,
        )

        # 2. SIGKILL during Active TUN + RecoveryRequired cleanup
        sess.call(
            "tun.start",
            {
                "source": {"kind": "device", "name": TUN_NAME},
                "mtu": 1500,
                "address": ["198.18.0.1/30"],
                "dns": ["198.18.0.2"],
            },
        )
        time.sleep(0.1)
        sess.close(kill=True)
        time.sleep(0.2)
        post_kill_diff = diff_snap(base, snapshot())
        print(f"Post-SIGKILL diff: {json.dumps(post_kill_diff)}", flush=True)
        post_recovery_diff = cleanup_registered_tun_resources(base)
        print(f"Post-RecoveryRequired cleanup diff: {json.dumps(post_recovery_diff)}", flush=True)
        assert DUMMY_NAME in snapshot()["links"], "dummy99 deleted during recovery!"
        assert any(DUMMY_ROUTE in r for r in snapshot()["routes"]), "dummy99 route deleted during recovery!"

        # 3. Verify fresh restart & tun.start works cleanly after recovery
        sess = setup_concord_tun(binary, sock_path, home_dir, profile_path)
        sess.call(
            "tun.start",
            {
                "source": {"kind": "device", "name": TUN_NAME},
                "mtu": 1500,
                "address": ["198.18.0.1/30"],
                "dns": ["198.18.0.2"],
            },
        )
        # Simulate unrelated interface flap (down/up) while TUN active
        run_cmd(["ip", "link", "set", DUMMY_NAME, "down"])
        time.sleep(0.1)
        run_cmd(["ip", "link", "set", DUMMY_NAME, "up"])
        run_cmd(["ip", "route", "replace", DUMMY_ROUTE, "dev", DUMMY_NAME])
        flap_ok = TUN_NAME in snapshot()["links"]
        sess.call("tun.stop")
        sess.close()
        final_diff = diff_snap(base, snapshot())

        summary = {
            "cycles": 20,
            "dirty_cycles_after_stop": dirty_cycles,
            "start_median_ms": round(statistics.median(start_ms), 2),
            "start_p95_ms": round(pct(start_ms, 0.95), 2),
            "stop_median_ms": round(statistics.median(stop_ms), 2),
            "stop_p95_ms": round(pct(stop_ms, 0.95), 2),
            "first_active_links_added": first_active_diff["links_added"] if first_active_diff else [],
            "first_active_routes_added_count": len(first_active_diff["routes_added"]) if first_active_diff else 0,
            "first_active_rules_added_count": len(first_active_diff["rules_added"]) if first_active_diff else 0,
            "post_sigkill_leftover": not is_empty_diff(post_kill_diff),
            "post_sigkill_diff": post_kill_diff,
            "post_recovery_clean": is_empty_diff(post_recovery_diff),
            "post_recovery_diff": post_recovery_diff,
            "dummy99_intact": DUMMY_NAME in snapshot()["links"] and any(DUMMY_ROUTE in r for r in snapshot()["routes"]),
            "tun_survived_iface_flap": flap_ok,
            "final_clean": is_empty_diff(final_diff),
        }
        print("=== S4_JSON_SUMMARY ===")
        print(json.dumps(summary, indent=2))
    finally:
        sess.close()
        run_cmd(["ip", "link", "del", DUMMY_NAME], check=False)
        shutil.rmtree(workdir, ignore_errors=True)


if __name__ == "__main__":
    main()
