use rust_glass::Waker;
use rust_glass::prelude::*;
use std::fs;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Discover,
    Apps,
    Installed,
    Updates,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Apt,
    Flatpak,
}
impl Source {
    fn label(self) -> &'static str {
        match self {
            Self::Apt => "APT",
            Self::Flatpak => "Flathub",
        }
    }
}
#[derive(Clone)]
struct AppEntry {
    name: String,
    summary: String,
    id: String,
    source: Source,
    installed: bool,
}
enum WorkerResult {
    Search(u64, Vec<AppEntry>, String),
    Installed(Vec<AppEntry>, String),
    Action(String),
    ActionProgress(String, f32),
    AppAction {
        message: String,
        app_id: String,
        installed: bool,
        success: bool,
    },
    Icon(String, Option<Vec<u8>>),
}

struct Store {
    page: Page,
    query: String,
    apps: Vec<AppEntry>,
    installed: Vec<AppEntry>,
    selected: Option<AppEntry>,
    status: String,
    busy: bool,
    progress: f32,
    storage_estimate: Option<String>,
    search_generation: u64,
    tx: Sender<WorkerResult>,
    rx: Receiver<WorkerResult>,
    flatpak_available: bool,
    apt_available: bool,
    image_cache: std::collections::HashMap<String, ImageId>,
    icon_attempted: std::collections::HashSet<String>,
    gallery: Vec<ImageId>,
    detail_meta: (String, String),
    detail_loaded: bool,
}
impl Store {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            page: Page::Discover,
            query: String::new(),
            apps: featured(),
            installed: Vec::new(),
            selected: None,
            status: "Connecting to software sources…".into(),
            busy: false,
            progress: 0.0,
            storage_estimate: None,
            search_generation: 0,
            tx,
            rx,
            flatpak_available: command_exists("flatpak"),
            apt_available: command_exists("apt-cache") && command_exists("apt-get"),
            image_cache: std::collections::HashMap::new(),
            icon_attempted: std::collections::HashSet::new(),
            gallery: Vec::new(),
            detail_meta: (String::new(), String::new()),
            detail_loaded: false,
        }
    }
    fn refresh_installed(&mut self, waker: Option<Waker>) {
        if self.busy {
            return;
        }
        self.busy = true;
        let tx = self.tx.clone();
        thread::spawn(move || {
            let mut entries = Vec::new();
            let mut errors = Vec::new();
            let mut seen = std::collections::HashSet::new();
            let mut desktop_dirs = vec![
                std::path::PathBuf::from("/usr/share/applications"),
                std::path::PathBuf::from("/usr/local/share/applications"),
            ];
            if let Ok(home) = std::env::var("HOME") {
                desktop_dirs.push(std::path::PathBuf::from(home).join(".local/share/applications"));
            }
            for dir in desktop_dirs {
                if let Ok(files) = fs::read_dir(dir) {
                    for file in files.flatten() {
                        let path = file.path();
                        if path.extension().is_none_or(|ext| ext != "desktop") {
                            continue;
                        }
                        let Ok(contents) = fs::read_to_string(&path) else {
                            continue;
                        };
                        if contents
                            .lines()
                            .any(|line| line == "Hidden=true" || line == "NoDisplay=true")
                        {
                            continue;
                        }
                        let value = |key: &str| {
                            contents
                                .lines()
                                .find_map(|line| line.strip_prefix(&format!("{key}=")))
                                .map(str::trim)
                                .unwrap_or("")
                        };
                        let name = value("Name");
                        if name.is_empty() {
                            continue;
                        }
                        let owner = Command::new("dpkg-query")
                            .args(["-S", path.to_string_lossy().as_ref()])
                            .output()
                            .ok()
                            .filter(|o| o.status.success())
                            .and_then(|o| {
                                String::from_utf8_lossy(&o.stdout)
                                    .lines()
                                    .next()
                                    .map(str::to_owned)
                            });
                        let Some(owner) = owner else {
                            continue;
                        };
                        let package = owner
                            .split_once(": ")
                            .map(|(p, _)| p)
                            .unwrap_or("")
                            .split(':')
                            .next()
                            .unwrap_or("");
                        if package.is_empty() || !seen.insert(package.to_string()) {
                            continue;
                        }
                        let summary = {
                            let comment = value("Comment");
                            if comment.is_empty() {
                                value("GenericName").to_string()
                            } else {
                                comment.to_string()
                            }
                        };
                        entries.push(AppEntry {
                            name: name.into(),
                            summary,
                            id: package.into(),
                            source: Source::Apt,
                            installed: true,
                        });
                    }
                }
            }
            if command_exists("flatpak") {
                match Command::new("flatpak")
                    .args([
                        "list",
                        "--system",
                        "--app",
                        "--columns=application,name,description",
                    ])
                    .output()
                {
                    Ok(out) if out.status.success() => {
                        for line in String::from_utf8_lossy(&out.stdout).lines() {
                            let f: Vec<_> = line.split('\t').collect();
                            if f.len() >= 2 {
                                entries.push(AppEntry {
                                    id: f[0].trim().into(),
                                    name: f[1].trim().into(),
                                    summary: f.get(2).unwrap_or(&"").trim().into(),
                                    source: Source::Flatpak,
                                    installed: true,
                                });
                            }
                        }
                    }
                    Ok(out) => errors.push(format!(
                        "Flatpak installed-app listing failed: {}",
                        command_error(&out.stderr, "flatpak list failed")
                    )),
                    Err(e) => errors.push(format!(
                        "Flatpak installed-app listing could not start: {e}"
                    )),
                }
            } else {
                errors.push(
                    "Flatpak is not installed; Flatpak installed apps cannot be listed".into(),
                );
            }
            entries.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            let _ = tx.send(WorkerResult::Installed(entries, errors.join(" | ")));
            if let Some(w) = waker {
                w.wake();
            }
        });
    }
    fn search(&mut self, waker: Option<Waker>) {
        // Never overlap repository searches with package-manager transactions.
        if self.busy {
            return;
        }
        let query = self.query.trim().to_string();
        self.search_generation = self.search_generation.wrapping_add(1);
        let generation = self.search_generation;
        if query.is_empty() {
            self.apps = featured();
            return;
        }
        self.busy = true;
        self.status = format!("Searching for “{query}”…");
        let tx = self.tx.clone();
        let flatpak = self.flatpak_available;
        thread::spawn(move || {
            let mut results = Vec::new();
            let mut errors = Vec::new();
            match Command::new("apt-cache")
                .args(["search", "--names-only", &query])
                .output()
            {
                Ok(out) if out.status.success() => {
                    for line in String::from_utf8_lossy(&out.stdout).lines().take(50) {
                        if let Some((id, summary)) = line.split_once(" - ") {
                            results.push(AppEntry {
                                name: id.replace('-', " "),
                                summary: summary.into(),
                                id: id.into(),
                                source: Source::Apt,
                                installed: is_dpkg_installed(id),
                            });
                        }
                    }
                }
                Ok(out) => errors.push(format!(
                    "APT: {}",
                    command_error(&out.stderr, "apt-cache search failed")
                )),
                Err(e) => errors.push(format!("APT: unable to start apt-cache: {e}")),
            }
            if !flatpak {
                errors.push("Flathub: Flatpak is not installed".into());
            } else {
                match Command::new("flatpak")
                    .args([
                        "remote-ls",
                        "--app",
                        "--columns=application,name,description",
                        "flathub",
                    ])
                    .output()
                {
                    Ok(out) if out.status.success() => {
                        let needle = query.to_lowercase();
                        for line in String::from_utf8_lossy(&out.stdout).lines() {
                            let f: Vec<_> = line.split('\t').collect();
                            if f.len() >= 2 && line.to_lowercase().contains(&needle) {
                                results.push(AppEntry {
                                    id: f[0].trim().into(),
                                    name: f[1].trim().into(),
                                    summary: f.get(2).unwrap_or(&"").trim().into(),
                                    source: Source::Flatpak,
                                    installed: false,
                                });
                            }
                        }
                    }
                    Ok(out) => errors.push(format!(
                        "Flathub: {}",
                        command_error(&out.stderr, "remote flathub is missing or unavailable")
                    )),
                    Err(e) => errors.push(format!("Flathub: unable to start Flatpak: {e}")),
                }
            }
            results.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            results.dedup_by(|a, b| a.id == b.id && a.source == b.source);
            let status = if errors.is_empty() {
                format!("{} results", results.len())
            } else {
                format!("{} results · {}", results.len(), errors.join(" | "))
            };
            let _ = tx.send(WorkerResult::Search(generation, results, status));
            if let Some(w) = waker {
                w.wake();
            }
        });
    }
    fn request_icon(&mut self, app: &AppEntry, waker: Option<Waker>) {
        let key = icon_key(&app.id).to_string();
        if self.image_cache.contains_key(&key) || !self.icon_attempted.insert(key.clone()) {
            return;
        }
        let tx = self.tx.clone();
        let id = app.id.clone();
        let name = app.name.clone();
        thread::spawn(move || {
            let rgba = icon_path(&id, &name).and_then(|path| decode_image(&path, 128));
            let _ = tx.send(WorkerResult::Icon(key, rgba));
            if let Some(waker) = waker {
                waker.wake();
            }
        });
    }
    fn perform(&mut self, app: AppEntry, install: bool, waker: Option<Waker>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.progress = 0.0;
        self.storage_estimate = None;
        self.status = format!(
            "{} {}…",
            if install { "Installing" } else { "Removing" },
            app.name
        );
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = match app.source {
                Source::Apt => match administrator_command("apt-get") {
                    Ok(mut command) => {
                        if install {
                            let estimate = apt_storage_estimate(&app.id, true);
                            let _ = tx.send(WorkerResult::ActionProgress(
                                format!("Dependency check complete · {estimate}"),
                                0.0,
                            ));
                            if let Some(w) = &waker {
                                w.wake();
                            }
                        }
                        command
                            .arg(if install { "install" } else { "remove" })
                            .arg("-y")
                            .arg("--fix-broken")
                            .arg("--show-progress")
                            .arg("--")
                            .arg(&app.id);
                        run_action(command, &app.name, install, tx.clone(), waker.clone())
                    }
                    Err(error) => Err(error),
                },
                Source::Flatpak => {
                    if !command_exists("flatpak") {
                        Err("Flatpak is not installed.".into())
                    } else {
                        if install {
                            let estimate = flatpak_storage_estimate(&app.id);
                            let _ = tx.send(WorkerResult::ActionProgress(
                                format!("Dependency check complete · {estimate}"),
                                0.0,
                            ));
                            if let Some(w) = &waker {
                                w.wake();
                            }
                        }
                        match administrator_command("flatpak") {
                            Ok(mut c) => {
                                if install {
                                    c.args([
                                        "install",
                                        "--system",
                                        "--assumeyes",
                                        "--noninteractive",
                                        "--verbose",
                                        "flathub",
                                        &app.id,
                                    ]);
                                } else {
                                    c.args([
                                        "uninstall",
                                        "--system",
                                        "--assumeyes",
                                        "--noninteractive",
                                        "--verbose",
                                        &app.id,
                                    ]);
                                }
                                run_action(c, &app.name, install, tx.clone(), waker.clone())
                            }
                            Err(error) => Err(error),
                        }
                    }
                }
            };
            let success = result.is_ok();
            let msg = result.unwrap_or_else(|e| format!("Operation failed: {e}"));
            let _ = tx.send(WorkerResult::AppAction {
                message: msg,
                app_id: app.id,
                installed: install && success,
                success,
            });
            if let Some(w) = waker {
                w.wake();
            }
        });
    }
    fn poll(&mut self, ctx: &mut Context) {
        while let Ok(result) = self.rx.try_recv() {
            if matches!(&result, WorkerResult::Search(generation, ..) if *generation != self.search_generation)
            {
                continue;
            }
            if completes_operation(&result) {
                self.busy = false;
            }
            match result {
                WorkerResult::Search(_generation, a, status) => {
                    self.apps = a;
                    self.status = status;
                }
                WorkerResult::Installed(a, errors) => {
                    self.installed = a;
                    self.status = if errors.is_empty() {
                        format!("{} installed packages detected", self.installed.len())
                    } else {
                        format!(
                            "{} installed packages detected · {}",
                            self.installed.len(),
                            errors
                        )
                    };
                }
                WorkerResult::Action(m) => {
                    self.status = m.clone();
                    ctx.toast(Some(Icon::Info), m);
                    self.refresh_installed(ctx.waker());
                }
                WorkerResult::ActionProgress(message, progress) => {
                    self.busy = true;
                    if let Some(estimate) = message.strip_prefix("Dependency check complete · ") {
                        self.storage_estimate = Some(estimate.to_string());
                    }
                    self.status = message;
                    self.progress = self.progress.max(progress);
                }
                WorkerResult::AppAction {
                    message,
                    app_id,
                    installed,
                    success,
                } => {
                    self.status = message.clone();
                    ctx.toast(
                        Some(if success { Icon::Check } else { Icon::Info }),
                        message,
                    );
                    if success {
                        if let Some(app) = self.selected.as_mut().filter(|app| app.id == app_id) {
                            app.installed = installed;
                        }
                        for app in self.apps.iter_mut().filter(|app| app.id == app_id) {
                            app.installed = installed;
                        }
                        if installed {
                            if let Some(app) =
                                self.apps.iter().find(|app| app.id == app_id).cloned()
                            {
                                if !self.installed.iter().any(|entry| entry.id == app_id) {
                                    self.installed.push(app);
                                }
                            }
                        } else {
                            self.installed.retain(|app| app.id != app_id);
                        }
                    }
                    self.refresh_installed(ctx.waker());
                }
                WorkerResult::Icon(key, rgba) => {
                    if let Some(rgba) = rgba {
                        let image = ctx.add_image(128, 128, rgba);
                        self.image_cache.insert(key, image);
                    }
                }
            }
        }
    }
}
fn completes_operation(result: &WorkerResult) -> bool {
    matches!(
        result,
        WorkerResult::Search(..)
            | WorkerResult::Installed(..)
            | WorkerResult::Action(..)
            | WorkerResult::AppAction { .. }
    )
}

fn administrator_command(program: &str) -> Result<Command, String> {
    let uid = Command::new("id")
        .arg("-u")
        .output()
        .map_err(|e| format!("Could not determine current user: {e}"))?;
    let is_root = uid.status.success() && String::from_utf8_lossy(&uid.stdout).trim() == "0";
    if is_root {
        Ok(Command::new(program))
    } else if command_exists("pkexec") {
        let mut command = Command::new("pkexec");
        command.arg(program);
        Ok(command)
    } else {
        Err("Administrator authorization is unavailable. Install pkexec and ensure a PolicyKit authentication agent is running.".into())
    }
}

fn apt_storage_estimate(package: &str, install: bool) -> String {
    let mut simulation = Command::new("apt-get");
    simulation
        .env("LC_ALL", "C")
        .args(["-s", "-o", "Debug::NoLocking=1"]);
    simulation.arg(if install { "install" } else { "remove" });
    if install {
        simulation.arg("--fix-broken");
    }
    let output = simulation.arg("--").arg(package).output();
    let Ok(output) = output else {
        return "Storage estimate unavailable".into();
    };
    if !output.status.success() {
        return "Storage estimate unavailable".into();
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut download_bytes = 0u64;
    let mut installed_kib = 0u64;
    let mut packages = 0usize;
    for line in stdout.lines().filter(|line| line.starts_with("Inst ")) {
        let mut fields = line.split_whitespace();
        let Some(name) = fields.nth(1) else {
            continue;
        };
        let Some(mut version_field) = fields.next() else {
            continue;
        };
        if version_field.starts_with('[') {
            let Some(candidate_version) = fields.next() else {
                continue;
            };
            version_field = candidate_version;
        }
        let version = version_field.trim_start_matches('(').trim_end_matches(')');
        let spec = format!("{name}={version}");
        let Ok(meta) = Command::new("apt-cache")
            .arg("show")
            .arg(&spec)
            .env("LC_ALL", "C")
            .output()
        else {
            continue;
        };
        if !meta.status.success() {
            continue;
        }
        let metadata = String::from_utf8_lossy(&meta.stdout);
        let mut size = None;
        let mut installed = None;
        for field in metadata.lines() {
            if let Some(value) = field.strip_prefix("Size: ") {
                size = value.parse::<u64>().ok();
            }
            if let Some(value) = field.strip_prefix("Installed-Size: ") {
                installed = value.parse::<u64>().ok();
            }
        }
        if let Some(value) = size {
            download_bytes = download_bytes.saturating_add(value);
        }
        if let Some(value) = installed {
            installed_kib = installed_kib.saturating_add(value);
        }
        packages += 1;
    }
    if packages == 0 {
        return if stdout.contains("already the newest version")
            || stdout.contains("is already the newest version")
        {
            "Already installed · no additional storage required".into()
        } else {
            "No additional packages planned".into()
        };
    }
    format!(
        "{} download · about {} additional disk space · {packages} package(s)",
        human_bytes(download_bytes),
        human_bytes(installed_kib.saturating_mul(1024))
    )
}

fn flatpak_storage_estimate(app_id: &str) -> String {
    let output = Command::new("flatpak")
        .env("LC_ALL", "C")
        .args(["remote-info", "--system", "flathub", app_id])
        .output();
    let Ok(output) = output else {
        return "Flatpak size estimate unavailable".into();
    };
    if !output.status.success() {
        return "Flatpak size estimate unavailable (remote metadata could not be read)".into();
    }
    let info = String::from_utf8_lossy(&output.stdout);
    let download = info
        .lines()
        .find_map(|line| line.trim().strip_prefix("Download size:"));
    let installed = info
        .lines()
        .find_map(|line| line.trim().strip_prefix("Installed size:"));
    match (download, installed) {
        (Some(download), Some(installed)) => format!(
            "{} download · {} installed (app ref; runtime dependencies may add more)",
            download.trim(),
            installed.trim()
        ),
        (Some(download), None) => format!(
            "{} download (app ref; runtime dependencies may add more)",
            download.trim()
        ),
        _ => "Flatpak size estimate unavailable".into(),
    }
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes, UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn command_exists(c: &str) -> bool {
    Command::new("sh")
        .args(["-c", "command -v \"$1\" >/dev/null 2>&1", "sh", c])
        .status()
        .is_ok_and(|s| s.success())
}
fn is_dpkg_installed(p: &str) -> bool {
    Command::new("dpkg-query")
        .args(["-W", "-f=${Status}", p])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("install ok installed"))
}
fn forward_output<R: std::io::Read>(mut reader: R, tx: Sender<String>) {
    let mut chunk = [0u8; 4096];
    let mut pending = Vec::new();
    loop {
        let count = match reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        for byte in &chunk[..count] {
            if *byte == b'\r' || *byte == b'\n' {
                let line = String::from_utf8_lossy(&pending).trim().to_owned();
                if !line.is_empty() {
                    let _ = tx.send(line);
                }
                pending.clear();
            } else {
                pending.push(*byte);
            }
        }
    }
    let line = String::from_utf8_lossy(&pending).trim().to_owned();
    if !line.is_empty() {
        let _ = tx.send(line);
    }
}

fn run_action(
    mut command: Command,
    name: &str,
    install: bool,
    tx: Sender<WorkerResult>,
    waker: Option<Waker>,
) -> Result<String, String> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    let (line_tx, line_rx) = mpsc::channel::<String>();
    let stdout_tx = line_tx.clone();
    thread::spawn(move || forward_output(stdout, stdout_tx));
    let stderr_tx = line_tx.clone();
    thread::spawn(move || forward_output(stderr, stderr_tx));
    drop(line_tx);
    let mut diagnostics = Vec::new();
    loop {
        match line_rx.recv_timeout(std::time::Duration::from_millis(120)) {
            Ok(line) => {
                if diagnostics.len() == 12 {
                    diagnostics.remove(0);
                }
                diagnostics.push(line.clone());
                let short = if line.chars().count() > 100 {
                    format!("{}…", line.chars().take(100).collect::<String>())
                } else {
                    line.clone()
                };
                let progress = line
                    .find('%')
                    .and_then(|end| {
                        let start = line[..end]
                            .rfind(|c: char| !c.is_ascii_digit())
                            .map_or(0, |i| i + 1);
                        line[start..end].parse::<f32>().ok()
                    })
                    .map(|p| (p / 100.0).clamp(0.0, 1.0))
                    .unwrap_or(0.0);
                let _ = tx.send(WorkerResult::ActionProgress(
                    format!(
                        "{} {} · {}",
                        if install { "Installing" } else { "Removing" },
                        name,
                        short
                    ),
                    progress,
                ));
                if let Some(waker) = &waker {
                    waker.wake();
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
                    if status.success() {
                        return Ok(format!(
                            "{} {name} successfully.",
                            if install { "Installed" } else { "Removed" }
                        ));
                    }
                    return Err(if diagnostics.is_empty() {
                        "Package manager exited unsuccessfully.".into()
                    } else {
                        diagnostics
                            .into_iter()
                            .rev()
                            .take(5)
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect::<Vec<_>>()
                            .join("\n")
                    });
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let status = child.wait().map_err(|error| error.to_string())?;
    if status.success() {
        Ok(format!(
            "{} {name} successfully.",
            if install { "Installed" } else { "Removed" }
        ))
    } else {
        Err(diagnostics
            .into_iter()
            .rev()
            .take(5)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n"))
    }
}
fn command_error(stderr: &[u8], fallback: &str) -> String {
    let lines: Vec<_> = String::from_utf8_lossy(stderr)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .rev()
        .take(3)
        .map(str::to_owned)
        .collect();
    if lines.is_empty() {
        fallback.into()
    } else {
        lines.into_iter().rev().collect::<Vec<_>>().join(" · ")
    }
}
fn launch_app(app: &AppEntry) -> Result<(), String> {
    if app.source == Source::Flatpak {
        let status = Command::new("flatpak")
            .args(["run", &app.id])
            .spawn()
            .map_err(|e| format!("Could not launch {}: {e}", app.name))?;
        drop(status);
        return Ok(());
    }

    let mut dirs = vec![
        std::path::PathBuf::from("/usr/share/applications"),
        std::path::PathBuf::from("/usr/local/share/applications"),
    ];
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(std::path::PathBuf::from(home).join(".local/share/applications"));
    }
    for dir in dirs {
        let Ok(files) = fs::read_dir(dir) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().is_none_or(|ext| ext != "desktop") {
                continue;
            }
            let owner = Command::new("dpkg-query")
                .args(["-S", path.to_string_lossy().as_ref()])
                .output()
                .ok()
                .filter(|out| out.status.success())
                .and_then(|out| {
                    String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .next()
                        .map(str::to_owned)
                });
            let Some(owner) = owner else { continue };
            let package = owner
                .split_once(": ")
                .map(|(p, _)| p)
                .unwrap_or("")
                .split(':')
                .next()
                .unwrap_or("");
            if package != app.id {
                continue;
            }
            Command::new("gio")
                .arg("launch")
                .arg(&path)
                .spawn()
                .map_err(|e| format!("Could not launch {}: {e}", app.name))?;
            return Ok(());
        }
    }
    Err(format!("No launch entry was found for {}.", app.name))
}

fn desktop_entry_icon(
    path: &std::path::Path,
    contents: &str,
    id: &str,
    name: &str,
) -> Option<String> {
    let main_group = contents
        .split("[Desktop Entry]")
        .nth(1)?
        .split("\n[")
        .next()
        .unwrap_or("");
    let desktop_name = path.file_stem().and_then(|v| v.to_str()).unwrap_or("");
    let exec_name = main_group
        .lines()
        .find_map(|line| line.strip_prefix("Exec="))
        .and_then(|value| value.split_whitespace().next())
        .map(|value| {
            std::path::Path::new(value.trim_matches('"'))
                .file_name()
                .and_then(|v| v.to_str())
                .unwrap_or("")
        })
        .unwrap_or("");
    let expected_name = name.to_lowercase().replace(' ', "-");
    if desktop_name.eq_ignore_ascii_case(id)
        || exec_name.eq_ignore_ascii_case(id)
        || desktop_name.eq_ignore_ascii_case(&expected_name)
    {
        main_group.lines().find_map(|line| {
            line.strip_prefix("Icon=")
                .map(|value| value.trim().to_string())
        })
    } else {
        None
    }
}

fn icon_path(id: &str, name: &str) -> Option<std::path::PathBuf> {
    let flatpak_id = match id {
        "firefox" => "org.mozilla.firefox",
        "blender" => "org.blender.Blender",
        "vlc" => "org.videolan.VLC",
        "libreoffice" => "org.libreoffice.LibreOffice",
        "gimp" => "org.gimp.GIMP",
        "obs-studio" => "com.obsproject.Studio",
        other if other.contains('.') => other,
        _ => "",
    };
    if !flatpak_id.is_empty() {
        let base = std::env::var("XDG_CACHE_HOME")
            .unwrap_or_else(|_| format!("{}/.cache", std::env::var("HOME").unwrap_or_default()));
        let dir = std::path::Path::new(&base).join("sbeam-store/icons");
        let _ = fs::create_dir_all(&dir);
        let file = dir.join(format!("{}.png", flatpak_id.replace('/', "_")));
        if !file.exists() {
            let url = format!(
                "https://dl.flathub.org/repo/appstream/x86_64/icons/128x128/{flatpak_id}.png"
            );
            let _ = Command::new("curl")
                .args(["-L", "--fail", "--silent", "--max-time", "8", "-o"])
                .arg(&file)
                .arg(url)
                .output();
        }
        if file.is_file() {
            return Some(file);
        }
    }
    let key = icon_key(id);
    let mut names = vec![
        key.to_string(),
        id.to_string(),
        name.to_lowercase().replace(' ', "-"),
    ];
    for dir in ["/usr/share/applications", "/usr/local/share/applications"] {
        if let Ok(entries) = fs::read_dir(dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "desktop") {
                    if let Ok(contents) = fs::read_to_string(&p) {
                        if let Some(icon) = desktop_entry_icon(&p, &contents, id, name) {
                            names.insert(0, icon);
                        }
                    }
                }
            }
        }
    }
    for n in names {
        if std::path::Path::new(&n).is_file() {
            return Some(n.into());
        }
        for d in [
            "/usr/share/icons/hicolor/512x512/apps",
            "/usr/share/icons/hicolor/256x256/apps",
            "/usr/share/icons/hicolor/128x128/apps",
            "/usr/share/icons/hicolor/64x64/apps",
            "/usr/share/icons/hicolor/scalable/apps",
            "/usr/share/pixmaps",
        ] {
            for ext in ["png", "svg", "xpm"] {
                let p = std::path::Path::new(d).join(format!("{n}.{ext}"));
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    let flatpak_id = match id {
        "firefox" => "org.mozilla.firefox",
        "blender" => "org.blender.Blender",
        "vlc" => "org.videolan.VLC",
        "libreoffice" => "org.libreoffice.LibreOffice",
        "gimp" => "org.gimp.GIMP",
        "obs-studio" => "com.obsproject.Studio",
        other if other.contains('.') => other,
        _ => "",
    };
    if !flatpak_id.is_empty() {
        let base = std::env::var("XDG_CACHE_HOME")
            .unwrap_or_else(|_| format!("{}/.cache", std::env::var("HOME").unwrap_or_default()));
        let dir = std::path::Path::new(&base).join("sbeam-store/icons");
        let _ = fs::create_dir_all(&dir);
        let file = dir.join(format!("{}.png", flatpak_id.replace('/', "_")));
        if !file.exists() {
            let url = format!(
                "https://dl.flathub.org/repo/appstream/x86_64/icons/128x128/{flatpak_id}.png"
            );
            let _ = Command::new("curl")
                .args(["-L", "--fail", "--silent", "--max-time", "8", "-o"])
                .arg(&file)
                .arg(url)
                .output();
        }
        if file.is_file() {
            return Some(file);
        }
    }
    None
}
fn icon_key(id: &str) -> &str {
    for key in [
        "firefox",
        "blender",
        "vlc",
        "libreoffice",
        "gimp",
        "obs-studio",
    ] {
        if id.starts_with(key) {
            return key;
        }
    }
    id
}

fn decode_image(path: &std::path::Path, size: u32) -> Option<Vec<u8>> {
    decode_image_rect(path, size, size)
}
fn decode_image_rect(path: &std::path::Path, width: u32, height: u32) -> Option<Vec<u8>> {
    let out = Command::new("convert")
        .arg(path)
        .args([
            "-auto-orient",
            "-thumbnail",
            &format!("{width}x{height}^"),
            "-gravity",
            "center",
            "-extent",
            &format!("{width}x{height}"),
            "-background",
            "none",
            "-depth",
            "8",
            "rgba:-",
        ])
        .output()
        .ok()?;
    if !out.status.success() || out.stdout.len() != (width * height * 4) as usize {
        None
    } else {
        Some(out.stdout)
    }
}
fn app_screenshots(app: &AppEntry) -> (String, String, Vec<String>) {
    let mut developer = String::new();
    let mut version = String::new();
    let mut images = Vec::new();
    for dir in ["/usr/share/metainfo", "/var/cache/swcatalog/xml"] {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().is_none_or(|x| x != "xml") {
                continue;
            }
            let Ok(xml) = fs::read_to_string(p) else {
                continue;
            };
            if !xml.to_lowercase().contains(&app.id.to_lowercase())
                && !xml.to_lowercase().contains(&app.name.to_lowercase())
            {
                continue;
            }
            let Ok(doc) = roxmltree::Document::parse(&xml) else {
                continue;
            };
            let root = doc.root_element();
            if developer.is_empty() {
                developer = root
                    .descendants()
                    .find(|n| {
                        n.has_tag_name("developer_name")
                            || (n.has_tag_name("name")
                                && n.parent().is_some_and(|p| p.has_tag_name("developer")))
                    })
                    .and_then(|n| n.text())
                    .unwrap_or("")
                    .into();
            }
            if version.is_empty() {
                version = root
                    .descendants()
                    .find(|n| n.has_tag_name("release"))
                    .and_then(|n| n.attribute("version"))
                    .unwrap_or("")
                    .into();
            }
            for n in root.descendants().filter(|n| n.has_tag_name("image")) {
                if let Some(u) = n.text() {
                    if u.starts_with("https://") {
                        images.push(u.into());
                    }
                }
            }
            if !images.is_empty() {
                break;
            }
        }
    }
    (developer, version, images)
}

fn featured() -> Vec<AppEntry> {
    [
        ("Firefox", "Fast, private web browsing", "firefox"),
        ("Blender", "Professional 3D creation suite", "blender"),
        ("VLC", "Play almost any video or audio", "vlc"),
        (
            "LibreOffice",
            "A complete open-source office suite",
            "libreoffice",
        ),
        ("GIMP", "Image editing and creative tools", "gimp"),
        (
            "OBS Studio",
            "Live streaming and screen recording",
            "obs-studio",
        ),
    ]
    .into_iter()
    .map(|(name, summary, id)| AppEntry {
        name: name.into(),
        summary: summary.into(),
        id: id.into(),
        source: Source::Apt,
        installed: is_dpkg_installed(id),
    })
    .collect()
}

fn mac_sidebar_list(ui: &mut Ui, selected: &mut usize, items: &[(Icon, &str)]) -> bool {
    let mut clicked = false;
    let width = ui.available_width();
    let old_spacing = ui.spacing;
    ui.spacing = 3.0;
    for (index, (icon, label)) in items.iter().enumerate() {
        let response = ui.allocate_response(vec2(width, 34.0), Sense::Press);
        if response.clicked {
            *selected = index;
            clicked = true;
        }
        let active = index == *selected;
        let fill = ui.surface.strong_fill_color();
        let text = ui.surface.text_color();
        let accent = ui.ctx.theme.accent;
        let body_size = ui.ctx.theme.body_size;
        let style = TextStyle::new(body_size).weight(if active {
            Weight::Semibold
        } else {
            Weight::Medium
        });
        let layout = ui.layout_text(label, &style);
        {
            let mut painter = ui.painter();
            if active {
                painter.fill(response.rect, 8.0, fill);
            } else if response.hovered {
                painter.fill(response.rect, 8.0, fill.fade(0.35));
            }
            let icon_color = if active { accent } else { text };
            painter.icon(
                vec2(response.rect.min.x + 14.0, response.rect.center().y),
                17.0,
                *icon,
                icon_color,
            );
            painter.text(
                vec2(
                    response.rect.min.x + 38.0,
                    response.rect.center().y - layout.size.y * 0.5,
                ),
                &layout,
                text,
            );
        }
        ui.focus_ring(response.id, response.rect, 8.0);
    }
    ui.spacing = old_spacing;
    clicked
}

impl App for Store {
    fn setup(&mut self, ctx: &mut Context) {
        self.refresh_installed(ctx.waker());
        for app in featured() {
            if let Some(path) = icon_path(&app.id, &app.name) {
                if let Some(rgba) = decode_image(&path, 256) {
                    let image = ctx.add_image(256, 256, rgba);
                    self.image_cache
                        .insert(icon_key(&app.id).to_string(), image);
                }
            }
        }
    }

    fn update(&mut self, ctx: &mut Context, _: &FrameInfo) {
        self.poll(ctx);
        let screen = ctx.screen;
        ctx.background().gradient(
            screen.expand(48.0),
            0.0,
            Color::hex(0xF4F5F8),
            Color::hex(0xE8EBF1),
            vec2(0.25, 1.0),
        );
        ctx.theme.dark = false;
        let waker = ctx.waker();
        // macOS App Store-style sidebar: a flush, full-height native
        // navigation column rather than a floating rounded brand card.
        let sidebar = Rect {
            min: vec2(0.0, 0.0),
            max: vec2(224.0, screen.max.y),
        };
        let main = Rect {
            min: vec2(224.0, 0.0),
            max: screen.max,
        };
        let nav = [
            (Icon::Home, "Discover"),
            (Icon::Grid, "Apps"),
            (Icon::Download, "Updates"),
        ];

        Panel::new("store-sidebar", sidebar)
            .corner(0.0)
            .padding(18.0)
            .show(ctx, |ui| {
                // Leave room for the native window controls in the titlebar.
                ui.space(34.0);
                ui.caption("BROWSE");
                let mut selected = match self.page {
                    Page::Discover => 0,
                    Page::Apps => 1,
                    Page::Installed => usize::MAX,
                    Page::Updates => 2,
                };
                if mac_sidebar_list(ui, &mut selected, &nav) {
                    self.page = match selected {
                        1 => Page::Apps,
                        2 => Page::Updates,
                        _ => Page::Discover,
                    };
                    self.query.clear();
                    self.selected = None;
                }
                ui.space(24.0);
                ui.separator();
                ui.space(16.0);
                ui.caption("LIBRARY");
                let mut library_selected = if self.page == Page::Installed {
                    0
                } else {
                    usize::MAX
                };
                if mac_sidebar_list(ui, &mut library_selected, &[(Icon::Grid, "Installed")]) {
                    self.page = Page::Installed;
                    self.query.clear();
                    self.selected = None;
                    if !self.busy && self.installed.is_empty() {
                        self.refresh_installed(waker.clone());
                    }
                }
                ui.space(24.0);
                ui.separator();
                ui.space(14.0);
                ui.caption("SOURCES");
                ui.horizontal(|ui| {
                    ui.caption(if self.apt_available {
                        "● APT"
                    } else {
                        "○ APT unavailable"
                    });
                });
                ui.caption(if self.flatpak_available {
                    "● Flathub"
                } else {
                    "○ Flatpak not installed"
                });
            });

        region(ctx, "store-main", main, |ui| {
            ui.spacing = 14.0;
            ui.padded(vec2(30.0, 22.0), |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(360.0, |ui| {
                        ui.caption("SBEAMOS APP MARKETPLACE");
                        ui.heading(match self.page {
                            Page::Discover => "Discover",
                            Page::Apps => "Explore apps",
                            Page::Installed => "Installed",
                            Page::Updates => "Updates",
                        });
                    });
                    ui.space(16.0);
                    if ui
                        .search_field(&mut self.query, "Search apps, tools and more")
                        .changed()
                    {
                        if self.query.len() >= 2 {
                            self.page = Page::Apps;
                            self.search(waker.clone());
                        } else if self.query.is_empty() {
                            self.apps = featured();
                            self.page = Page::Discover;
                        }
                    }
                });
                ui.separator();
                match self.page {
                    Page::Discover => {
                        let hero = ui.allocate(vec2(ui.available_width(), 185.0));
                        let eyebrow = ui.layout_text(
                            "FEATURED COLLECTION  ·  CREATIVE TOOLS",
                            &TextStyle::new(12.0).weight(Weight::Semibold),
                        );
                        let headline = ui.layout_text(
                            "Make something
remarkable.",
                            &TextStyle::new(31.0).weight(Weight::Bold),
                        );
                        let desc = ui.layout_text(
                            "Powerful tools for ideas that deserve to be seen.",
                            &TextStyle::new(15.0),
                        );
                        let mut p = ui.painter();
                        p.shadow(
                            hero.translate(vec2(0.0, 6.0)),
                            26.0,
                            22.0,
                            Color::black(0.10),
                        );
                        p.gradient(
                            hero,
                            24.0,
                            Color::hex(0x182B55),
                            Color::hex(0x527CB8),
                            vec2(1.0, 0.55),
                        );
                        p.text(hero.min + vec2(28.0, 27.0), &eyebrow, Color::hex(0xD7E5FF));
                        p.text(hero.min + vec2(28.0, 57.0), &headline, Color::WHITE);
                        p.text(hero.min + vec2(28.0, 151.0), &desc, Color::hex(0xE1E9F7));
                        if ui
                            .add(Button::new("Explore creative apps").prominent())
                            .clicked()
                        {
                            self.query = "blender".into();
                            self.page = Page::Apps;
                            self.search(waker.clone());
                        }
                        ui.space(8.0);
                        ui.horizontal(|ui| {
                            ui.heading("Apps we love");
                            ui.space(12.0);
                            ui.secondary("A few essentials to get you started");
                        });
                        ScrollArea::horizontal()
                            .id("featured-apps")
                            .height(245.0)
                            .show(ui, |ui| {
                                for app in self.apps.clone() {
                                    self.request_icon(&app, waker.clone());
                                    ui.vertical(174.0, |ui| {
                                        if let Some(icon) = self.image_cache.get(icon_key(&app.id))
                                        {
                                            let response = ui.image(*icon, vec2(76.0, 76.0), 16.0);
                                            if ui
                                                .interact(response.id, response.rect, Sense::Click)
                                                .clicked()
                                            {
                                                self.selected = Some(app.clone());
                                            }
                                        } else {
                                            let response = ui
                                                .allocate_response(vec2(76.0, 76.0), Sense::Click);
                                            if response.clicked() {
                                                self.selected = Some(app.clone());
                                            }
                                        }
                                        ui.space(5.0);
                                        if ui.button(&app.name).clicked() {
                                            self.selected = Some(app.clone());
                                        }
                                        ui.secondary(&app.summary);
                                        if app.installed {
                                            if ui.add(Button::new("Open").prominent()).clicked() {
                                                if let Err(error) = launch_app(&app) {
                                                    self.status = error;
                                                }
                                            }
                                        } else if ui.add(Button::new("Get").prominent()).clicked() {
                                            self.perform(app.clone(), true, waker.clone());
                                        }
                                    });
                                }
                            });
                        ui.space(8.0);
                        ui.heading("Explore categories");
                        ui.horizontal(|ui| {
                            for (label, query) in [
                                ("Creativity", "blender"),
                                ("Productivity", "libreoffice"),
                                ("Video", "vlc"),
                                ("Development", "git"),
                            ] {
                                if ui.button(label).clicked() {
                                    self.query = query.into();
                                    self.page = Page::Apps;
                                    self.search(waker.clone());
                                }
                            }
                        });
                    }
                    Page::Apps => {
                        ui.horizontal(|ui| {
                            ui.heading("Search results");
                            ui.space(12.0);
                            ui.secondary(&self.status);
                        });
                        if self.busy {
                            ui.label("Searching software sources…");
                        }
                        if self.apps.is_empty() && !self.busy {
                            ui.card(|ui| {
                                ui.heading("No apps found");
                                ui.secondary(&self.status);
                            });
                        }
                        ScrollArea::new().id("app-results").show_rows(
                            ui,
                            94.0,
                            self.apps.len(),
                            |ui, rows| {
                                for i in rows {
                                    let app = self.apps[i].clone();
                                    self.request_icon(&app, waker.clone());
                                    ui.horizontal(|ui| {
                                        if let Some(icon) = self.image_cache.get(icon_key(&app.id))
                                        {
                                            let response = ui.image(*icon, vec2(62.0, 62.0), 14.0);
                                            if ui
                                                .interact(response.id, response.rect, Sense::Click)
                                                .clicked()
                                            {
                                                self.selected = Some(app.clone());
                                            }
                                        } else {
                                            let response = ui
                                                .allocate_response(vec2(62.0, 62.0), Sense::Click);
                                            if response.clicked() {
                                                self.selected = Some(app.clone());
                                            }
                                        }
                                        ui.vertical(430.0, |ui| {
                                            ui.horizontal(|ui| {
                                                if ui.button(&app.name).clicked() {
                                                    self.selected = Some(app.clone());
                                                }
                                                if app.installed {
                                                    if ui
                                                        .add(Button::new("Open").prominent())
                                                        .clicked()
                                                    {
                                                        if let Err(error) = launch_app(&app) {
                                                            self.status = error;
                                                        }
                                                    }
                                                } else if ui
                                                    .add(Button::new("Get").prominent())
                                                    .clicked()
                                                {
                                                    self.perform(app.clone(), true, waker.clone());
                                                }
                                            });
                                            ui.secondary(&app.summary);
                                            ui.caption(&format!(
                                                "{}  ·  {}",
                                                app.source.label(),
                                                app.id
                                            ));
                                        });
                                    });
                                    ui.separator();
                                }
                            },
                        );
                    }
                    Page::Installed => {
                        ui.horizontal(|ui| {
                            ui.heading("Your apps");
                            ui.space(12.0);
                            ui.secondary(&format!("{} apps installed", self.installed.len()));
                            if ui.button("Refresh").clicked() && !self.busy {
                                self.refresh_installed(waker.clone());
                            }
                        });
                        if self.busy && self.installed.is_empty() {
                            ui.card(|ui| {
                                ui.heading("Loading installed apps…");
                                ui.secondary("Reading applications registered by APT and Flatpak.");
                            });
                        } else if self.installed.is_empty() {
                            ui.card(|ui| {
                                ui.heading("No installed apps found");
                                ui.secondary(&self.status);
                            });
                        }
                        ScrollArea::new().id("installed-apps").show_rows(
                            ui,
                            94.0,
                            self.installed.len(),
                            |ui, rows| {
                                for i in rows {
                                    let app = self.installed[i].clone();
                                    self.request_icon(&app, waker.clone());
                                    ui.horizontal(|ui| {
                                        if let Some(icon) = self.image_cache.get(icon_key(&app.id))
                                        {
                                            let response = ui.image(*icon, vec2(62.0, 62.0), 14.0);
                                            if ui
                                                .interact(response.id, response.rect, Sense::Click)
                                                .clicked()
                                            {
                                                self.selected = Some(app.clone());
                                            }
                                        } else {
                                            let response = ui
                                                .allocate_response(vec2(62.0, 62.0), Sense::Click);
                                            if response.clicked() {
                                                self.selected = Some(app.clone());
                                            }
                                        }
                                        ui.vertical(430.0, |ui| {
                                            if ui.button(&app.name).clicked() {
                                                self.selected = Some(app.clone());
                                            }
                                            ui.secondary(&app.summary);
                                            ui.caption(&format!(
                                                "{}  ·  {}",
                                                app.source.label(),
                                                app.id
                                            ));
                                        });
                                        if ui.button("Open").clicked() {
                                            if let Err(error) = launch_app(&app) {
                                                self.status = error;
                                            }
                                        }
                                    });
                                    ui.separator();
                                }
                            },
                        );
                    }
                    Page::Updates => {
                        ui.heading("Keep everything up to date");
                        ui.secondary("Updates from your system and app repositories.");
                        ui.card(|ui| {
                            ui.strong("System packages");
                            ui.secondary(
                                "Check for updates from your configured APT repositories.",
                            );
                            if ui
                                .add(Button::new("Check for updates").prominent())
                                .clicked()
                            {
                                let tx = self.tx.clone();
                                let wk = waker.clone();
                                self.busy = true;
                                thread::spawn(move || {
                                    let msg = Command::new("apt")
                                        .args(["list", "--upgradable"])
                                        .output()
                                        .map(|o| {
                                            if o.status.success() {
                                                format!(
                                                    "{} package updates available",
                                                    String::from_utf8_lossy(&o.stdout)
                                                        .lines()
                                                        .skip(1)
                                                        .count()
                                                )
                                            } else {
                                                format!(
                                                    "APT update check failed: {}",
                                                    command_error(
                                                        &o.stderr,
                                                        "apt list --upgradable failed"
                                                    )
                                                )
                                            }
                                        })
                                        .unwrap_or_else(|e| {
                                            format!("Could not check updates: {e}")
                                        });
                                    let _ = tx.send(WorkerResult::Action(msg));
                                    if let Some(w) = wk {
                                        w.wake();
                                    }
                                });
                            }
                        });
                        ui.card(|ui| {
                            ui.strong("Flatpak applications");
                            ui.secondary("Update apps installed from Flathub.");
                            if self.flatpak_available {
                                if ui
                                    .add(Button::new("Update all Flatpaks").prominent())
                                    .clicked()
                                {
                                    let tx = self.tx.clone();
                                    let wk = waker.clone();
                                    self.busy = true;
                                    thread::spawn(move || {
                                        let msg = match administrator_command("flatpak") {
                                            Ok(mut command) => {
                                                command.args([
                                                    "update",
                                                    "--system",
                                                    "--assumeyes",
                                                    "--noninteractive",
                                                    "--verbose",
                                                ]);
                                                command
                                                    .output()
                                                    .map(|o| {
                                                        if o.status.success() {
                                                            "System-wide Flatpak apps updated."
                                                                .into()
                                                        } else {
                                                            command_error(
                                                                &o.stderr,
                                                                "Flatpak update failed",
                                                            )
                                                        }
                                                    })
                                                    .unwrap_or_else(|e| e.to_string())
                                            }
                                            Err(error) => error,
                                        };
                                        let _ = tx.send(WorkerResult::Action(msg));
                                        if let Some(w) = wk {
                                            w.wake();
                                        }
                                    });
                                }
                            } else {
                                ui.secondary("Flatpak is not installed on this system.");
                            }
                        });
                    }
                }
                ui.space(12.0);
                ui.caption(&self.status);
            });
        });

        if let Some(app) = self.selected.clone() {
            self.request_icon(&app, waker.clone());
            if !self.detail_loaded {
                let (developer, version, urls) = app_screenshots(&app);
                self.detail_meta = (developer, version);
                if !self.image_cache.contains_key(icon_key(&app.id)) {
                    if let Some(path) = icon_path(&app.id, &app.name) {
                        if let Some(rgba) = decode_image(&path, 256) {
                            let img = ctx.add_image(256, 256, rgba);
                            self.image_cache.insert(icon_key(&app.id).to_string(), img);
                        }
                    }
                }
                self.gallery.clear();
                let cache =
                    std::path::PathBuf::from(std::env::var("XDG_CACHE_HOME").unwrap_or_else(
                        |_| format!("{}/.cache", std::env::var("HOME").unwrap_or_default()),
                    ))
                    .join("sbeam-store/screenshots");
                let _ = fs::create_dir_all(&cache);
                for (i, url) in urls.iter().take(4).enumerate() {
                    let file = cache.join(format!("{}-{i}.jpg", app.id.replace('/', "_")));
                    if !file.exists() {
                        let _ = Command::new("curl")
                            .args([
                                "-L",
                                "--fail",
                                "--silent",
                                "--show-error",
                                "--max-time",
                                "12",
                                "-o",
                            ])
                            .arg(&file)
                            .arg(url)
                            .output();
                    }
                    if let Some(rgba) = decode_image_rect(&file, 720, 405) {
                        self.gallery.push(ctx.add_image(720, 405, rgba));
                    }
                }
                self.detail_loaded = true;
            }
            let icon = self.image_cache.get(icon_key(&app.id)).copied();
            let mut open = true;
            sheet(ctx, Id::new("app-detail"), &mut open, 560.0, 520.0, |ui| {
                ui.horizontal(|ui| {
                    if let Some(icon) = icon {
                        ui.image(icon, vec2(112.0, 112.0), 22.0);
                    }
                    ui.vertical(340.0, |ui| {
                        ui.heading(&app.name);
                        ui.secondary(&app.summary);
                        ui.caption(&format!("{} · {}", app.source.label(), app.id));
                        if !self.detail_meta.0.is_empty() {
                            ui.caption(&format!("Developer: {}", self.detail_meta.0));
                        }
                        if !self.detail_meta.1.is_empty() {
                            ui.caption(&format!("Version: {}", self.detail_meta.1));
                        }
                    });
                });
                ui.separator();
                ui.heading("About this app");
                ui.label(
                    "Discover, install and manage software from your configured repositories.",
                );
                if !self.gallery.is_empty() {
                    ui.heading("Screenshots");
                    ScrollArea::horizontal()
                        .id("detail-gallery")
                        .height(190.0)
                        .show(ui, |ui| {
                            for image in self.gallery.iter().copied() {
                                ui.image(image, vec2(320.0, 180.0), 12.0);
                            }
                        });
                } else {
                    ui.secondary(
                        "No screenshots are published in the available AppStream metadata.",
                    );
                }
                ui.space(12.0);
                if let Some(estimate) = &self.storage_estimate {
                    ui.caption(&format!("Estimated storage: {estimate}"));
                }
                if self.busy {
                    if self.progress > 0.0 {
                        ui.add(ProgressBar::new(self.progress));
                    } else {
                        ui.spinner();
                    }
                    ui.caption(&self.status);
                    ui.space(8.0);
                }
                ui.horizontal(|ui| {
                    if app.installed {
                        if ui
                            .add(
                                Button::new(if self.busy { "Working…" } else { "Open" })
                                    .prominent(),
                            )
                            .clicked()
                            && !self.busy
                        {
                            if let Err(error) = launch_app(&app) {
                                self.status = error;
                            }
                        }
                    } else {
                        let label = if self.busy { "Installing…" } else { "Get" };
                        if ui.add(Button::new(label).prominent()).clicked() {
                            self.perform(app.clone(), true, waker.clone());
                        }
                    }
                    if ui.button("Done").clicked() {
                        self.selected = None;
                        self.detail_loaded = false;
                    }
                });
            });
            if !open {
                self.selected = None;
                self.detail_loaded = false;
            }
        }
    }
}

fn main() -> Result<(), String> {
    run(
        Options {
            title: "Sbeam Store".into(),
            size: (1240.0, 760.0),
            min_size: (860.0, 620.0),
            ..Default::default()
        },
        Store::new(),
    )
}

#[cfg(test)]
mod tests {
    use super::{WorkerResult, command_error, completes_operation, desktop_entry_icon};
    use std::path::Path;

    #[test]
    fn icon_and_progress_messages_do_not_finish_an_install_transaction() {
        assert!(!completes_operation(&WorkerResult::Icon(
            "app".into(),
            None
        )));
        assert!(!completes_operation(&WorkerResult::ActionProgress(
            "Installing".into(),
            0.5
        )));
        assert!(completes_operation(&WorkerResult::Action(
            "finished".into()
        )));
    }

    #[test]
    fn command_error_uses_fallback_for_empty_stderr() {
        assert_eq!(
            command_error(b"", "source unavailable"),
            "source unavailable"
        );
    }

    #[test]
    fn command_error_keeps_the_last_three_diagnostic_lines() {
        assert_eq!(
            command_error(
                b"one
two
three
four
",
                "fallback"
            ),
            "two · three · four"
        );
    }

    #[test]
    fn chromium_does_not_match_a_claude_comment_mentioning_chromium() {
        let claude = "[Desktop Entry]\nName=Claude\nExec=claude-desktop %U\nIcon=claude-desktop\n# Chromium derives this WM_CLASS\n";
        assert_eq!(
            desktop_entry_icon(
                Path::new("com.anthropic.Claude.desktop"),
                claude,
                "chromium",
                "Chromium Web Browser"
            ),
            None
        );
    }

    #[test]
    fn chromium_matches_its_own_desktop_entry_icon() {
        let chromium = "[Desktop Entry]\nName=Chromium Web Browser\nExec=/usr/bin/chromium %U\nIcon=chromium\n";
        assert_eq!(
            desktop_entry_icon(
                Path::new("chromium.desktop"),
                chromium,
                "chromium",
                "Chromium Web Browser"
            )
            .as_deref(),
            Some("chromium")
        );
    }
}
