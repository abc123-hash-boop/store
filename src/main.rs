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
    covers: Vec<ImageId>,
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
            covers: Vec::new(),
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
        self.covers = (0..12)
            .map(|i| {
                let size = 320u32;
                let mut pixels = Vec::with_capacity((size * size * 4) as usize);
                let palettes = [
                    ([0.18, 0.36, 0.78], [0.50, 0.76, 0.98]),
                    ([0.94, 0.42, 0.18], [0.98, 0.72, 0.30]),
                    ([0.20, 0.55, 0.46], [0.60, 0.82, 0.63]),
                    ([0.38, 0.28, 0.72], [0.78, 0.52, 0.78]),
                    ([0.10, 0.48, 0.72], [0.32, 0.78, 0.82]),
                    ([0.72, 0.25, 0.38], [0.96, 0.62, 0.52]),
                ];
                let (a, b) = palettes[i % palettes.len()];
                for y in 0..size {
                    for x in 0..size {
                        let nx = x as f32 / size as f32;
                        let ny = y as f32 / size as f32;
                        let wave = ((nx * 7.0 + ny * 4.0 + i as f32).sin() * 0.5 + 0.5) * 0.28;
                        let glow = (1.0
                            - (((nx - 0.68).powi(2) + (ny - 0.28).powi(2)).sqrt() * 1.45))
                            .clamp(0.0, 1.0)
                            * 0.28;
                        for c in 0..3 {
                            let v = (a[c] * (1.0 - ny) + b[c] * ny + wave * 0.18 + glow * 0.22)
                                .clamp(0.0, 1.0);
                            pixels.push((v * 255.0) as u8);
                        }
                        pixels.push(255);
                    }
                }
                ctx.add_image(size, size, pixels)
            })
            .collect();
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
        let sidebar = Rect {
            min: vec2(12.0, 12.0),
            max: vec2(208.0, screen.max.y - 12.0),
        };
        let main = Rect {
            min: vec2(220.0, 0.0),
            max: screen.max,
        };
        let nav = [
            (Icon::Home, "Discover"),
            (Icon::Grid, "Apps"),
            (Icon::Download, "Updates"),
        ];

        Panel::new("store-sidebar", sidebar)
            .corner(24.0)
            .padding(14.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.heading("Sbeam");
                    ui.strong("Store");
                });
                ui.space(24.0);
                ui.caption("EXPLORE");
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
                    self.selected = None;
                }
                ui.space(22.0);
                ui.caption("LIBRARY");
                if ui.button("Installed apps").clicked() {
                    self.page = Page::Apps;
                    self.query.clear();
                    self.apps = self.installed.clone();
                }
                ui.space(22.0);
                ui.separator();
                ui.space(8.0);
                ui.caption("SOFTWARE SOURCES");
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
                ui.space(8.0);
                ui.secondary("A home for great desktop apps.");
            });

        region(ctx, "store-main", main, |ui| {
            ui.spacing = 14.0;
            ui.padded(vec2(30.0, 22.0), |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(360.0, |ui| {
                        ui.caption("SBEAMOS APP MARKETPLACE");
                        ui.heading(match self.page { Page::Discover => "Discover", Page::Apps => "Explore apps", Page::Updates => "Updates" });
                    });
                    ui.space(16.0);
                    if ui.search_field(&mut self.query, "Search apps, tools and more").changed() {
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
                        let eyebrow = ui.layout_text("FEATURED COLLECTION  ·  CREATIVE TOOLS", &TextStyle::new(12.0).weight(Weight::Semibold));
                        let headline = ui.layout_text("Make something\nremarkable.", &TextStyle::new(31.0).weight(Weight::Bold));
                        let desc = ui.layout_text("Powerful tools for ideas that deserve to be seen.", &TextStyle::new(15.0));
                        let mut p = ui.painter();
                        p.shadow(hero.translate(vec2(0.0, 6.0)), 26.0, 22.0, Color::black(0.10));
                        p.gradient(hero, 24.0, Color::hex(0x182B55), Color::hex(0x527CB8), vec2(1.0, 0.55));
                        p.text(hero.min + vec2(28.0, 27.0), &eyebrow, Color::hex(0xD7E5FF));
                        p.text(hero.min + vec2(28.0, 57.0), &headline, Color::WHITE);
                        p.text(hero.min + vec2(28.0, 151.0), &desc, Color::hex(0xE1E9F7));
                        if ui.add(Button::new("Explore creative apps").prominent()).clicked() {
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
                        ScrollArea::horizontal().id("featured-apps").height(205.0).show(ui, |ui| {
                            for (i, app) in featured().iter().enumerate() {
                                ui.vertical(174.0, |ui| {
                                    let cover = self.covers.get(i % self.covers.len().max(1)).copied().unwrap_or_default();
                                    ui.image(cover, vec2(148.0, 94.0), 18.0);
                                    ui.space(5.0);
                                    ui.strong(&app.name);
                                    ui.secondary(&app.summary);
                                    if ui.button(if app.installed { "Details" } else { "Get" }).clicked() {
                                        self.selected = Some(app.clone());
                                    }
                                });
                            }
                        });
                        ui.space(8.0);
                        ui.heading("Explore categories");
                        ui.horizontal(|ui| {
                            for (label, query) in [("Creativity", "blender"), ("Productivity", "libreoffice"), ("Video", "vlc"), ("Development", "git")] {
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
                            ui.heading(if self.query.is_empty() { "Popular apps" } else { "Search results" });
                            ui.space(12.0);
                            ui.secondary(&self.status);
                        });
                        if self.busy { ui.label("Searching software sources…"); }
                        if self.apps.is_empty() && !self.busy {
                            ui.card(|ui| {
                                ui.heading("No apps found");
                                ui.secondary("Try another search, or check that your software sources are available.");
                            });
                        }
                        ScrollArea::new().id("app-results").show_rows(ui, 94.0, self.apps.len(), |ui, rows| {
                            for i in rows {
                                let app = self.apps[i].clone();
                                ui.horizontal(|ui| {
                                    let cover = self.covers.get(i % self.covers.len().max(1)).copied().unwrap_or_default();
                                    ui.image(cover, vec2(62.0, 62.0), 14.0);
                                    ui.vertical(340.0, |ui| {
                                        ui.strong(&app.name);
                                        ui.secondary(&app.summary);
                                        ui.caption(&format!("{}  ·  {}", app.source.label(), app.id));
                                    });
                                    if ui.button(if app.installed { "Open details" } else { "Get" }).clicked() {
                                        self.selected = Some(app);
                                    }
                                });
                                ui.separator();
                            }
                        });
                    }
                    Page::Updates => {
                        ui.heading("Keep everything up to date");
                        ui.secondary("Updates from your system and app repositories.");
                        ui.card(|ui| {
                            ui.strong("System packages");
                            ui.secondary("Check for updates from your configured APT repositories.");
                            if ui.add(Button::new("Check for updates").prominent()).clicked() {
                                let tx = self.tx.clone();
                                let wk = waker.clone();
                                self.busy = true;
                                thread::spawn(move || {
                                    let msg = Command::new("apt").args(["list", "--upgradable"]).output()
                                        .map(|o| format!("{} package updates available", String::from_utf8_lossy(&o.stdout).lines().skip(1).count()))
                                        .unwrap_or_else(|e| format!("Could not check updates: {e}"));
                                    let _ = tx.send(WorkerResult::Action(msg));
                                    if let Some(w) = wk { w.wake(); }
                                });
                            }
                        });
                        ui.card(|ui| {
                            ui.strong("Flatpak applications");
                            ui.secondary("Update apps installed from Flathub.");
                            if self.flatpak_available {
                                if ui.add(Button::new("Update all Flatpaks").prominent()).clicked() {
                                    let tx = self.tx.clone();
                                    let wk = waker.clone();
                                    self.busy = true;
                                    thread::spawn(move || {
                                        let msg = Command::new("flatpak").args(["update", "--user", "-y"]).output()
                                            .map(|o| if o.status.success() { "Flatpak apps updated.".into() } else { String::from_utf8_lossy(&o.stderr).into_owned() })
                                            .unwrap_or_else(|e| e.to_string());
                                        let _ = tx.send(WorkerResult::Action(msg));
                                        if let Some(w) = wk { w.wake(); }
                                    });
                                }
                            } else { ui.secondary("Flatpak is not installed on this system."); }
                        });
                    }
                }
                ui.space(12.0);
                ui.caption(&self.status);
            });
        });

        if let Some(app) = self.selected.clone() {
            let mut open = true;
            sheet(ctx, Id::new("app-detail"), &mut open, 520.0, 410.0, |ui| {
                let cover = self.covers.first().copied().unwrap_or_default();
                ui.horizontal(|ui| {
                    ui.image(cover, vec2(112.0, 112.0), 22.0);
                    ui.vertical(300.0, |ui| {
                        ui.heading(&app.name);
                        ui.secondary(&app.summary);
                        ui.caption(&format!("{} · {}", app.source.label(), app.id));
                    });
                });
                ui.separator();
                ui.heading("About this app");
                ui.label(
                    "Discover, install and manage software from your configured repositories.",
                );
                ui.space(12.0);
                ui.horizontal(|ui| {
                    if app.installed {
                        if ui.add(Button::new("Uninstall")).clicked() {
                            self.perform(app.clone(), false, waker.clone());
                            self.selected = None;
                        }
                    } else if ui.add(Button::new("Get").prominent()).clicked() {
                        self.perform(app.clone(), true, waker.clone());
                        self.selected = None;
                    }
                    if ui.button("Done").clicked() {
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
            size: (1240.0, 760.0),
            min_size: (860.0, 620.0),
            ..Default::default()
        },
        Store::new(),
    )
}
