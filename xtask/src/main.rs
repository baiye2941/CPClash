use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::thread;
use std::time::Duration;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_help();
        return ExitCode::SUCCESS;
    }

    let result = match args[0].as_str() {
        "s1" => cmd_s1(&args[1..]),
        "sample" => cmd_sample(&args[1..]),
        "smaps" => cmd_smaps(&args[1..]),
        "s2" => cmd_s2(),
        "s3" => cmd_s3(),
        "s4" => cmd_s4(),
        other => Err(format!("unknown subcommand '{other}'. Run `cargo xtask --help`.")),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn print_help() {
    println!(
        "\
cpclash xtask (M0 spike runner)

Usage:
  cargo xtask s1 [--no-run] [--dual]        Build (and run) S1 CPUI tray & TrayIdle spike
    --dual                                  Run dual-process mode (--tray-host + --window-only)
  cargo xtask sample <pid> [options]        Sample PSS/USS/RSS, CPU time, threads & ctxt switches
    --interval-ms <ms>                      Sampling interval in ms (default: 1000)
    --count <n>                             Number of samples (default: 5)
  cargo xtask smaps <pid> [--top <n>]       Break down top PSS/USS memory mappings (default: 10)
  cargo xtask s2                            Run S2 Concord sidecar benchmark in Docker
  cargo xtask s3                            Run S3 IPC contract tests + Docker multi-user suite
  cargo xtask s4                            Run S4 Linux TUN rollback & recovery tests in Docker"
    );
}

fn repo_root() -> Result<PathBuf, String> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "cannot resolve repository root from CARGO_MANIFEST_DIR".into())
}

fn cmd_s1(args: &[String]) -> Result<(), String> {
    let mut no_run = false;
    let mut dual = false;
    for arg in args {
        match arg.as_str() {
            "--no-run" => no_run = true,
            "--dual" => dual = true,
            "-h" | "--help" => {
                println!("Usage: cargo xtask s1 [--no-run] [--dual]");
                return Ok(());
            }
            other => return Err(format!("unknown flag for s1: '{other}'")),
        }
    }

    let root = repo_root()?;
    let manifest = root.join("spikes/s1-cpui-tray/Cargo.toml");
    let target_dir = root.join("target");

    println!("[xtask] Building s1-cpui-tray (release)...");
    let status = Command::new("cargo")
        .arg("build")
        .arg("--release")
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--target-dir")
        .arg(&target_dir)
        .current_dir(&root)
        .status()
        .map_err(|e| format!("failed to run cargo build: {e}"))?;

    if !status.success() {
        return Err(format!("s1-cpui-tray build failed with status {status}"));
    }

    let bin = target_dir.join("release/s1-cpui-tray");
    println!("[xtask] Built: {}", bin.display());
    if no_run {
        return Ok(());
    }

    let mut cmd = Command::new(&bin);
    if dual {
        cmd.arg("--tray-host");
        println!("[xtask] Launching s1-cpui-tray --tray-host (dual-process mode)...");
    } else {
        println!("[xtask] Launching s1-cpui-tray...");
    }
    let mut child = cmd
        .current_dir(&root)
        .spawn()
        .map_err(|e| format!("failed to launch {}: {e}", bin.display()))?;

    let pid = child.id();
    println!("[xtask] s1-cpui-tray PID = {pid}");
    println!(
        "[xtask] In another terminal, sample with:\n  cargo xtask sample {pid} --interval-ms 1000 --count 15"
    );

    let exit = child
        .wait()
        .map_err(|e| format!("failed waiting for s1-cpui-tray: {e}"))?;
    println!("[xtask] s1-cpui-tray exited with status {exit}");
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct ProcSample {
    pss_kib: u64,
    uss_kib: u64,
    rss_kib: u64,
    cpu_ticks: u64,
    threads: u64,
    vol_ctxt: u64,
    nonvol_ctxt: u64,
}

fn cmd_sample(args: &[String]) -> Result<(), String> {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        println!(
            "Usage: cargo xtask sample <pid> [--interval-ms <ms>] [--count <n>]"
        );
        return Ok(());
    }

    let pid: u32 = args[0]
        .parse()
        .map_err(|_| format!("invalid pid '{}'", args[0]))?;
    let mut interval_ms: u64 = 1000;
    let mut count: usize = 5;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--interval-ms" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or("missing value for --interval-ms")?;
                interval_ms = v
                    .parse()
                    .map_err(|_| format!("invalid --interval-ms value '{v}'"))?;
            }
            "--count" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --count")?;
                count = v
                    .parse()
                    .map_err(|_| format!("invalid --count value '{v}'"))?;
            }
            other => return Err(format!("unknown flag for sample: '{other}'")),
        }
        i += 1;
    }

    if count == 0 {
        return Err("--count must be >= 1".into());
    }

    let ticks_per_sec = query_clk_tck();
    println!(
        "Sampling PID {pid} ({count} samples, interval {interval_ms} ms, CLK_TCK={ticks_per_sec})"
    );
    println!(
        "{:>3}  {:>10}  {:>10}  {:>10}  {:>10}  {:>7}  {:>10}  {:>10}",
        "#", "PSS(MiB)", "USS(MiB)", "RSS(MiB)", "dCPU(ms)", "Threads", "dVolCtxt", "dNonVol"
    );

    let mut prev: Option<ProcSample> = None;
    let mut samples = Vec::with_capacity(count);
    let mut dcpu_list = Vec::new();
    let mut dvol_list = Vec::new();

    for idx in 1..=count {
        let cur = read_proc_sample(pid)?;
        let (dcpu_ms, dvol, dnonvol) = if let Some(p) = prev {
            let dticks = cur.cpu_ticks.saturating_sub(p.cpu_ticks);
            let ms = (dticks as f64) * 1000.0 / (ticks_per_sec as f64);
            dcpu_list.push(ms);
            let dv = cur.vol_ctxt.saturating_sub(p.vol_ctxt);
            dvol_list.push(dv);
            (ms, dv, cur.nonvol_ctxt.saturating_sub(p.nonvol_ctxt))
        } else {
            (0.0, 0, 0)
        };

        println!(
            "{:>3}  {:>10.2}  {:>10.2}  {:>10.2}  {:>10.1}  {:>7}  {:>10}  {:>10}",
            idx,
            cur.pss_kib as f64 / 1024.0,
            cur.uss_kib as f64 / 1024.0,
            cur.rss_kib as f64 / 1024.0,
            dcpu_ms,
            cur.threads,
            dvol,
            dnonvol
        );

        samples.push(cur);
        prev = Some(cur);

        if idx < count {
            thread::sleep(Duration::from_millis(interval_ms));
        }
    }

    let mut pss: Vec<f64> = samples.iter().map(|s| s.pss_kib as f64 / 1024.0).collect();
    let mut uss: Vec<f64> = samples.iter().map(|s| s.uss_kib as f64 / 1024.0).collect();
    let mut rss: Vec<f64> = samples.iter().map(|s| s.rss_kib as f64 / 1024.0).collect();
    println!("---");
    println!(
        "PSS MiB: median={:.2}, max={:.2} | USS MiB: median={:.2}, max={:.2} | RSS MiB: median={:.2}, max={:.2}",
        median_f64(&mut pss),
        max_f64(&pss),
        median_f64(&mut uss),
        max_f64(&uss),
        median_f64(&mut rss),
        max_f64(&rss),
    );
    if !dcpu_list.is_empty() {
        let mut dcpu_sorted = dcpu_list.clone();
        let mut dvol_sorted: Vec<f64> = dvol_list.iter().map(|&v| v as f64).collect();
        println!(
            "dCPU ms/interval: median={:.1}, max={:.1} | dVolCtxt/interval: median={:.0}, max={:.0}",
            median_f64(&mut dcpu_sorted),
            max_f64(&dcpu_list),
            median_f64(&mut dvol_sorted),
            max_f64(&dvol_sorted),
        );
    }

    Ok(())
}

fn read_proc_sample(pid: u32) -> Result<ProcSample, String> {
    let base = format!("/proc/{pid}");
    let rollup = fs::read_to_string(format!("{base}/smaps_rollup"))
        .map_err(|e| format!("failed to read {base}/smaps_rollup: {e}"))?;
    let mut pss_kib = 0u64;
    let mut rss_kib = 0u64;
    let mut private_clean = 0u64;
    let mut private_dirty = 0u64;
    for line in rollup.lines() {
        if let Some(v) = parse_kib_field(line, "Pss:") {
            pss_kib = v;
        } else if let Some(v) = parse_kib_field(line, "Rss:") {
            rss_kib = v;
        } else if let Some(v) = parse_kib_field(line, "Private_Clean:") {
            private_clean = v;
        } else if let Some(v) = parse_kib_field(line, "Private_Dirty:") {
            private_dirty = v;
        }
    }

    let stat = fs::read_to_string(format!("{base}/stat"))
        .map_err(|e| format!("failed to read {base}/stat: {e}"))?;
    let close_paren = stat
        .rfind(')')
        .ok_or_else(|| format!("unexpected format in {base}/stat"))?;
    let after_comm: Vec<&str> = stat[close_paren + 1..].split_whitespace().collect();
    // Fields after ')': [0]=state, [11]=utime, [12]=stime
    let utime: u64 = after_comm
        .get(11)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("missing utime in {base}/stat"))?;
    let stime: u64 = after_comm
        .get(12)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("missing stime in {base}/stat"))?;

    let status = fs::read_to_string(format!("{base}/status"))
        .map_err(|e| format!("failed to read {base}/status: {e}"))?;
    let mut threads = 0u64;
    let mut vol_ctxt = 0u64;
    let mut nonvol_ctxt = 0u64;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Threads:") {
            threads = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("voluntary_ctxt_switches:") {
            vol_ctxt = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("nonvoluntary_ctxt_switches:") {
            nonvol_ctxt = rest.trim().parse().unwrap_or(0);
        }
    }

    Ok(ProcSample {
        pss_kib,
        uss_kib: private_clean + private_dirty,
        rss_kib,
        cpu_ticks: utime + stime,
        threads,
        vol_ctxt,
        nonvol_ctxt,
    })
}

fn parse_kib_field(line: &str, prefix: &str) -> Option<u64> {
    let rest = line.strip_prefix(prefix)?;
    rest.split_whitespace().next()?.parse().ok()
}

fn cmd_smaps(args: &[String]) -> Result<(), String> {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        println!("Usage: cargo xtask smaps <pid> [--top <n>]");
        return Ok(());
    }
    let pid: u32 = args[0]
        .parse()
        .map_err(|_| format!("invalid pid '{}'", args[0]))?;
    let mut top = 10usize;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--top" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --top")?;
                top = v.parse().map_err(|_| format!("invalid --top '{v}'"))?;
            }
            other => return Err(format!("unknown flag for smaps: '{other}'")),
        }
        i += 1;
    }

    let path = format!("/proc/{pid}/smaps");
    let smaps = fs::read_to_string(&path).map_err(|e| format!("failed to read {path}: {e}"))?;
    let mut totals: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut current_key = String::from("[anon]");

    for line in smaps.lines() {
        if is_vma_header(line) {
            current_key = classify_mapping(line);
        } else if let Some(pss) = parse_kib_field(line, "Pss:") {
            if pss > 0 {
                totals.entry(current_key.clone()).or_insert((0, 0)).0 += pss;
            }
        } else if let Some(pc) = parse_kib_field(line, "Private_Clean:") {
            if pc > 0 {
                totals.entry(current_key.clone()).or_insert((0, 0)).1 += pc;
            }
        } else if let Some(pd) = parse_kib_field(line, "Private_Dirty:") {
            if pd > 0 {
                totals.entry(current_key.clone()).or_insert((0, 0)).1 += pd;
            }
        }
    }

    let mut items: Vec<(String, u64, u64)> = totals
        .into_iter()
        .map(|(k, (pss, uss))| (k, pss, uss))
        .collect();
    items.sort_by(|a, b| b.1.cmp(&a.1));

    println!("Top {top} memory mappings for PID {pid} (sorted by PSS):");
    println!("{:>10}  {:>10}  {}", "PSS(MiB)", "USS(MiB)", "Mapping");
    for (name, pss, uss) in items.into_iter().take(top) {
        println!("{:>10.2}  {:>10.2}  {name}", pss as f64 / 1024.0, uss as f64 / 1024.0);
    }
    Ok(())
}

fn is_vma_header(line: &str) -> bool {
    let Some(first) = line.split_whitespace().next() else {
        return false;
    };
    let Some((start, end)) = first.split_once('-') else {
        return false;
    };
    !start.is_empty()
        && !end.is_empty()
        && start.bytes().all(|b| b.is_ascii_hexdigit())
        && end.bytes().all(|b| b.is_ascii_hexdigit())
}

fn classify_mapping(header: &str) -> String {
    let parts: Vec<&str> = header.split_whitespace().collect();
    if parts.len() < 6 {
        return "[anon]".into();
    }
    let path = parts[5..].join(" ");
    let lower = path.to_ascii_lowercase();
    if path.starts_with('[') && path.ends_with(']') {
        return path;
    }
    if lower.contains("memfd:") || lower.contains("wl_shm") || lower.contains("/dev/shm") {
        return "[shm/memfd]".into();
    }
    if lower.ends_with(".ttf")
        || lower.ends_with(".otf")
        || lower.ends_with(".ttc")
        || lower.ends_with(".woff")
        || lower.ends_with(".woff2")
        || lower.contains("/fonts/")
    {
        let name = path.rsplit('/').next().unwrap_or(&path);
        return format!("font({name})");
    }
    path.rsplit('/').next().unwrap_or(&path).to_string()
}

fn query_clk_tck() -> u64 {
    let out = Command::new("getconf").arg("CLK_TCK").output();
    if let Ok(o) = out
        && o.status.success()
        && let Ok(s) = std::str::from_utf8(&o.stdout)
        && let Ok(v) = s.trim().parse::<u64>()
        && v > 0
    {
        return v;
    }
    100
}

fn median_f64(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) / 2.0
    }
}

fn max_f64(values: &[f64]) -> f64 {
    values.iter().copied().fold(0.0, f64::max)
}

const CONCORD_TAG: &str = "v0.1.1+3";
const CONCORD_GNU_ASSET: &str = "concord-v0.1.1.3-x86_64-unknown-linux-gnu";
const CONCORD_MUSL_ASSET: &str = "concord-v0.1.1.3-x86_64-unknown-linux-musl";
const DOCKER_IMAGE: &str = "cpclash-m0-sandbox:latest";

fn ensure_concord_binaries(root: &Path) -> Result<(PathBuf, PathBuf), String> {
    let dir = root.join("target/concord-bin");
    fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let sums_path = dir.join("SHA256SUMS");
    if !sums_path.exists() {
        let url = format!(
            "https://github.com/concord-net/concord/releases/download/{CONCORD_TAG}/SHA256SUMS"
        );
        download_file(&url, &sums_path)?;
    }
    let sums = fs::read_to_string(&sums_path)
        .map_err(|e| format!("read {}: {e}", sums_path.display()))?;

    let gnu_path = dir.join("concord-gnu");
    let musl_path = dir.join("concord-musl");
    ensure_verified_asset(&dir, CONCORD_GNU_ASSET, &gnu_path, &sums)?;
    ensure_verified_asset(&dir, CONCORD_MUSL_ASSET, &musl_path, &sums)?;
    Ok((gnu_path, musl_path))
}

fn ensure_verified_asset(dir: &Path, asset: &str, dest: &Path, sums: &str) -> Result<(), String> {
    let expected = sums
        .lines()
        .find_map(|line| {
            let mut it = line.split_whitespace();
            let hash = it.next()?;
            let name = it.next()?.trim_start_matches('*');
            (name == asset).then(|| hash.to_string())
        })
        .ok_or_else(|| format!("missing SHA256SUMS entry for {asset}"))?;

    if dest.exists() && sha256_file(dest)? == expected {
        return Ok(());
    }
    let tmp = dir.join(format!("{asset}.download"));
    let url = format!(
        "https://github.com/concord-net/concord/releases/download/{CONCORD_TAG}/{asset}"
    );
    println!("[xtask] Downloading {asset}...");
    download_file(&url, &tmp)?;
    let actual = sha256_file(&tmp)?;
    if actual != expected {
        let _ = fs::remove_file(&tmp);
        return Err(format!("SHA256 mismatch for {asset}: expected {expected}, got {actual}"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&tmp)
            .map_err(|e| format!("stat {}: {e}", tmp.display()))?
            .permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&tmp, perms)
            .map_err(|e| format!("chmod {}: {e}", tmp.display()))?;
    }
    fs::rename(&tmp, dest).map_err(|e| format!("rename to {}: {e}", dest.display()))?;
    println!("[xtask] Verified {asset} -> {}", dest.display());
    Ok(())
}

fn download_file(url: &str, dest: &Path) -> Result<(), String> {
    let status = Command::new("curl")
        .arg("-fsSL")
        .arg("-o")
        .arg(dest)
        .arg(url)
        .status()
        .map_err(|e| format!("failed to run curl: {e}"))?;
    if !status.success() {
        return Err(format!("curl failed for {url} with status {status}"));
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let out = Command::new("sha256sum")
        .arg(path)
        .output()
        .map_err(|e| format!("failed to run sha256sum: {e}"))?;
    if !out.status.success() {
        return Err(format!("sha256sum failed for {}", path.display()));
    }
    let text = std::str::from_utf8(&out.stdout).map_err(|e| e.to_string())?;
    text.split_whitespace()
        .next()
        .map(ToString::to_string)
        .ok_or_else(|| "empty sha256sum output".into())
}

fn ensure_docker_image(root: &Path) -> Result<(), String> {
    let check = Command::new("docker")
        .args(["image", "inspect", DOCKER_IMAGE])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("failed to run docker: {e}"))?;
    if check.success() {
        return Ok(());
    }
    let ctx = root.join("spikes/m0-docker");
    println!("[xtask] Building Docker sandbox image {DOCKER_IMAGE}...");
    let status = Command::new("docker")
        .args(["build", "-t", DOCKER_IMAGE])
        .arg(&ctx)
        .status()
        .map_err(|e| format!("failed to build docker image: {e}"))?;
    if !status.success() {
        return Err(format!("docker build failed with status {status}"));
    }
    Ok(())
}

fn run_docker_python(root: &Path, script: &str, extra_args: &[&str]) -> Result<(), String> {
    let concord_dir = root.join("target/concord-bin");
    let scripts_dir = root.join("spikes/m0-docker");
    let mut cmd = Command::new("docker");
    cmd.arg("run").arg("--rm");
    cmd.args(extra_args);
    cmd.arg("-v").arg(format!("{}:/concord:ro", concord_dir.display()));
    cmd.arg("-v").arg(format!("{}:/work:ro", scripts_dir.display()));
    cmd.arg("-e").arg("PYTHONDONTWRITEBYTECODE=1");
    cmd.arg(DOCKER_IMAGE);
    cmd.args(["python3", "-u", script]);

    let status = cmd
        .status()
        .map_err(|e| format!("failed to run docker container: {e}"))?;
    if !status.success() {
        return Err(format!("docker script {script} exited with status {status}"));
    }
    Ok(())
}

fn cmd_s2() -> Result<(), String> {
    let root = repo_root()?;
    ensure_concord_binaries(&root)?;
    ensure_docker_image(&root)?;
    run_docker_python(
        &root,
        "/work/s2_bench.py",
        &["--cpus=2", "--memory=2g"],
    )
}

fn cmd_s3() -> Result<(), String> {
    let root = repo_root()?;
    println!("[xtask] Running Rust IPC contract unit tests (spikes/s3-ipc-spike)...");
    let status = Command::new("cargo")
        .args([
            "test",
            "--manifest-path",
            "spikes/s3-ipc-spike/Cargo.toml",
            "--target-dir",
            "target",
        ])
        .current_dir(&root)
        .status()
        .map_err(|e| format!("failed to run cargo test: {e}"))?;
    if !status.success() {
        return Err(format!("s3-ipc-spike tests failed with status {status}"));
    }
    ensure_docker_image(&root)?;
    run_docker_python(
        &root,
        "/work/s3_ipc_test.py",
        &["--cpus=2", "--memory=1g"],
    )
}

fn cmd_s4() -> Result<(), String> {
    let root = repo_root()?;
    ensure_concord_binaries(&root)?;
    ensure_docker_image(&root)?;
    run_docker_python(
        &root,
        "/work/s4_tun_test.py",
        &[
            "--cpus=2",
            "--memory=1g",
            "--cap-add=NET_ADMIN",
            "--device",
            "/dev/net/tun",
        ],
    )
}
