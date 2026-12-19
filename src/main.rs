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
    Search(u64, Vec<AppEntry>),
    Installed(Vec<AppEntry>),
    Action(String),
}

struct Store {
    page: Page,
    query: String,
    apps: Vec<AppEntry>,
    installed: Vec<AppEntry>,
    selected: Option<AppEntry>,
    status: String,
    busy: bool,
    search_generation: u64,
    tx: Sender<WorkerResult>,
    rx: Receiver<WorkerResult>,
    flatpak_available: bool,
    apt_available: bool,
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
            search_generation: 0,
            tx,
            rx,
            flatpak_available: command_exists("flatpak"),
            apt_available: command_exists("apt-cache") && command_exists("apt-get"),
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
                if let Ok(out) = Command::new("flatpak")
                    .args(["list", "--app", "--columns=application,name,description"])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .output()
                {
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
            }
            entries.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            let _ = tx.send(WorkerResult::Installed(entries));
            if let Some(w) = waker {
                w.wake();
            }
        });
    }
    fn search(&mut self, waker: Option<Waker>) {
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
            if command_exists("apt-cache") {
                if let Ok(out) = Command::new("apt-cache")
                    .args(["search", "--names-only", &query])
                    .output()
                {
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
            }
            if flatpak {
                if let Ok(out) = Command::new("flatpak")
                    .args([
                        "remote-ls",
                        "--app",
                        "--columns=application,name,description",
                        "flathub",
                    ])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .output()
                {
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
            }
            results.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            results.dedup_by(|a, b| a.id == b.id && a.source == b.source);
            let _ = tx.send(WorkerResult::Search(generation, results));
            if let Some(w) = waker {
                w.wake();
            }
        });
    }
    fn perform(&mut self, app: AppEntry, install: bool, waker: Option<Waker>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.status = format!(
            "{} {}…",
            if install { "Installing" } else { "Removing" },
            app.name
        );
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = match app.source {
                Source::Apt => {
                    if !command_exists("pkexec") {
                        Err("Administrator authorization (pkexec) is not installed.".into())
                    } else {
                        let mut c = Command::new("pkexec");
                        c.arg("apt-get")
                            .arg(if install { "install" } else { "remove" })
                            .arg("-y")
                            .arg("--")
                            .arg(&app.id);
                        run_action(c, &app.name, install)
                    }
                }
                Source::Flatpak => {
                    if !command_exists("flatpak") {
                        Err("Flatpak is not installed.".into())
                    } else {
                        let mut c = Command::new("flatpak");
                        if install {
                            c.args(["install", "--user", "-y", "flathub", &app.id]);
                        } else {
                            c.args(["uninstall", "--user", "-y", &app.id]);
                        }
                        run_action(c, &app.name, install)
                    }
                }
            };
            let msg = result.unwrap_or_else(|e| format!("Operation failed: {e}"));
            let _ = tx.send(WorkerResult::Action(msg));
            if let Some(w) = waker {
                w.wake();
            }
        });
    }
    fn poll(&mut self, ctx: &mut Context) {
        while let Ok(result) = self.rx.try_recv() {
            self.busy = false;
            match result {
                WorkerResult::Search(generation, a) => {
                    if generation != self.search_generation {
                        continue;
                    }
                    self.apps = a;
                    self.status = format!("{} results", self.apps.len());
                }
                WorkerResult::Installed(a) => {
                    self.installed = a;
                    self.status = format!("{} installed packages detected", self.installed.len());
                }
                WorkerResult::Action(m) => {
                    self.status = m.clone();
                    ctx.toast(Some(Icon::Info), m);
                    self.refresh_installed(ctx.waker());
                }
            }
        }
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
fn run_action(mut c: Command, name: &str, install: bool) -> Result<String, String> {
    let o = c
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| e.to_string())?;
    if o.status.success() {
        Ok(format!(
            "{} {name} successfully.",
            if install { "Installed" } else { "Removed" }
        ))
    } else {
        let lines: Vec<_> = String::from_utf8_lossy(&o.stderr)
            .lines()
            .rev()
            .take(5)
            .map(str::to_owned)
            .collect();
        Err(lines.into_iter().rev().collect::<Vec<_>>().join("\n"))
    }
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

impl App for Store {
    fn setup(&mut self, ctx: &mut Context) {
        self.refresh_installed(ctx.waker());
    }
    fn update(&mut self, ctx: &mut Context, _: &FrameInfo) {
        self.poll(ctx);
        let screen = ctx.screen;
        ctx.background().gradient(
            screen.expand(90.0),
            0.0,
            Color::rgb(0.72, 0.81, 0.93),
            Color::rgb(0.91, 0.94, 0.98),
            vec2(0.4, 1.0),
        );
        let waker = ctx.waker();
        let sidebar = rect(14.0, 14.0, 166.0, screen.height() - 28.0);
        let content = Rect {
            min: vec2(sidebar.max.x + 18.0, 0.0),
            max: screen.max,
        };
        let nav = [
            (Icon::Home, "Discover"),
            (Icon::Grid, "Apps"),
            (Icon::Download, "Updates"),
        ];

        region(
            ctx,
            "store-content",
            content.shrink2(vec2(16.0, 16.0)),
            |ui| {
                ui.spacing = 12.0;
                ui.heading(match self.page {
                    Page::Discover => "Discover",
                    Page::Apps => "Explore Apps",
                    Page::Updates => "Updates",
                });
                ui.secondary("Great apps for your SbeamOS desktop");
                if ui
                    .search_field(&mut self.query, "Search apps and tools")
                    .changed()
                {
                    if self.query.len() >= 2 {
                        self.page = Page::Apps;
                        self.search(waker.clone());
                    } else if self.query.is_empty() {
                        self.apps = featured();
                    }
                }
                ui.separator();
                match self.page {
                    Page::Discover => {
                        ui.card(|ui| {
                            ui.caption("EDITOR'S PICK");
                            ui.heading("Create without limits.");
                            ui.label("Discover powerful creative tools for your desktop.");
                            if ui.prominent_button("Explore creative apps").clicked() {
                                self.query = "blender".into();
                                self.search(waker.clone());
                                self.page = Page::Apps;
                            }
                            ui.separator();
                            ui.strong("BLENDER · 3D STUDIO");
                            ui.secondary("Model · Animate · Render");
                            if ui.button("View Blender").clicked() {
                                self.selected = featured().into_iter().find(|a| a.id == "blender");
                            }
                        });
                        ui.subheading("Essential apps");
                        ScrollArea::horizontal()
                            .id("featured")
                            .height(172.0)
                            .show(ui, |ui| {
                                for app in featured() {
                                    ui.vertical(180.0, |ui| {
                                        ui.card(|ui| {
                                            ui.strong(&app.name);
                                            ui.caption(&app.summary);
                                            ui.space(6.0);
                                            if ui
                                                .button(if app.installed {
                                                    "Details"
                                                } else {
                                                    "Get"
                                                })
                                                .clicked()
                                            {
                                                self.selected = Some(app.clone());
                                            }
                                        });
                                    });
                                }
                            });
                        ui.subheading("Browse by category");
                        ui.horizontal(|ui| {
                            for (label, q) in [
                                ("Creativity", "gimp"),
                                ("Development", "git"),
                                ("Productivity", "libreoffice"),
                                ("Video", "vlc"),
                            ] {
                                if ui.button(label).clicked() {
                                    self.query = q.into();
                                    self.search(waker.clone());
                                    self.page = Page::Apps;
                                }
                            }
                        });
                    }
                    Page::Apps => {
                        ui.subheading(if self.query.is_empty() {
                            "Popular applications"
                        } else {
                            "Search results"
                        });
                        if self.busy {
                            ui.label("Working…");
                        }
                        if self.apps.is_empty() && !self.busy {
                            ui.secondary("No matching applications. Check your software sources and try again.");
                        }
                        ScrollArea::new().id("app-results").show_rows(
                            ui,
                            74.0,
                            self.apps.len(),
                            |ui, range| {
                                for i in range {
                                    let app = self.apps[i].clone();
                                    ui.horizontal(|ui| {
                                        ui.vertical(320.0, |ui| {
                                            ui.strong(&app.name);
                                            ui.secondary(&app.summary);
                                            ui.caption(&format!(
                                                "{} · {}",
                                                app.source.label(),
                                                app.id
                                            ));
                                        });
                                        if ui
                                            .button(if app.installed { "Installed" } else { "Get" })
                                            .clicked()
                                        {
                                            self.selected = Some(app);
                                        }
                                    });
                                    ui.separator();
                                }
                            },
                        );
                    }
                    Page::Updates => {
                        ui.subheading("Keep your apps up to date");
                        ui.card(|ui| {
                            ui.strong("System software");
                            ui.label("APT updates are managed by the system package manager.");
                            if ui.prominent_button("Check for updates").clicked() {
                                let tx = self.tx.clone();
                                let wk = waker.clone();
                                self.busy = true;
                                self.status = "Checking for updates…".into();
                                thread::spawn(move || {
                                    let msg = Command::new("apt")
                                        .args(["list", "--upgradable"])
                                        .output()
                                        .map(|o| {
                                            format!(
                                                "{} package updates available",
                                                String::from_utf8_lossy(&o.stdout)
                                                    .lines()
                                                    .skip(1)
                                                    .count()
                                            )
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
                            ui.label("Update Flatpak apps independently from system packages.");
                            if self.flatpak_available {
                                if ui.button("Update all Flatpaks").clicked() {
                                    let tx = self.tx.clone();
                                    let wk = waker.clone();
                                    self.busy = true;
                                    thread::spawn(move || {
                                        let msg = Command::new("flatpak")
                                            .args(["update", "--user", "-y"])
                                            .output()
                                            .map(|o| {
                                                if o.status.success() {
                                                    "Flatpak apps updated.".into()
                                                } else {
                                                    String::from_utf8_lossy(&o.stderr).into_owned()
                                                }
                                            })
                                            .unwrap_or_else(|e| e.to_string());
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
                ui.space(10.0);
                ui.caption(&self.status);
                ui.horizontal(|ui| {
                    ui.caption(if self.apt_available {
                        "APT source available"
                    } else {
                        "APT unavailable"
                    });
                    ui.caption(if self.flatpak_available {
                        "Flathub backend available"
                    } else {
                        "Flatpak not installed"
                    });
                });
            },
        );

        Panel::new("store-sidebar", sidebar)
            .padding(16.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.heading("Sbeam");
                    ui.subheading("Store");
                });
                ui.space(18.0);
                let mut selected = match self.page {
                    Page::Discover => 0,
                    Page::Apps => 1,
                    Page::Updates => 2,
                };
                if nav_list(ui, &mut selected, &nav) {
                    self.page = match selected {
                        1 => Page::Apps,
                        2 => Page::Updates,
                        _ => Page::Discover,
                    };
                }
                ui.separator();
                ui.caption("LIBRARY");
                if ui.button("Installed apps").clicked() {
                    self.page = Page::Apps;
                    self.query.clear();
                    self.apps = self.installed.iter().take(100).cloned().collect();
                }
                ui.space(12.0);
                ui.caption("SBEAMOS");
                ui.secondary("APT + Flatpak");
                ui.secondary("One place for your apps");
            });

        if let Some(app) = self.selected.clone() {
            let mut open = true;
            sheet(ctx, Id::new("app-detail"), &mut open, 470.0, 340.0, |ui| {
                ui.heading(&app.name);
                ui.secondary(&app.summary);
                ui.caption(&format!("{} · {}", app.source.label(), app.id));
                ui.separator();
                ui.label("Package metadata is provided by the selected software source.");
                ui.space(12.0);
                ui.horizontal(|ui| {
                    if app.installed {
                        if ui.button("Uninstall").clicked() {
                            self.perform(app.clone(), false, waker.clone());
                            self.selected = None;
                        }
                    } else if ui.prominent_button("Get").clicked() {
                        self.perform(app.clone(), true, waker.clone());
                        self.selected = None;
                    }
                    if ui.button("Close").clicked() {
                        self.selected = None;
                    }
                });
            });
            if !open {
                self.selected = None;
            }
        }
    }
}
fn main() -> Result<(), String> {
    run(
        Options {
            title: "Sbeam Store".into(),
            size: (1180.0, 790.0),
            min_size: (620.0, 360.0),
            ..Default::default()
        },
        Store::new(),
    )
}
