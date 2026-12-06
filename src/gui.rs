//! Eraseium desktop app. Build: cargo build --release --features gui
#![windows_subsystem = "windows"] // no console window behind the GUI

use eframe::egui::{
    self, vec2, Align, Align2, Button, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Layout, Margin,
    RichText, Sense, Stroke, TextStyle, Ui,
};
use eraseium::{shred_path_cb, tree_stats, Event, Group, Method, SPECS};
use std::collections::BTreeMap;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

// ---- palette ----------------------------------------------------------------------------
const BG: Color32 = Color32::from_rgb(0x13, 0x14, 0x16);
const CARD: Color32 = Color32::from_rgb(0x1B, 0x1C, 0x1F);
const CARD_HI: Color32 = Color32::from_rgb(0x25, 0x27, 0x2B);
const BORDER: Color32 = Color32::from_rgb(0x34, 0x36, 0x3B);
const TEXT: Color32 = Color32::from_rgb(0xF2, 0xF3, 0xF5);
const DIM: Color32 = Color32::from_rgb(0x8E, 0x91, 0x99);
const ACCENT: Color32 = Color32::from_rgb(0xE8, 0x45, 0x3C); // red: the only accent
const ACCENT_DIM: Color32 = Color32::from_rgb(0x2C, 0x2E, 0x33);
const AMBER: Color32 = Color32::from_rgb(0xF2, 0xB1, 0x34);
const DANGER: Color32 = Color32::from_rgb(0xE5, 0x48, 0x4D);
const OK: Color32 = Color32::from_rgb(0x6F, 0xCF, 0x97);
const TRACK: Color32 = Color32::from_rgb(0x0D, 0x0E, 0x10);

// ---- state ------------------------------------------------------------------------------
struct Item {
    path: PathBuf,
    /// (files, bytes), counted on a thread: walking a big folder on the UI thread freezes the window
    stats: Arc<OnceLock<(u64, u64)>>,
    /// looked up once when added: the list is redrawn every frame
    is_dir: bool,
}

impl Item {
    fn stats(&self) -> (u64, u64) {
        self.stats.get().copied().unwrap_or_default()
    }
}

/// One file currently being overwritten.
struct Active {
    pass: usize,
    passes: usize,
    done: u64,
    len: u64,
    verifying: bool,
}

#[derive(Default)]
struct Progress {
    running: bool,
    finished: bool,
    method: Option<Method>,
    total_files: u64,
    total_bytes: u64,
    done_files: u64,
    done_bytes: u64,
    failed: u64,
    active: BTreeMap<String, Active>,
    log: Vec<(bool, String)>,
    started: Option<Instant>,
    elapsed: Duration,
}

struct App {
    items: Vec<Item>,
    method: Method,
    understood: bool,
    /// shut the PC down (60 s warning, cancellable) when a run ends without errors
    shutdown_when_done: bool,
    /// after a clean run: stop Explorer, shred its thumbnail cache, restart it
    clear_thumbs: bool,
    shutdown_at: Option<Instant>,
    /// while a job runs, minimizing or closing sends the window to the tray instead of quitting
    hide_to_tray: bool,
    _tray: Option<tray_icon::TrayIcon>,
    progress: Arc<Mutex<Progress>>,
    logo: Option<egui::TextureHandle>,
    themed: bool,
    /// debug builds only: ERASEIUM_AUTOSTART=<method id> starts shredding right away (for screenshots)
    autostart: Option<Method>,
}

// ---- helpers ----------------------------------------------------------------------------
fn short_title(m: Method) -> &'static str {
    match m {
        Method::Nist => "NIST 800-88",
        Method::Special => "Eraseium Special",
        Method::Dod => "DoD 3-pass",
        Method::Gutmann => "Gutmann 35",
        _ => m.spec().title,
    }
}

fn human(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let (mut v, mut i) = (b as f64, 0);
    while v >= 1024.0 && i < 4 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{b} B") } else { format!("{v:.1} {}", U[i]) }
}

fn secs(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 { format!("{}h {:02}m", s / 3600, s % 3600 / 60) } else { format!("{}m {:02}s", s / 60, s % 60) }
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// Flat progress bar.
fn bar(ui: &mut Ui, frac: f32, h: f32, col: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let r = CornerRadius::same((h / 2.0) as u8);
    ui.painter().rect_filled(rect, r, TRACK);
    let w = (rect.width() * frac.clamp(0.0, 1.0)).max(h);
    ui.painter().rect_filled(egui::Rect::from_min_size(rect.min, vec2(w, h)), r, col);
}

/// Solid main-action button.
fn cta(ui: &mut Ui, text: &str, enabled: bool) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(15.5), Color32::WHITE);
    let (rect, resp) = ui.allocate_exact_size(vec2((galley.size().x + 44.0).max(150.0), 40.0), if enabled { Sense::click() } else { Sense::hover() });
    let t = ui.ctx().animate_bool_with_time(resp.id, enabled && resp.hovered(), 0.1);
    ui.painter().rect_filled(rect, CornerRadius::same(6), if enabled { mix(ACCENT, Color32::WHITE, 0.12 * t) } else { CARD_HI });
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, FontId::proportional(15.5), if enabled { Color32::WHITE } else { DIM });
    resp.on_hover_cursor(if enabled { egui::CursorIcon::PointingHand } else { egui::CursorIcon::NotAllowed })
}

fn step(ui: &mut Ui, n: u32, title: &str, hint: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("{n}. {title}")).size(16.0).strong());
        ui.label(RichText::new(hint).size(13.0).color(DIM));
    });
}

fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

fn section(ui: &mut Ui, title: &str) {
    ui.label(RichText::new(title).size(13.0).color(DIM).strong());
    ui.add_space(4.0);
}

fn chip(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(12.5).color(fg));
        });
}

fn ghost(text: &str) -> Button<'static> {
    Button::new(RichText::new(text.to_string()).size(14.0).color(TEXT))
        .fill(CARD_HI)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(6))
        .min_size(vec2(0.0, 34.0))
}

fn apply_theme(ctx: &egui::Context) {
    // Use the system UI font when it exists; the bundled font is the fallback.
    let mut fonts = FontDefinitions::default();
    for (name, file) in [("ui", r"C:\Windows\Fonts\segoeui.ttf"), ("ui-bold", r"C:\Windows\Fonts\segoeuib.ttf")] {
        if let Ok(bytes) = std::fs::read(file) {
            fonts.font_data.insert(name.into(), Arc::new(FontData::from_owned(bytes)));
            if name == "ui" {
                fonts.families.entry(FontFamily::Proportional).or_default().insert(0, name.into());
            }
        }
    }
    ctx.set_fonts(fonts);

    let mut st = (*ctx.global_style()).clone();
    st.text_styles = [
        (TextStyle::Heading, FontId::new(26.0, FontFamily::Proportional)),
        (TextStyle::Body, FontId::new(15.0, FontFamily::Proportional)),
        (TextStyle::Button, FontId::new(15.0, FontFamily::Proportional)),
        (TextStyle::Small, FontId::new(12.5, FontFamily::Proportional)),
        (TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
    ]
    .into();
    st.spacing.item_spacing = vec2(10.0, 10.0);
    st.spacing.button_padding = vec2(14.0, 7.0);
    let v = &mut st.visuals;
    v.dark_mode = true;
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.extreme_bg_color = TRACK;
    v.override_text_color = Some(TEXT);
    v.selection.bg_fill = ACCENT_DIM;
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.hyperlink_color = ACCENT;
    v.window_corner_radius = CornerRadius::same(8);
    v.menu_corner_radius = CornerRadius::same(6);
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.corner_radius = CornerRadius::same(6);
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    v.widgets.inactive.bg_fill = CARD_HI;
    v.widgets.inactive.weak_bg_fill = CARD_HI;
    v.widgets.hovered.bg_fill = Color32::from_rgb(0x2F, 0x31, 0x36);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x2F, 0x31, 0x36);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
    ctx.set_global_style(st);
}

// ---- worker -----------------------------------------------------------------------------
impl App {
    fn add_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        let mut todo = vec![];
        for p in paths {
            if self.items.iter().any(|i| i.path == p) {
                continue;
            }
            let stats = Arc::new(OnceLock::new());
            todo.push((stats.clone(), p.clone()));
            self.items.push(Item { is_dir: p.is_dir(), path: p, stats });
        }
        // one thread per drop, not per item: dropping 10,000 files must not start 10,000 threads
        std::thread::spawn(move || {
            for (s, p) in todo {
                let _ = s.set(tree_stats(&p));
            }
        });
    }

    fn start(&mut self, ctx: egui::Context) {
        eraseium::CANCEL.store(false, Ordering::Relaxed);
        let (items, method, clear_thumbs) = (std::mem::take(&mut self.items), self.method, self.clear_thumbs);
        self.understood = false;
        *self.progress.lock().unwrap() = Progress {
            running: true,
            method: Some(method),
            started: Some(Instant::now()),
            ..Default::default()
        };
        let pr = self.progress.clone();
        std::thread::spawn(move || {
            let _awake = eraseium::power::KeepAwake::new(); // released when this thread ends
            // an item still being counted is counted here, off the UI thread
            let totals = items.iter().map(|i| i.stats.get().copied().unwrap_or_else(|| tree_stats(&i.path)));
            let (files, bytes) = totals.fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
            {
                let mut g = pr.lock().unwrap();
                g.total_files = files;
                g.total_bytes = bytes;
            }
            for it in &items {
                if eraseium::CANCEL.load(Ordering::Relaxed) {
                    break;
                }
                let errs = shred_path_cb(&it.path, method, &|ev| {
                    let mut g = pr.lock().unwrap();
                    match ev {
                        Event::Pass { path, pass, passes, done, len } => {
                            g.active.insert(path.display().to_string(), Active { pass: *pass, passes: *passes, done: *done, len: *len, verifying: false });
                        }
                        Event::Verify { path, done, len } => {
                            let e = g.active.entry(path.display().to_string()).or_insert(Active { pass: 0, passes: 0, done: 0, len: *len, verifying: true });
                            e.verifying = true;
                            e.done = *done;
                            e.len = *len;
                        }
                        Event::Done { path, result } => {
                            let name = path.display().to_string();
                            if let Some(a) = g.active.remove(&name) {
                                g.done_bytes += a.len;
                            }
                            g.done_files += 1;
                            match result {
                                Ok(()) => g.log.push((true, name)),
                                Err(e) => {
                                    g.failed += 1;
                                    g.log.push((false, format!("{name}: {e}")));
                                }
                            }
                        }
                    }
                });
                // failures not tied to a file (protected path, folder not empty...)
                let mut g = pr.lock().unwrap();
                for (path, e) in errs {
                    // a file still there already got its own Done event (no log search under this lock)
                    if path.is_file() {
                        continue;
                    }
                    g.failed += 1;
                    g.log.push((false, format!("{}: {e}", path.display())));
                }
            }
            if clear_thumbs && !eraseium::CANCEL.load(Ordering::Relaxed) && pr.lock().unwrap().failed == 0 {
                pr.lock().unwrap().active.clear();
                let (ok, bad) = eraseium::traces::clean_thumbnails_restart_explorer();
                pr.lock().unwrap().log.push((bad == 0, format!("thumbnail cache: {ok} file(s) shredded{}", if bad > 0 { format!(", {bad} still locked") } else { String::new() })));
            }
            let mut g = pr.lock().unwrap();
            g.running = false;
            g.finished = true;
            g.active.clear();
            g.elapsed = g.started.map(|s| s.elapsed()).unwrap_or_default();
            ctx.request_repaint();
        });
    }
}

// ---- screens ----------------------------------------------------------------------------
impl App {
    fn header(&mut self, ui: &mut Ui) {
        let (right, top) = (ui.max_rect().right(), ui.cursor().top());
        let tag = egui::Rect::from_min_size(egui::pos2(right - 62.0, top + 8.0), vec2(62.0, 24.0));
        ui.painter().rect_filled(tag, CornerRadius::same(4), CARD_HI);
        ui.painter().text(tag.center(), Align2::CENTER_CENTER, concat!("v", env!("CARGO_PKG_VERSION")), FontId::proportional(12.5), DIM);
        ui.horizontal(|ui| {
            if let Some(t) = &self.logo {
                ui.add(egui::Image::new(egui::load::SizedTexture::new(t.id(), vec2(46.0, 46.0))));
            }
            ui.vertical(|ui| {
                ui.add_space(2.0);
                ui.label(RichText::new("Eraseium").size(24.0).strong());
                ui.label(RichText::new("Overwrite files so they cannot be recovered").size(13.5).color(DIM));
            });
        });
    }

    fn drop_zone(&mut self, ui: &mut Ui, hovering: bool) {
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(vec2(w, if self.items.is_empty() { 110.0 } else { 72.0 }), Sense::click());
        let active = hovering || resp.hovered();
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(8), if active { ACCENT_DIM } else { CARD });
        let col = if active { ACCENT } else { BORDER };
        for s in egui::Shape::dashed_line(&[rect.left_top() + vec2(8.0, 0.0), rect.right_top() + vec2(-8.0, 0.0)], Stroke::new(1.5, col), 7.0, 6.0)
            .into_iter()
            .chain(egui::Shape::dashed_line(&[rect.left_bottom() + vec2(8.0, 0.0), rect.right_bottom() + vec2(-8.0, 0.0)], Stroke::new(1.5, col), 7.0, 6.0))
            .chain(egui::Shape::dashed_line(&[rect.left_top() + vec2(0.0, 8.0), rect.left_bottom() + vec2(0.0, -8.0)], Stroke::new(1.5, col), 7.0, 6.0))
            .chain(egui::Shape::dashed_line(&[rect.right_top() + vec2(0.0, 8.0), rect.right_bottom() + vec2(0.0, -8.0)], Stroke::new(1.5, col), 7.0, 6.0))
        {
            p.add(s);
        }
        p.text(rect.center() + vec2(0.0, -9.0), Align2::CENTER_CENTER, "Drop files or folders here", FontId::proportional(18.0), TEXT);
        p.text(rect.center() + vec2(0.0, 15.0), Align2::CENTER_CENTER, "or click to browse", FontId::proportional(13.5), DIM);
        if resp.clicked() {
            if let Some(f) = rfd::FileDialog::new().set_title("Choose files to shred").pick_files() {
                self.add_paths(f);
            }
        }
    }

    fn item_list(&mut self, ui: &mut Ui) {
        let files: u64 = self.items.iter().map(|i| i.stats().0).sum();
        let bytes: u64 = self.items.iter().map(|i| i.stats().1).sum();
        let counting = self.items.iter().any(|i| i.stats.get().is_none());
        if counting {
            ui.ctx().request_repaint_after(Duration::from_millis(200)); // pick up the counts when the threads finish
        }
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{} item{}", self.items.len(), if self.items.len() == 1 { "" } else { "s" })).strong().size(16.0));
                ui.label(RichText::new(format!("{files} file{}  -  {}{}", if files == 1 { "" } else { "s" }, human(bytes), if counting { "  (counting...)" } else { "" })).color(DIM));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(ghost("Clear all")).clicked() {
                        self.items.clear();
                    }
                    if ui.add(ghost("Add folder")).clicked() {
                        if let Some(f) = rfd::FileDialog::new().set_title("Choose a folder to shred").pick_folders() {
                            self.add_paths(f);
                        }
                    }
                });
            });
            ui.add_space(2.0);
            let mut remove = None;
            egui::ScrollArea::vertical().id_salt("items").max_height(110.0).auto_shrink([false, true]).show(ui, |ui| {
                for (i, it) in self.items.iter().enumerate() {
                    ui.horizontal(|ui| {
                        let name = it.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| it.path.display().to_string());
                        let kind = if it.is_dir { "Folder" } else { "File" };
                        chip(ui, kind, if it.is_dir { AMBER } else { ACCENT }, CARD_HI);
                        ui.label(RichText::new(name).strong());
                        ui.label(RichText::new(it.path.parent().map(|p| p.display().to_string()).unwrap_or_default()).size(12.5).color(DIM));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.add(Button::new(RichText::new("x").color(DIM)).frame(false)).on_hover_text("Remove").clicked() {
                                remove = Some(i);
                            }
                            ui.label(RichText::new(human(it.stats().1)).color(DIM));
                        });
                    });
                }
            });
            if let Some(i) = remove {
                self.items.remove(i);
            }
        });
    }

    fn method_card(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            let avail = ui.available_width();
            let cols = if avail > 660.0 { 4 } else { 2 };
            let gap = 10.0;
            let w = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).floor();
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(gap, gap);
                for (m, tag) in [(Method::Nist, "Recommended"), (Method::Special, "Eraseium"), (Method::Dod, "Compliance"), (Method::Gutmann, "Legacy")] {
                    let sp = m.spec();
                    let sel = self.method == m;
                    let (rect, resp) = ui.allocate_exact_size(vec2(w, 74.0), Sense::click());
                    let t = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
                    let p = ui.painter();
                    p.rect_filled(rect, CornerRadius::same(8), if sel { ACCENT_DIM } else { mix(CARD_HI, Color32::WHITE, 0.03 * t) });
                    p.rect_stroke(rect, CornerRadius::same(8), Stroke::new(if sel { 1.6 } else { 1.0 }, if sel { ACCENT } else { mix(BORDER, ACCENT, 0.6 * t) }), egui::StrokeKind::Inside);
                    p.text(rect.left_top() + vec2(14.0, 18.0), Align2::LEFT_CENTER, short_title(m), FontId::proportional(15.5), TEXT);
                    let n = sp.passes.len();
                    p.text(rect.left_top() + vec2(14.0, 40.0), Align2::LEFT_CENTER, format!("{n} pass{}{}", if n == 1 { "" } else { "es" }, if sp.verify { "  +  verify" } else { "" }), FontId::proportional(12.5), DIM);
                    p.text(rect.left_top() + vec2(14.0, 58.0), Align2::LEFT_CENTER, tag, FontId::proportional(11.5), if sel { ACCENT } else { mix(DIM, BG, 0.25) });
                    if sel {
                        p.circle_filled(rect.right_top() + vec2(-16.0, 16.0), 6.0, ACCENT);
                    }
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.method = m;
                    }
                }
            });
            let sp = self.method.spec();
            egui::Frame::new().fill(BG).corner_radius(CornerRadius::same(6)).inner_margin(Margin::same(12)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(sp.title).size(16.5).strong());
                    if sp.verify {
                        chip(ui, "read-back verify", OK, Color32::from_rgb(0x1D, 0x30, 0x25));
                    }
                    chip(ui, &format!("~{}x time", sp.relative_cost()), AMBER, Color32::from_rgb(0x38, 0x2D, 0x14));
                    if !sp.exact {
                        chip(ui, "sources disagree", DANGER, Color32::from_rgb(0x3A, 0x1C, 0x1B));
                    }
                });
                ui.label(RichText::new(sp.use_case).color(DIM));
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Passes").size(12.5).color(DIM));
                    for (i, p) in sp.passes.iter().take(8).enumerate() {
                        chip(ui, &format!("{}  {}", i + 1, p.label()), TEXT, CARD_HI);
                    }
                    if sp.passes.len() > 8 {
                        chip(ui, &format!("+{} more", sp.passes.len() - 8), DIM, CARD_HI);
                    }
                });
            });
            if matches!(sp.group, Group::Flash) {
                ui.label(RichText::new("Overwriting flash storage is best effort. For SSDs, encryption plus key destruction is more reliable.").size(12.5).color(AMBER));
            }
        });
    }

    fn setup_content(&mut self, ui: &mut Ui, hovering: bool) {
        step(ui, 1, "Choose what to destroy", "drag in files or whole folders");
        self.drop_zone(ui, hovering);
        if !self.items.is_empty() {
            self.item_list(ui);
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new("2. Pick an erasure method").size(16.0).strong());
            ui.label(RichText::new("NIST is enough for almost everything").size(13.0).color(DIM));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                egui::ComboBox::from_id_salt("more").selected_text("All methods").width(170.0).show_ui(ui, |ui| {
                    for g in Group::ALL {
                        ui.label(RichText::new(g.title()).size(12.5).color(DIM).strong());
                        for sp in SPECS.iter().filter(|s| s.group == g) {
                            ui.selectable_value(&mut self.method, sp.method, sp.title);
                        }
                        ui.separator();
                    }
                });
            });
        });
        self.method_card(ui);
    }

    /// Sits right under the method choice, not at the window's bottom edge.
    fn footer(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.checkbox(&mut self.understood, RichText::new("I understand this is permanent and cannot be undone").color(DIM));
                ui.checkbox(&mut self.clear_thumbs, RichText::new("Also clear Explorer's thumbnail cache afterwards (Explorer restarts briefly; open folders reopen)").color(DIM));
                ui.checkbox(&mut self.shutdown_when_done, RichText::new("Shut down the computer when finished").color(DIM));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let n = self.items.len();
                let ready = n > 0 && self.understood;
                let label = if n == 0 { "Shred".to_string() } else { format!("Shred {n} item{}", if n == 1 { "" } else { "s" }) };
                if cta(ui, &label, ready).clicked() {
                    self.start(ctx.clone());
                }
            });
        });
    }

    fn working_screen(&mut self, ui: &mut Ui) {
        let g = self.progress.lock().unwrap();
        let method = g.method.unwrap_or(Method::Nist);
        let steps = (method.passes().len() + method.verify() as usize).max(1) as f64;
        let partial: f64 = g
            .active
            .values()
            .map(|a| {
                let f = if a.len == 0 { 1.0 } else { a.done as f64 / a.len as f64 };
                let step = if a.verifying { a.passes.max(method.passes().len()) as f64 } else { a.pass.saturating_sub(1) as f64 };
                (step + f) / steps * a.len as f64
            })
            .sum();
        let frac = if g.total_bytes == 0 {
            if g.total_files == 0 { 0.0 } else { g.done_files as f32 / g.total_files as f32 }
        } else {
            ((g.done_bytes as f64 + partial) / g.total_bytes as f64).min(1.0) as f32
        };
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{:.0}%", frac * 100.0)).size(44.0).strong().color(ACCENT));
                ui.vertical(|ui| {
                    ui.add_space(6.0);
                    ui.label(RichText::new(format!("Shredding with {}", method.spec().title)).size(16.0).strong());
                    let el = g.started.map(|s| s.elapsed()).unwrap_or_default();
                    ui.label(RichText::new(format!("{} / {} files  -  {} of {}  -  {} elapsed", g.done_files, g.total_files, human(g.done_bytes + partial as u64), human(g.total_bytes), secs(el))).color(DIM));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if eraseium::CANCEL.load(Ordering::Relaxed) {
                        ui.label(RichText::new("Stopping...").color(AMBER));
                    } else if ui.add(ghost("Stop")).on_hover_text("Finished files stay shredded; the file in progress is left partly overwritten, not restored").clicked() {
                        eraseium::CANCEL.store(true, Ordering::Relaxed);
                    }
                });
            });
            bar(ui, frac, 8.0, ACCENT);
        });
        card(ui, |ui| {
            section(ui, "NOW WORKING ON");
            if g.active.is_empty() {
                ui.label(RichText::new("Preparing...").color(DIM));
            }
            for (name, a) in g.active.iter().take(6) {
                let f = if a.len == 0 { 1.0 } else { a.done as f32 / a.len as f32 };
                let short = std::path::Path::new(name).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| name.clone());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(short).strong());
                    let what = if a.verifying {
                        "verifying what was written".to_string()
                    } else {
                        format!("pass {} of {}  -  {}", a.pass, a.passes, method.passes().get(a.pass.wrapping_sub(1)).map(|p| p.label()).unwrap_or_default())
                    };
                    ui.label(RichText::new(what).color(DIM).size(13.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(format!("{:.0}%", f * 100.0)).color(DIM));
                    });
                });
                bar(ui, f, 5.0, if a.verifying { OK } else { ACCENT });
            }
            if g.active.len() > 6 {
                ui.label(RichText::new(format!("+ {} more files in parallel", g.active.len() - 6)).color(DIM).size(12.5));
            }
        });
        ui.checkbox(&mut self.hide_to_tray, RichText::new("Minimize or close sends this to the tray (right-click the tray icon to stop or quit)").color(DIM));
        details(ui, &g.log);
    }

    fn done_screen(&mut self, ui: &mut Ui) {
        let (files, failed, elapsed, bytes, method) = {
            let g = self.progress.lock().unwrap();
            (g.done_files, g.failed, g.elapsed, g.total_bytes, g.method.unwrap_or(Method::Nist))
        };
        let stopped = eraseium::CANCEL.load(Ordering::Relaxed);
        let ok = failed == 0 && !stopped;
        card(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(10.0);
                let (rect, _) = ui.allocate_exact_size(vec2(72.0, 72.0), Sense::hover());
                let col = if ok { OK } else { AMBER };
                ui.painter().circle_filled(rect.center(), 36.0, col);
                let c = rect.center();
                let w = Stroke::new(5.0, BG);
                if ok {
                    ui.painter().line_segment([c + vec2(-14.0, 0.0), c + vec2(-4.0, 11.0)], w);
                    ui.painter().line_segment([c + vec2(-4.0, 11.0), c + vec2(15.0, -11.0)], w);
                } else {
                    ui.painter().line_segment([c + vec2(0.0, -16.0), c + vec2(0.0, 4.0)], w);
                    ui.painter().circle_filled(c + vec2(0.0, 15.0), 3.5, BG);
                }
                ui.add_space(6.0);
                ui.label(RichText::new(if stopped { "Stopped" } else if ok { "All done" } else { "Finished with errors" }).size(24.0).strong());
                ui.label(RichText::new(format!(
                    "{} file{} processed ({}) in {}  -  {}{}",
                    files, if files == 1 { "" } else { "s" }, human(bytes), secs(elapsed), method.spec().title,
                    if failed > 0 { format!("  -  {failed} failed") } else { String::new() }
                )).color(DIM));
                if stopped {
                    ui.label(RichText::new("Files not yet reached were left untouched. The one being shredded may be partly overwritten (unreadable, not restored).").size(13.0).color(AMBER));
                }
                if let Some(t) = self.shutdown_at {
                    ui.add_space(6.0);
                    ui.label(RichText::new(format!("Shutting down in {} s", 60u64.saturating_sub(t.elapsed().as_secs()))).color(AMBER));
                    if ui.add(ghost("Cancel shutdown")).clicked() {
                        let _ = std::process::Command::new("shutdown").arg("/a").creation_flags(0x0800_0000).status();
                        self.shutdown_at = None;
                        self.shutdown_when_done = false;
                    }
                } else if self.shutdown_when_done && !ok {
                    ui.label(RichText::new("Not shutting down because some files failed").color(AMBER));
                }
                ui.add_space(8.0);
                if cta(ui, "Shred more", true).clicked() {
                    *self.progress.lock().unwrap() = Progress::default();
                }
                ui.add_space(8.0);
            });
        });
        details(ui, &self.progress.lock().unwrap().log); // borrowed, not cloned: the log can hold 100,000 lines
    }
}

fn details(ui: &mut Ui, log: &[(bool, String)]) {
    egui::CollapsingHeader::new(RichText::new(format!("Details ({})", log.len())).color(DIM)).default_open(false).show(ui, |ui| {
        egui::ScrollArea::vertical().id_salt("log").max_height(190.0).stick_to_bottom(true).show_rows(ui, 20.0, log.len(), |ui, range| {
            for (ok, line) in &log[range] {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(if *ok { "shredded" } else { "failed" }).size(12.5).color(if *ok { OK } else { DANGER }));
                    ui.label(RichText::new(line).size(12.5).color(DIM));
                });
            }
        });
    });
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if !self.themed {
            apply_theme(&ctx);
            let img = egui::ColorImage::from_rgba_unmultiplied([64, 64], include_bytes!("../assets/icon64.rgba"));
            self.logo = Some(ctx.load_texture("logo", img, egui::TextureOptions::LINEAR));
            self.themed = true;
        }
        if let Some(m) = self.autostart.take() {
            if !self.items.is_empty() {
                self.method = m;
                self.start(ctx.clone());
            }
        }
        if HWND.load(Ordering::Relaxed) == 0 {
            HWND.store(find_own_window(), Ordering::Relaxed);
        }
        let (running, finished) = {
            let g = self.progress.lock().unwrap();
            (g.running, g.finished)
        };
        if finished && self.shutdown_when_done && self.shutdown_at.is_none() && self.progress.lock().unwrap().failed == 0 && !eraseium::CANCEL.load(Ordering::Relaxed) {
            let started = std::process::Command::new("shutdown").args(["/s", "/t", "60", "/c", "Eraseium finished shredding"]).creation_flags(0x0800_0000).status().is_ok_and(|s| s.success());
            if started {
                self.shutdown_at = Some(Instant::now());
            } else {
                self.shutdown_when_done = false; // could not schedule it; do not pretend
            }
        }
        if self.shutdown_at.is_some() {
            ctx.request_repaint_after(Duration::from_millis(500)); // keep the countdown moving
        }
        let to_tray = running && self.hide_to_tray && self._tray.is_some();
        MIN_TO_TRAY.store(to_tray, Ordering::Relaxed);
        if to_tray && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            set_window_visible(false);
            HIDDEN.store(true, Ordering::Relaxed);
        }
        if finished && HIDDEN.swap(false, Ordering::Relaxed) {
            show_window(&ctx); // job ended while in the tray: bring the result up
        }
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if !running && !finished {
            let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
            self.add_paths(dropped);
        }
        ui.painter().rect_filled(ui.max_rect(), 0.0, BG);
        {
            egui::Frame::new().inner_margin(Margin::symmetric(28, 22)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_height(ui.available_height());
                self.header(ui);
                ui.add_space(6.0);
                if running || finished {
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        if running {
                            self.working_screen(ui);
                        } else {
                            self.done_screen(ui);
                        }
                    });
                } else {
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        self.setup_content(ui, hovering);
                        self.footer(ui, &ctx);
                    });
                }
            });
        }
        if running {
            ctx.request_repaint_after(Duration::from_millis(60));
        }
    }
}

/// Our own top-level window. Hiding/showing goes through Win32 directly: egui's viewport commands are only
/// applied while the app is drawing frames, which a hidden window may not do, so they cannot bring it back.
static HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

fn find_own_window() -> isize {
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible};
    unsafe extern "system" fn each(h: *mut core::ffi::c_void, lp: isize) -> i32 {
        let mut pid = 0u32;
        // SAFETY: plain Win32 queries on a handle EnumWindows just gave us; `lp` points at the caller's isize.
        unsafe {
            GetWindowThreadProcessId(h, &mut pid);
            if pid == std::process::id() && IsWindowVisible(h) != 0 {
                let mut b = [0u16; 32];
                let n = GetWindowTextW(h, b.as_mut_ptr(), 32).max(0) as usize;
                if String::from_utf16_lossy(&b[..n]) == "Eraseium" {
                    *(lp as *mut isize) = h as isize;
                    return 0;
                }
            }
        }
        1
    }
    let mut out = 0isize;
    // SAFETY: the callback only runs during this call.
    unsafe { EnumWindows(Some(each), &mut out as *mut isize as isize) };
    out
}

/// Set while minimizing should go to the tray; a watcher thread acts on it (a minimized window gets no frames).
static MIN_TO_TRAY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn watch_minimize() {
    use windows_sys::Win32::UI::WindowsAndMessaging::IsIconic;
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_millis(300));
        let h = HWND.load(Ordering::Relaxed) as *mut core::ffi::c_void;
        // SAFETY: IsIconic only reads window state; a stale handle just returns 0.
        if MIN_TO_TRAY.load(Ordering::Relaxed) && !h.is_null() && unsafe { IsIconic(h) } != 0 {
            set_window_visible(false);
            HIDDEN.store(true, Ordering::Relaxed);
        }
    });
}

fn set_window_visible(show: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SetForegroundWindow, ShowWindow, SW_HIDE, SW_RESTORE};
    let h = HWND.load(Ordering::Relaxed) as *mut core::ffi::c_void;
    if h.is_null() {
        return;
    }
    // SAFETY: `h` was found by find_own_window; ShowWindow on a dead handle just fails.
    unsafe {
        ShowWindow(h, if show { SW_RESTORE } else { SW_HIDE });
        if show {
            SetForegroundWindow(h);
        }
    }
}

fn show_window(ctx: &egui::Context) {
    set_window_visible(true);
    ctx.request_repaint();
}

/// Tray icon: left click shows the window; right-click menu: Show / Stop / Quit.
/// The handlers run on other threads, so they act on shared state, never on the app.
fn make_tray(ctx: &egui::Context) -> Option<tray_icon::TrayIcon> {
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
    let menu = Menu::new();
    menu.append_items(&[
        &MenuItem::with_id("show", "Show Eraseium", true, None),
        &MenuItem::with_id("stop", "Stop shredding", true, None),
        &PredefinedMenuItem::separator(),
        &MenuItem::with_id("quit", "Quit", true, None),
    ])
    .ok()?;
    let icon = Icon::from_rgba(include_bytes!("../assets/icon64.rgba").to_vec(), 64, 64).ok()?;
    let tray = TrayIconBuilder::new().with_menu(Box::new(menu)).with_menu_on_left_click(false).with_tooltip("Eraseium").with_icon(icon).build().ok()?;
    let c = ctx.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| match e.id.0.as_str() {
        "show" => show_window(&c),
        "stop" => eraseium::CANCEL.store(true, Ordering::Relaxed),
        "quit" => {
            eraseium::CANCEL.store(true, Ordering::Relaxed);
            std::process::exit(0); // a file in progress stays partly overwritten, same as Stop
        }
        _ => {}
    })));
    let c = ctx.clone();
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
            show_window(&c);
        }
    }));
    Some(tray)
}

fn main() -> eframe::Result {
    let mut app = App { items: vec![], method: Method::Nist, understood: false, shutdown_when_done: false, clear_thumbs: false, shutdown_at: None, hide_to_tray: true, _tray: None, progress: Default::default(), logo: None, themed: false, autostart: None };
    #[cfg(debug_assertions)]
    {
        app.autostart = std::env::var("ERASEIUM_AUTOSTART").ok().and_then(|id| Method::from_id(&id));
    }
    app.add_paths(std::env::args_os().skip(1).map(PathBuf::from));
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([860.0, 760.0])
            .with_min_inner_size([700.0, 520.0])
            .with_icon(egui::IconData { rgba: include_bytes!("../assets/icon64.rgba").to_vec(), width: 64, height: 64 }),
        ..Default::default()
    };
    eframe::run_native("Eraseium", opts, Box::new(|cc| {
        app._tray = make_tray(&cc.egui_ctx);
        watch_minimize();
        #[cfg(debug_assertions)]
        if std::env::var_os("ERASEIUM_TRAYTEST").is_some() {
            // hide after 3 s, bring back through the same path as the tray's "Show" after 6 s
            let c = cc.egui_ctx.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(3));
                set_window_visible(false);
                std::thread::sleep(Duration::from_secs(3));
                show_window(&c);
            });
        }
        Ok(Box::new(app))
    }))
}
