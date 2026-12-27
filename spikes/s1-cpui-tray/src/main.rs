use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cpui::{App, AppControl, Bitmap, Options, Style, Ui, Window};
use cpui_desktop::{Tray, TrayEvent, TrayItem, TrayMenu};

const APP_ID: &str = "dev.cpclash.s1-spike";
const ROW_COUNT: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Rule,
    Global,
}

struct S1App {
    rows: Vec<String>,
    tray: Option<Tray>,
    tray_tried: bool,
    mode: Mode,
    mem_summary: String,
    frame_summary: String,
    reopen_started: Option<(&'static str, Instant)>,
    last_action: String,
    pid: u32,
    window_was_open: bool,
    reopen_cycle: u32,
    need_visible_snapshot: bool,
}

impl Default for S1App {
    fn default() -> Self {
        let mut rows = Vec::with_capacity(ROW_COUNT);
        for i in 0..ROW_COUNT {
            let group = match i % 4 {
                0 => "Tokyo-04",
                1 => "Singapore-02",
                2 => "HongKong-01",
                _ => "Direct",
            };
            let latency = 18 + (i % 190);
            rows.push(format!(
                "#{i:05}  192.168.1.{:<3} -> api-{}.example.com  [{group}]  {latency:>3} ms",
                (i % 254) + 1,
                i % 50
            ));
        }

        let pid = std::process::id();
        let mem_summary = format_mem_snapshot("startup");
        Self {
            rows,
            tray: None,
            tray_tried: false,
            mode: Mode::Rule,
            mem_summary,
            frame_summary: "frames: (interact or scroll, then click Frame Stats)".into(),
            reopen_started: None,
            last_action: "initialized".into(),
            pid,
            window_was_open: false,
            reopen_cycle: 0,
            need_visible_snapshot: true,
        }
    }
}

impl S1App {
    fn build_tray_menu(&self) -> TrayMenu {
        TrayMenu::new()
            .item(TrayItem::new("open", "Open / Reopen Main Window"))
            .item(TrayItem::new("show", "Show Hidden Window"))
            .separator()
            .item(TrayItem::new("mode_rule", "Mode: Rule").checked(self.mode == Mode::Rule))
            .item(TrayItem::new("mode_global", "Mode: Global").checked(self.mode == Mode::Global))
            .separator()
            .item(TrayItem::new("mem", "Print Memory Snapshot"))
            .item(TrayItem::new("smaps", "Breakdown Mem (Top 6)"))
            .separator()
            .item(TrayItem::new("quit", "Quit"))
    }

    fn refresh_tray_menu(&self) {
        if let Some(tray) = &self.tray {
            tray.set_menu(&self.build_tray_menu());
            let label = match self.mode {
                Mode::Rule => "cpclash S1 Spike (Rule)",
                Mode::Global => "cpclash S1 Spike (Global)",
            };
            tray.set_tooltip(label);
        }
    }

    fn main_window_options() -> Options {
        Options::new("cpclash S1 — CPUI Tray & TrayIdle Spike")
            .size(800, 600)
            .min_size(640, 480)
    }

    fn record_mem(&mut self, tag: &str) {
        let line = format_mem_snapshot(tag);
        println!("[s1] {line}");
        self.mem_summary = line;
    }

    fn record_mem_with_breakdown(&mut self, tag: &str) {
        self.record_mem(tag);
        println!("[s1]   top-smaps: {}", format_top_smaps(6));
    }

    fn record_frame_stats(&mut self, ui: &Ui<'_>) {
        let times = ui.frame_times();
        if times.is_empty() {
            self.frame_summary = "frames: no samples yet".into();
            return;
        }
        let mut totals: Vec<f64> = times
            .iter()
            .map(|t| t.total.as_secs_f64() * 1000.0)
            .collect();
        let mut layouts: Vec<f64> = times
            .iter()
            .map(|t| t.layout.as_secs_f64() * 1000.0)
            .collect();
        let mut paints: Vec<f64> = times
            .iter()
            .map(|t| t.paint.as_secs_f64() * 1000.0)
            .collect();
        totals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        layouts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        paints.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

        let n = totals.len();
        let msg = format!(
            "frames(n={n}): total p50={:.2}ms p95={:.2}ms max={:.2}ms | layout p50={:.2}ms | paint p50={:.2}ms",
            percentile(&totals, 0.50),
            percentile(&totals, 0.95),
            *totals.last().unwrap_or(&0.0),
            percentile(&layouts, 0.50),
            percentile(&paints, 0.50),
        );
        println!("[s1] {msg}");
        self.frame_summary = msg;
    }
}

impl App for S1App {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        ui.profile_frames(true);

        if let Some((kind, started)) = self.reopen_started.take() {
            let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
            let msg = format!("{kind} -> first frame in {elapsed_ms:.2} ms");
            println!("[s1] {msg}");
            self.last_action = msg;
        }

        if self.need_visible_snapshot {
            self.need_visible_snapshot = false;
            let tag = format!("visible(cycle={})", self.reopen_cycle);
            self.record_mem_with_breakdown(&tag);
        }

        ui.container(Style::column().fill().p(16).gap(10))
            .children(|ui| {
                ui.heading(format_args!(
                    "S1 Spike — PID {} | Mode: {:?}",
                    self.pid, self.mode
                ));
                ui.text(format_args!("Last action: {}", self.last_action));
                ui.text(&self.mem_summary);
                ui.text(&self.frame_summary);

                ui.container(Style::row().gap(8)).children(|ui| {
                    if ui.button("800×600").clicked() {
                        ui.set_window_size(800, 600);
                        self.last_action = "resized to 800x600".into();
                        println!("[s1] resized to 800x600");
                    }
                    if ui.button("1600×1000").clicked() {
                        ui.set_window_size(1600, 1000);
                        self.last_action = "resized to 1600x1000".into();
                        println!("[s1] resized to 1600x1000");
                    }
                    if ui.button("Snapshot Mem").clicked() {
                        self.record_mem_with_breakdown("manual-ui");
                    }
                    if ui.button("Breakdown Mem").clicked() {
                        self.record_mem_with_breakdown(&format!("breakdown(cycle={})", self.reopen_cycle));
                    }
                    if ui.button("Frame Stats").clicked() {
                        self.record_frame_stats(ui);
                    }
                    if ui.button("Hide Window").clicked() {
                        self.last_action = "hiding window (hide_window)".into();
                        self.record_mem("before-hide");
                        ui.hide_window();
                    }
                    if ui.button("Destroy Window").clicked() {
                        self.last_action = "destroying window (close_window)".into();
                        self.record_mem("before-destroy");
                        ui.close_window();
                    }
                });

                ui.text(format_args!(
                    "Virtualized list ({ROW_COUNT} rows) — scroll to test frame timing:"
                ));

                ui.list(self.rows.len())
                    .row_height(26)
                    .fill()
                    .show(|ui, row| {
                        ui.text(&self.rows[row]);
                    });
            });
    }

    fn close_requested(&mut self, window: Window) -> bool {
        println!("[s1] close_requested({window:?}) -> allowing destroy to enter TrayIdle");
        self.record_mem("before-window-close");
        true
    }

    fn update(&mut self, app: &mut AppControl<'_>) {
        if !self.tray_tried {
            self.tray_tried = true;
            println!("[s1] PID = {}", self.pid);
            println!(
                "[s1] Sample in another terminal: cargo xtask sample {} --interval-ms 1000 --count 15",
                self.pid
            );
            match Tray::new(APP_ID, &make_icon()) {
                Ok(tray) => {
                    tray.wake_with(app.waker());
                    self.tray = Some(tray);
                    self.refresh_tray_menu();
                    println!("[s1] Tray icon registered successfully (app_id={APP_ID})");
                }
                Err(err) => {
                    eprintln!("[s1] Tray unavailable ({err}); opening window anyway");
                }
            }
            app.open_window(Window::MAIN, Self::main_window_options());
        }

        let is_open_now = app.windows().contains(&Window::MAIN);
        if self.window_was_open && !is_open_now {
            let cycle = self.reopen_cycle;
            let tag = format!("after-destroy(cycle={cycle})");
            self.record_mem_with_breakdown(&tag);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(1500));
                println!(
                    "[s1] {}",
                    format_mem_snapshot(&format!("TrayIdle+1.5s(cycle={cycle})"))
                );
                println!("[s1]   top-smaps: {}", format_top_smaps(6));
            });
        } else if !self.window_was_open && is_open_now {
            self.need_visible_snapshot = true;
        }
        self.window_was_open = is_open_now;

        let events: Vec<TrayEvent> = self.tray.iter().flat_map(Tray::events).collect();
        for event in events {
            match event {
                TrayEvent::Clicked => {
                    if app.is_window_visible(Window::MAIN) {
                        println!("[s1] Tray clicked -> hiding main window");
                        app.hide_window(Window::MAIN);
                    } else if app.windows().contains(&Window::MAIN) {
                        println!("[s1] Tray clicked -> showing hidden main window");
                        self.reopen_started = Some(("tray-show", Instant::now()));
                        app.show_window(Window::MAIN);
                        app.focus_window(Window::MAIN);
                    } else {
                        println!("[s1] Tray clicked -> reopening destroyed main window");
                        self.reopen_cycle += 1;
                        self.need_visible_snapshot = true;
                        self.reopen_started = Some(("tray-reopen", Instant::now()));
                        app.open_window(Window::MAIN, Self::main_window_options());
                    }
                }
                TrayEvent::Menu(id) => match id.as_str() {
                    "open" => {
                        let is_new = !app.windows().contains(&Window::MAIN);
                        if is_new {
                            self.reopen_cycle += 1;
                            self.need_visible_snapshot = true;
                        }
                        self.reopen_started = Some((
                            if is_new { "menu-reopen" } else { "menu-focus" },
                            Instant::now(),
                        ));
                        app.open_window(Window::MAIN, Self::main_window_options());
                    }
                    "show" => {
                        if app.windows().contains(&Window::MAIN) {
                            self.reopen_started = Some(("menu-show", Instant::now()));
                            app.show_window(Window::MAIN);
                            app.focus_window(Window::MAIN);
                        } else {
                            self.reopen_cycle += 1;
                            self.need_visible_snapshot = true;
                            self.reopen_started = Some(("menu-reopen", Instant::now()));
                            app.open_window(Window::MAIN, Self::main_window_options());
                        }
                    }
                    "mode_rule" => {
                        self.mode = Mode::Rule;
                        self.last_action = "mode -> Rule".into();
                        self.refresh_tray_menu();
                        println!("[s1] Tray menu: mode -> Rule");
                    }
                    "mode_global" => {
                        self.mode = Mode::Global;
                        self.last_action = "mode -> Global".into();
                        self.refresh_tray_menu();
                        println!("[s1] Tray menu: mode -> Global");
                    }
                    "mem" => {
                        let state = if app.is_window_visible(Window::MAIN) {
                            "visible"
                        } else if app.windows().contains(&Window::MAIN) {
                            "hidden"
                        } else {
                            "destroyed(TrayIdle)"
                        };
                        self.record_mem(state);
                    }
                    "smaps" => {
                        let state = if app.is_window_visible(Window::MAIN) {
                            "visible"
                        } else if app.windows().contains(&Window::MAIN) {
                            "hidden"
                        } else {
                            "destroyed(TrayIdle)"
                        };
                        self.record_mem_with_breakdown(&format!("smaps-{state}"));
                    }
                    "quit" => {
                        self.record_mem("before-quit");
                        println!("[s1] Quitting");
                        app.quit();
                    }
                    other => println!("[s1] Unknown tray menu id: {other}"),
                },
                _ => {}
            }
        }

        // If there is no tray at all and the last window closed, exit cleanly.
        if self.tray.is_none() && app.windows().is_empty() {
            app.quit();
        }
    }
}

fn make_icon() -> Bitmap {
    let size = 32u32;
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    let center = (size as f32 - 1.0) / 2.0;
    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 - center).abs();
            let dy = (y as f32 - center).abs();
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= 13.5 && dist >= 7.5 {
                // Signal cobalt ring
                rgba.extend_from_slice(&[0x25, 0x63, 0xEB, 0xFF]);
            } else if dist < 4.5 {
                // Signal emerald core dot
                rgba.extend_from_slice(&[0x0F, 0x9D, 0x6E, 0xFF]);
            } else {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            }
        }
    }
    Bitmap::from_rgba(size, size, rgba).expect("valid 32x32 RGBA icon")
}

fn format_mem_snapshot(tag: &str) -> String {
    let rollup = fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
    let mut pss = 0u64;
    let mut rss = 0u64;
    let mut p_clean = 0u64;
    let mut p_dirty = 0u64;
    for line in rollup.lines() {
        if let Some(v) = parse_kib(line, "Pss:") {
            pss = v;
        } else if let Some(v) = parse_kib(line, "Rss:") {
            rss = v;
        } else if let Some(v) = parse_kib(line, "Private_Clean:") {
            p_clean = v;
        } else if let Some(v) = parse_kib(line, "Private_Dirty:") {
            p_dirty = v;
        }
    }
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mut threads = 0u64;
    let mut vol = 0u64;
    for line in status.lines() {
        if let Some(r) = line.strip_prefix("Threads:") {
            threads = r.trim().parse().unwrap_or(0);
        } else if let Some(r) = line.strip_prefix("voluntary_ctxt_switches:") {
            vol = r.trim().parse().unwrap_or(0);
        }
    }
    format!(
        "[{tag}] PSS={:.2}MiB USS={:.2}MiB RSS={:.2}MiB Threads={threads} VolCtxt={vol}",
        pss as f64 / 1024.0,
        (p_clean + p_dirty) as f64 / 1024.0,
        rss as f64 / 1024.0
    )
}

fn parse_kib(line: &str, prefix: &str) -> Option<u64> {
    line.strip_prefix(prefix)?.split_whitespace().next()?.parse().ok()
}

fn format_top_smaps(limit: usize) -> String {
    let Ok(smaps) = fs::read_to_string("/proc/self/smaps") else {
        return "(cannot read /proc/self/smaps)".into();
    };
    let mut totals: BTreeMap<String, u64> = BTreeMap::new();
    let mut current_key = String::from("[anon]");

    for line in smaps.lines() {
        // VMA header line starts with hex address range like "55f...-55f..."
        if is_vma_header(line) {
            current_key = classify_mapping(line);
        } else if let Some(pss) = parse_kib(line, "Pss:") {
            if pss > 0 {
                *totals.entry(current_key.clone()).or_insert(0) += pss;
            }
        }
    }

    let mut items: Vec<(String, u64)> = totals.into_iter().collect();
    items.sort_by(|a, b| b.1.cmp(&a.1));
    items
        .into_iter()
        .take(limit)
        .map(|(k, v)| format!("{k}: {:.1}MiB", v as f64 / 1024.0))
        .collect::<Vec<_>>()
        .join(", ")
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

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn epoch_us_now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros()
}

struct TrayHostApp {
    tray: Option<Tray>,
    tray_tried: bool,
    mode: Mode,
    child_running: Arc<AtomicBool>,
    run_count: u32,
    pid: u32,
}

impl Default for TrayHostApp {
    fn default() -> Self {
        Self {
            tray: None,
            tray_tried: false,
            mode: Mode::Rule,
            child_running: Arc::new(AtomicBool::new(false)),
            run_count: 0,
            pid: std::process::id(),
        }
    }
}

impl TrayHostApp {
    fn build_tray_menu(&self) -> TrayMenu {
        TrayMenu::new()
            .item(TrayItem::new("open", "Open Main Window"))
            .separator()
            .item(TrayItem::new("mode_rule", "Mode: Rule").checked(self.mode == Mode::Rule))
            .item(TrayItem::new("mode_global", "Mode: Global").checked(self.mode == Mode::Global))
            .separator()
            .item(TrayItem::new("mem", "Print Tray Memory"))
            .separator()
            .item(TrayItem::new("quit", "Quit"))
    }

    fn refresh_tray_menu(&self) {
        if let Some(tray) = &self.tray {
            tray.set_menu(&self.build_tray_menu());
            let label = match self.mode {
                Mode::Rule => "cpclash S1 TrayHost (Rule)",
                Mode::Global => "cpclash S1 TrayHost (Global)",
            };
            tray.set_tooltip(label);
        }
    }

    fn spawn_window_child(&mut self) {
        if self.child_running.load(Ordering::Acquire) {
            println!("[tray-host] window child already running");
            return;
        }
        let Ok(exe) = env::current_exe() else {
            eprintln!("[tray-host] failed to resolve current_exe()");
            return;
        };
        self.run_count += 1;
        let run_id = self.run_count;
        let spawn_us = epoch_us_now();
        let mode_arg = match self.mode {
            Mode::Rule => "Rule",
            Mode::Global => "Global",
        };
        match Command::new(exe)
            .arg("--window-only")
            .env("S1_SPAWN_EPOCH_US", spawn_us.to_string())
            .env("S1_RUN_ID", run_id.to_string())
            .env("S1_MODE", mode_arg)
            .spawn()
        {
            Ok(mut child) => {
                let child_pid = child.id();
                self.child_running.store(true, Ordering::Release);
                println!("[tray-host] spawned window-child run={run_id} pid={child_pid}");
                let flag = Arc::clone(&self.child_running);
                std::thread::spawn(move || {
                    let status = child.wait();
                    flag.store(false, Ordering::Release);
                    println!("[tray-host] window-child run={run_id} exited ({status:?})");
                    std::thread::sleep(Duration::from_millis(500));
                    println!(
                        "[tray-host] {}",
                        format_mem_snapshot(&format!("after-child-exit(run={run_id})"))
                    );
                });
            }
            Err(err) => {
                eprintln!("[tray-host] failed to spawn window-child: {err}");
            }
        }
    }
}

impl App for TrayHostApp {
    fn ui(&mut self, _ui: &mut Ui<'_>) {}

    fn update(&mut self, app: &mut AppControl<'_>) {
        if !self.tray_tried {
            self.tray_tried = true;
            println!("[tray-host] PID = {} (no window, no FontSystem/Renderer)", self.pid);
            match Tray::new(APP_ID, &make_icon()) {
                Ok(tray) => {
                    tray.wake_with(app.waker());
                    self.tray = Some(tray);
                    self.refresh_tray_menu();
                    println!("[tray-host] Tray icon registered successfully (app_id={APP_ID})");
                    println!("[tray-host] {}", format_mem_snapshot("startup"));
                    println!("[tray-host]   top-smaps: {}", format_top_smaps(6));
                }
                Err(err) => {
                    eprintln!("[tray-host] Tray unavailable ({err}); quitting");
                    app.quit();
                    return;
                }
            }
        }

        let events: Vec<TrayEvent> = self.tray.iter().flat_map(Tray::events).collect();
        for event in events {
            match event {
                TrayEvent::Clicked => self.spawn_window_child(),
                TrayEvent::Menu(id) => match id.as_str() {
                    "open" => self.spawn_window_child(),
                    "mode_rule" => {
                        self.mode = Mode::Rule;
                        self.refresh_tray_menu();
                        println!("[tray-host] mode -> Rule");
                    }
                    "mode_global" => {
                        self.mode = Mode::Global;
                        self.refresh_tray_menu();
                        println!("[tray-host] mode -> Global");
                    }
                    "mem" => {
                        println!("[tray-host] {}", format_mem_snapshot("manual"));
                        println!("[tray-host]   top-smaps: {}", format_top_smaps(6));
                    }
                    "quit" => {
                        println!("[tray-host] quitting");
                        app.quit();
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }
}

struct WindowOnlyApp {
    rows: Vec<String>,
    main_start: Instant,
    spawn_epoch_us: Option<u128>,
    run_id: String,
    mode: String,
    first_frame_reported: bool,
    mem_summary: String,
    frame_summary: String,
    pid: u32,
}

impl WindowOnlyApp {
    fn new(main_start: Instant) -> Self {
        let mut rows = Vec::with_capacity(ROW_COUNT);
        for i in 0..ROW_COUNT {
            let group = match i % 4 {
                0 => "Tokyo-04",
                1 => "Singapore-02",
                2 => "HongKong-01",
                _ => "Direct",
            };
            let latency = 18 + (i % 190);
            rows.push(format!(
                "#{i:05}  192.168.1.{:<3} -> api-{}.example.com  [{group}]  {latency:>3} ms",
                (i % 254) + 1,
                i % 50
            ));
        }
        let spawn_epoch_us = env::var("S1_SPAWN_EPOCH_US")
            .ok()
            .and_then(|s| s.parse::<u128>().ok());
        let run_id = env::var("S1_RUN_ID").unwrap_or_else(|_| "0".into());
        let mode = env::var("S1_MODE").unwrap_or_else(|_| "Rule".into());
        Self {
            rows,
            main_start,
            spawn_epoch_us,
            run_id,
            mode,
            first_frame_reported: false,
            mem_summary: String::new(),
            frame_summary: "frames: (scroll then click Frame Stats)".into(),
            pid: std::process::id(),
        }
    }

    fn record_frame_stats(&mut self, ui: &Ui<'_>) {
        let times = ui.frame_times();
        if times.is_empty() {
            self.frame_summary = "frames: no samples yet".into();
            return;
        }
        let mut totals: Vec<f64> = times
            .iter()
            .map(|t| t.total.as_secs_f64() * 1000.0)
            .collect();
        totals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let msg = format!(
            "frames(n={}): total p50={:.2}ms p95={:.2}ms max={:.2}ms",
            totals.len(),
            percentile(&totals, 0.50),
            percentile(&totals, 0.95),
            *totals.last().unwrap_or(&0.0),
        );
        println!("[window-child] {msg}");
        self.frame_summary = msg;
    }
}

impl App for WindowOnlyApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        ui.profile_frames(true);
        if !self.first_frame_reported {
            self.first_frame_reported = true;
            let main_ms = self.main_start.elapsed().as_secs_f64() * 1000.0;
            let spawn_part = match self.spawn_epoch_us {
                Some(t0) => {
                    let delta_ms = epoch_us_now().saturating_sub(t0) as f64 / 1000.0;
                    format!("spawn->first_ui={delta_ms:.2}ms")
                }
                None => "spawn->first_ui=n/a".into(),
            };
            let mem = format_mem_snapshot(&format!("first-ui(run={})", self.run_id));
            println!(
                "[window-child] run={} pid={} {spawn_part} main->first_ui={main_ms:.2}ms",
                self.run_id, self.pid
            );
            println!("[window-child] {mem}");
            self.mem_summary = format!("{spawn_part} | main->first_ui={main_ms:.2}ms | {mem}");
        }

        ui.container(Style::column().fill().p(16).gap(10))
            .children(|ui| {
                ui.heading(format_args!(
                    "Window Child (run={}) — PID {} | Mode: {}",
                    self.run_id, self.pid, self.mode
                ));
                ui.text(&self.mem_summary);
                ui.text(&self.frame_summary);
                ui.container(Style::row().gap(8)).children(|ui| {
                    if ui.button("Snapshot Mem").clicked() {
                        let line = format_mem_snapshot(&format!("manual(run={})", self.run_id));
                        println!("[window-child] {line}");
                        self.mem_summary = line;
                    }
                    if ui.button("Frame Stats").clicked() {
                        self.record_frame_stats(ui);
                    }
                    if ui.button("Close & Exit").clicked() {
                        println!("[window-child] exiting(0)");
                        ui.quit();
                    }
                });
                ui.list(self.rows.len())
                    .row_height(26)
                    .fill()
                    .show(|ui, row| {
                        ui.text(&self.rows[row]);
                    });
            });
    }

    fn close_requested(&mut self, _window: Window) -> bool {
        println!("[window-child] close_requested -> exiting(0)");
        true
    }
}

fn main() -> Result<(), cpui::Error> {
    let main_start = Instant::now();
    let mode = env::args().nth(1);
    match mode.as_deref() {
        Some("--tray-host") => cpui::run_in_background(
            Options::new("cpclash S1 TrayHost"),
            TrayHostApp::default(),
        ),
        Some("--window-only") => cpui::run(
            Options::new("cpclash S1 — Window Child (Exit on Close)")
                .size(800, 600)
                .min_size(640, 480),
            WindowOnlyApp::new(main_start),
        ),
        _ => cpui::run_in_background(S1App::main_window_options(), S1App::default()),
    }
}
