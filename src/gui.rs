//! Eraseium desktop app. Build: cargo build --release --features gui
#![windows_subsystem = "windows"] // no console window behind the GUI

use eframe::egui::{
    self, vec2, Align, Align2, Button, Color32, CornerRadius, FontData, FontDefinitions,
    FontFamily, FontId, Label, Layout, Margin, Rect, RichText, Sense, Stroke, StrokeKind,
    TextStyle, Ui,
};
use eraseium::{is_protected, shred_path_cb, tree_stats, Event, Group, Method, SPECS};
use std::collections::BTreeMap;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

// ---- palette ----------------------------------------------------------------------------
const BG: Color32 = Color32::from_rgb(0x11, 0x12, 0x14);
const SURFACE: Color32 = Color32::from_rgb(0x17, 0x18, 0x1B);
const CONTROL: Color32 = Color32::from_rgb(0x1F, 0x21, 0x26);
const CONTROL_HI: Color32 = Color32::from_rgb(0x28, 0x2A, 0x30);
const HAIRLINE: Color32 = Color32::from_rgb(0x25, 0x27, 0x2C);
const HAIRLINE_HI: Color32 = Color32::from_rgb(0x3B, 0x3E, 0x46);
const TEXT: Color32 = Color32::from_rgb(0xEC, 0xEE, 0xF1);
const TEXT_DIM: Color32 = Color32::from_rgb(0x8A, 0x8E, 0x96);
const TEXT_MUTED: Color32 = Color32::from_rgb(0x5B, 0x5F, 0x67);
const ACCENT: Color32 = Color32::from_rgb(0xDF, 0x46, 0x3E);
const ACCENT_TINT: Color32 = Color32::from_rgb(0x24, 0x17, 0x17);
const AMBER: Color32 = Color32::from_rgb(0xD9, 0xA4, 0x41);
const OK: Color32 = Color32::from_rgb(0x5E, 0xB8, 0x7B);
const TRACK: Color32 = Color32::from_rgb(0x1E, 0x20, 0x25);

const SEMIBOLD: &str = "semibold";

// ---- state ------------------------------------------------------------------------------
struct Item {
    path: PathBuf,
    /// (files, bytes), counted on a background thread so big folders never freeze the UI
    stats: Arc<OnceLock<(u64, u64)>>,
    /// checked once when added; the list redraws every frame
    is_dir: bool,
    protected: bool,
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
    run_id: u64,
    running: bool,
    finished: bool,
    cleaning_thumbs: bool,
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
    show_passes: bool,
    understood: bool,
    /// shut the PC down (60 s warning, cancellable) when a run ends without errors
    shutdown_when_done: bool,
    /// after a clean run: stop Explorer, shred its thumbnail cache, restart it
    clear_thumbs: bool,
    shutdown_at: Option<Instant>,
    /// while a job runs, minimizing or closing sends the window to the tray instead of quitting
    hide_to_tray: bool,
    _tray: Option<tray_icon::TrayIcon>,
    run_counter: u64,
    progress: Arc<Mutex<Progress>>,
    logo: Option<egui::TextureHandle>,
    themed: bool,
    /// debug builds only: ERASEIUM_AUTOSTART=<method id> starts shredding right away
    autostart: Option<Method>,
}

// ---- helpers ----------------------------------------------------------------------------
fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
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
    if s >= 3600 {
        format!("{}h {:02}m", s / 3600, s % 3600 / 60)
    } else {
        format!("{}m {:02}s", s / 60, s % 60)
    }
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

fn lock_progress(p: &Arc<Mutex<Progress>>) -> std::sync::MutexGuard<'_, Progress> {
    p.lock().unwrap_or_else(|e| e.into_inner())
}

/// Thin flat progress bar. Draws no stub when frac == 0.
fn bar(ui: &mut Ui, frac: f32, h: f32, col: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let r = CornerRadius::same((h / 2.0).ceil() as u8);
    ui.painter().rect_filled(rect, r, TRACK);
    let clamped = frac.clamp(0.0, 1.0);
    if clamped > 0.0 {
        let w = (rect.width() * clamped).max(h);
        ui.painter().rect_filled(Rect::from_min_size(rect.min, vec2(w, h)), r, col);
    }
}

fn hairline(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, HAIRLINE);
}

/// Minimal monochrome file or folder glyph.
fn item_icon(ui: &mut Ui, is_dir: bool, col: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
    let p = ui.painter();
    let st = Stroke::new(1.2, col);
    if is_dir {
        let body = Rect::from_min_max(rect.min + vec2(1.0, 4.0), rect.max - vec2(1.0, 2.0));
        p.rect_stroke(body, CornerRadius::same(1), st, StrokeKind::Inside);
        let tab = Rect::from_min_max(rect.min + vec2(1.0, 2.0), rect.min + vec2(6.5, 4.5));
        p.rect_filled(tab, CornerRadius::same(1), col);
    } else {
        let page = Rect::from_min_max(rect.min + vec2(2.5, 1.5), rect.max - vec2(2.5, 1.5));
        p.rect_stroke(page, CornerRadius::same(1), st, StrokeKind::Inside);
        p.line_segment([page.left_top() + vec2(2.5, 4.5), page.right_top() + vec2(-2.5, 4.5)], Stroke::new(1.0, col));
        p.line_segment([page.left_top() + vec2(2.5, 7.5), page.right_top() + vec2(-3.5, 7.5)], Stroke::new(1.0, col));
    }
}

/// Primary destructive action button.
fn primary_btn(ui: &mut Ui, text: &str, enabled: bool) -> egui::Response {
    let font = semibold(13.5);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font.clone(), Color32::WHITE);
    let (rect, resp) = ui.allocate_exact_size(
        vec2((galley.size().x + 32.0).max(112.0), 34.0),
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let t = ui.ctx().animate_bool_with_time(resp.id, enabled && resp.hovered(), 0.1);
    let fill = if enabled { mix(ACCENT, Color32::WHITE, 0.1 * t) } else { CONTROL };
    let fg = if enabled { Color32::WHITE } else { TEXT_MUTED };
    ui.painter().rect_filled(rect, CornerRadius::same(5), fill);
    if !enabled {
        ui.painter().rect_stroke(rect, CornerRadius::same(5), Stroke::new(1.0, HAIRLINE), StrokeKind::Inside);
    }
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, font, fg);
    resp.on_hover_cursor(if enabled { egui::CursorIcon::PointingHand } else { egui::CursorIcon::NotAllowed })
}

fn subtle_btn(text: &str) -> Button<'static> {
    Button::new(RichText::new(text.to_string()).size(12.5).color(TEXT))
        .fill(CONTROL)
        .stroke(Stroke::new(1.0, HAIRLINE))
        .corner_radius(CornerRadius::same(5))
        .min_size(vec2(0.0, 28.0))
}

fn text_btn(text: &str, color: Color32) -> Button<'static> {
    Button::new(RichText::new(text.to_string()).size(12.5).color(color))
        .frame(false)
        .min_size(vec2(0.0, 24.0))
}

fn apply_theme(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut has_ui = false;
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
        fonts.font_data.insert("ui".into(), Arc::new(FontData::from_owned(bytes)));
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "ui".into());
        has_ui = true;
    }
    let mut sb_chain = vec![];
    for file in [r"C:\Windows\Fonts\seguisb.ttf", r"C:\Windows\Fonts\segoeuib.ttf"] {
        if let Ok(bytes) = std::fs::read(file) {
            fonts.font_data.insert("ui-sb".into(), Arc::new(FontData::from_owned(bytes)));
            sb_chain.push("ui-sb".to_string());
            break;
        }
    }
    if has_ui {
        sb_chain.push("ui".to_string());
    }
    if let Some(prop) = fonts.families.get(&FontFamily::Proportional).cloned() {
        for f in prop {
            if !sb_chain.contains(&f) {
                sb_chain.push(f);
            }
        }
    }
    fonts.families.insert(FontFamily::Name(SEMIBOLD.into()), sb_chain);
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\consola.ttf") {
        fonts.font_data.insert("mono".into(), Arc::new(FontData::from_owned(bytes)));
        fonts.families.entry(FontFamily::Monospace).or_default().insert(0, "mono".into());
    }
    ctx.set_fonts(fonts);

    let mut st = (*ctx.global_style()).clone();
    st.text_styles = [
        (TextStyle::Heading, semibold(18.0)),
        (TextStyle::Body, FontId::new(13.5, FontFamily::Proportional)),
        (TextStyle::Button, FontId::new(13.0, FontFamily::Proportional)),
        (TextStyle::Small, FontId::new(12.0, FontFamily::Proportional)),
        (TextStyle::Monospace, mono(12.5)),
    ]
    .into();
    st.spacing.item_spacing = vec2(8.0, 8.0);
    st.spacing.button_padding = vec2(10.0, 5.0);
    st.spacing.combo_height = 320.0;
    let v = &mut st.visuals;
    v.dark_mode = true;
    v.panel_fill = BG;
    v.window_fill = SURFACE;
    v.extreme_bg_color = TRACK;
    v.override_text_color = Some(TEXT);
    v.selection.bg_fill = CONTROL_HI;
    v.selection.stroke = Stroke::new(1.0, HAIRLINE_HI);
    v.hyperlink_color = TEXT;
    v.window_corner_radius = CornerRadius::same(6);
    v.menu_corner_radius = CornerRadius::same(6);
    v.window_stroke = Stroke::new(1.0, HAIRLINE);
    v.popup_shadow = egui::Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(120),
    };
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = CornerRadius::same(5);
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, HAIRLINE);
    v.widgets.inactive.bg_fill = CONTROL;
    v.widgets.inactive.weak_bg_fill = CONTROL;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, HAIRLINE);
    v.widgets.hovered.bg_fill = CONTROL_HI;
    v.widgets.hovered.weak_bg_fill = CONTROL_HI;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, HAIRLINE_HI);
    v.widgets.active.bg_fill = CONTROL_HI;
    v.widgets.active.bg_stroke = Stroke::new(1.0, HAIRLINE_HI);
    v.widgets.open.bg_fill = CONTROL_HI;
    v.widgets.open.bg_stroke = Stroke::new(1.0, HAIRLINE_HI);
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
            self.items.push(Item {
                is_dir: p.is_dir(),
                protected: is_protected(&p),
                path: p,
                stats,
            });
        }
        if todo.is_empty() {
            return;
        }
        // one thread per drop, not per item: dropping 10,000 files must not start 10,000 threads
        std::thread::spawn(move || {
            for (s, p) in todo {
                let _ = s.set(tree_stats(&p));
            }
        });
    }

    fn pick_files(&mut self) {
        if let Some(f) = rfd::FileDialog::new().set_title("Select files to shred").pick_files() {
            self.add_paths(f);
        }
    }

    fn pick_folders(&mut self) {
        if let Some(f) = rfd::FileDialog::new().set_title("Select folders to shred").pick_folders() {
            self.add_paths(f);
        }
    }

    fn start(&mut self, ctx: egui::Context) {
        eraseium::CANCEL.store(false, Ordering::Relaxed);
        let (items, method, clear_thumbs) = (std::mem::take(&mut self.items), self.method, self.clear_thumbs);
        self.understood = false;
        self.run_counter += 1;
        *lock_progress(&self.progress) = Progress {
            run_id: self.run_counter,
            running: true,
            method: Some(method),
            started: Some(Instant::now()),
            ..Default::default()
        };
        let pr = self.progress.clone();
        std::thread::spawn(move || {
            let _awake = eraseium::power::KeepAwake::new(); // released when this thread ends
            let totals = items.iter().map(|i| i.stats.get().copied().unwrap_or_else(|| tree_stats(&i.path)));
            let (files, bytes) = totals.fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
            {
                let mut g = lock_progress(&pr);
                g.total_files = files;
                g.total_bytes = bytes;
            }
            for it in &items {
                if eraseium::CANCEL.load(Ordering::Relaxed) {
                    break;
                }
                let errs = shred_path_cb(&it.path, method, &|ev| {
                    let mut g = lock_progress(&pr);
                    match ev {
                        Event::Pass { path, pass, passes, done, len } => {
                            g.active.insert(
                                path.display().to_string(),
                                Active { pass: *pass, passes: *passes, done: *done, len: *len, verifying: false },
                            );
                        }
                        Event::Verify { path, done, len } => {
                            let e = g.active.entry(path.display().to_string()).or_insert(Active {
                                pass: 0,
                                passes: 0,
                                done: 0,
                                len: *len,
                                verifying: true,
                            });
                            e.verifying = true;
                            e.done = *done;
                            e.len = *len;
                        }
                        Event::Done { path, result } => {
                            let name = path.display().to_string();
                            let bytes_done = g
                                .active
                                .remove(&name)
                                .map(|a| a.len)
                                .unwrap_or_else(|| std::fs::symlink_metadata(path).map(|m| m.len()).unwrap_or(0));
                            g.done_bytes = g.done_bytes.saturating_add(bytes_done);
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
                let mut g = lock_progress(&pr);
                for (path, e) in errs {
                    if path.is_file() {
                        continue;
                    }
                    g.failed += 1;
                    g.log.push((false, format!("{}: {e}", path.display())));
                }
            }
            let should_clean = clear_thumbs && !eraseium::CANCEL.load(Ordering::Relaxed) && lock_progress(&pr).failed == 0;
            if should_clean {
                {
                    let mut g = lock_progress(&pr);
                    g.active.clear();
                    g.cleaning_thumbs = true;
                }
                ctx.request_repaint();
                let (ok, bad) = eraseium::traces::clean_thumbnails_restart_explorer();
                let mut g = lock_progress(&pr);
                g.cleaning_thumbs = false;
                g.log.push((
                    bad == 0,
                    format!(
                        "thumbnail cache: {ok} file(s) shredded{}",
                        if bad > 0 { format!(", {bad} still locked") } else { String::new() }
                    ),
                ));
            }
            let mut g = lock_progress(&pr);
            g.running = false;
            g.finished = true;
            g.cleaning_thumbs = false;
            g.active.clear();
            g.elapsed = g.started.map(|s| s.elapsed()).unwrap_or_default();
            ctx.request_repaint();
        });
    }

    fn cancel_shutdown(&mut self) {
        let _ = std::process::Command::new("shutdown").arg("/a").creation_flags(0x0800_0000).status();
        self.shutdown_at = None;
        self.shutdown_when_done = false;
    }
}

// ---- screens ----------------------------------------------------------------------------
impl App {
    fn top_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if let Some(t) = &self.logo {
                ui.add(egui::Image::new(egui::load::SizedTexture::new(t.id(), vec2(20.0, 20.0))));
            }
            ui.label(RichText::new("Eraseium").font(semibold(15.0)).color(TEXT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(concat!("v", env!("CARGO_PKG_VERSION"))).font(mono(11.5)).color(TEXT_MUTED));
            });
        });
        if let Some(t) = self.shutdown_at {
            ui.add_space(6.0);
            egui::Frame::new()
                .fill(Color32::from_rgb(0x25, 0x1F, 0x14))
                .stroke(Stroke::new(1.0, Color32::from_rgb(0x4A, 0x3A, 0x1D)))
                .corner_radius(CornerRadius::same(5))
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let rem = 60u64.saturating_sub(t.elapsed().as_secs());
                        ui.label(RichText::new(format!("Shutting down in {rem} s")).size(12.5).color(AMBER));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.add(subtle_btn("Cancel shutdown")).clicked() {
                                self.cancel_shutdown();
                            }
                        });
                    });
                });
        }
        ui.add_space(6.0);
        hairline(ui);
    }

    fn queue_area(&mut self, ui: &mut Ui, hovering: bool, target_height: f32) {
        if self.items.is_empty() {
            let h = target_height.max(150.0);
            let frame = egui::Frame::new()
                .fill(if hovering { ACCENT_TINT } else { SURFACE })
                .stroke(Stroke::new(if hovering { 1.5 } else { 1.0 }, if hovering { ACCENT } else { HAIRLINE }))
                .corner_radius(CornerRadius::same(6));
            frame.show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_min_height(h);
                ui.with_layout(Layout::top_down(Align::Center), |ui| {
                    ui.add_space((h - 68.0).max(16.0) * 0.5);
                    ui.label(
                        RichText::new(if hovering { "Release to add" } else { "Drop files or folders here" })
                            .size(14.5)
                            .color(if hovering { TEXT } else { TEXT_DIM }),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let btn_w = 96.0;
                        let row_w = btn_w * 2.0 + ui.spacing().item_spacing.x;
                        ui.add_space(((ui.available_width() - row_w) * 0.5).max(0.0));
                        if ui
                            .add(subtle_btn("Add files").min_size(vec2(btn_w, 28.0)))
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            self.pick_files();
                        }
                        if ui
                            .add(subtle_btn("Add folder").min_size(vec2(btn_w, 28.0)))
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            self.pick_folders();
                        }
                    });
                });
            });
            return;
        }

        let files: u64 = self.items.iter().map(|i| i.stats().0).sum();
        let bytes: u64 = self.items.iter().map(|i| i.stats().1).sum();
        let counting = self.items.iter().any(|i| i.stats.get().is_none());
        if counting {
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }

        ui.horizontal(|ui| {
            let n = self.items.len();
            ui.label(RichText::new(format!("{n} item{}", if n == 1 { "" } else { "s" })).font(semibold(13.0)));
            let meta = if counting {
                format!("·  {files} file{}  ·  {}  ·  counting...", if files == 1 { "" } else { "s" }, human(bytes))
            } else {
                format!("·  {files} file{}  ·  {}", if files == 1 { "" } else { "s" }, human(bytes))
            };
            ui.label(RichText::new(meta).size(12.5).color(TEXT_DIM));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(text_btn("Clear", TEXT_DIM)).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.items.clear();
                }
                if ui.add(subtle_btn("+ Folder")).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.pick_folders();
                }
                if ui.add(subtle_btn("+ Files")).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.pick_files();
                }
            });
        });
        ui.add_space(2.0);

        let list_h = (target_height - 34.0).max(110.0);
        let mut remove = None;
        egui::Frame::new()
            .fill(if hovering { ACCENT_TINT } else { SURFACE })
            .stroke(Stroke::new(if hovering { 1.5 } else { 1.0 }, if hovering { ACCENT } else { HAIRLINE }))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_min_height(list_h);
                egui::ScrollArea::vertical()
                    .id_salt("items")
                    .max_height(list_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for (i, it) in self.items.iter().enumerate() {
                            let full_path = it.path.display().to_string();
                            let name = it
                                .path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| full_path.clone());
                            let size_txt = if it.stats.get().is_some() {
                                human(it.stats().1)
                            } else {
                                "...".to_string()
                            };

                            let row = egui::Frame::new()
                                .corner_radius(CornerRadius::same(4))
                                .inner_margin(Margin::symmetric(6, 4))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        item_icon(ui, it.is_dir, if it.protected { AMBER } else { TEXT_DIM });
                                        // Reserve fixed right width for size + optional badge + remove button
                                        let right_reserve = if it.protected { 156.0 } else { 96.0 };
                                        let name_w = (ui.available_width() - right_reserve).max(80.0);
                                        ui.allocate_ui_with_layout(
                                            vec2(name_w, 18.0),
                                            Layout::left_to_right(Align::Center),
                                            |ui| {
                                                ui.add(Label::new(RichText::new(&name).size(13.0).color(TEXT)).truncate())
                                                    .on_hover_text(&full_path);
                                            },
                                        );
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            if ui
                                                .add(Button::new(RichText::new("×").size(14.0).color(TEXT_MUTED)).frame(false))
                                                .on_hover_text("Remove")
                                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                .clicked()
                                            {
                                                remove = Some(i);
                                            }
                                            ui.label(RichText::new(size_txt).font(mono(12.0)).color(TEXT_DIM));
                                            if it.protected {
                                                ui.label(RichText::new("protected").size(11.5).color(AMBER))
                                                    .on_hover_text("System or profile folder (will be refused)");
                                            }
                                        });
                                    });
                                });
                            if row.response.hovered() {
                                ui.painter().rect_stroke(
                                    row.response.rect,
                                    CornerRadius::same(4),
                                    Stroke::new(1.0, HAIRLINE),
                                    StrokeKind::Inside,
                                );
                            }
                        }
                    });
            });
        if let Some(i) = remove {
            self.items.remove(i);
        }
    }

    fn method_bar(&mut self, ui: &mut Ui) {
        let sp = self.method.spec();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Method").size(13.0).color(TEXT_DIM));
            egui::ComboBox::from_id_salt("method_picker")
                .selected_text(sp.title)
                .width(235.0)
                .show_ui(ui, |ui| {
                    for g in Group::ALL {
                        ui.label(RichText::new(g.title()).size(11.5).color(TEXT_MUTED));
                        for s in SPECS.iter().filter(|s| s.group == g) {
                            let suffix = if s.verify {
                                format!("{}  ({}p + verify)", s.title, s.passes.len())
                            } else {
                                format!("{}  ({}p)", s.title, s.passes.len())
                            };
                            ui.selectable_value(&mut self.method, s.method, suffix);
                        }
                        ui.separator();
                    }
                });
            let n = sp.passes.len();
            let summary = format!(
                "{n} pass{}{}",
                if n == 1 { "" } else { "es" },
                if sp.verify { " · verified" } else { "" }
            );
            ui.label(RichText::new(summary).font(mono(12.0)).color(TEXT_DIM));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let toggle = if self.show_passes { "Hide passes" } else { "Passes" };
                if ui.add(text_btn(toggle, TEXT_MUTED)).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.show_passes = !self.show_passes;
                }
            });
        });

        let sp = self.method.spec();
        ui.label(RichText::new(sp.use_case).size(12.5).color(TEXT_DIM));
        if matches!(sp.group, Group::Flash) {
            ui.label(
                RichText::new("Flash/SSD overwrite is best-effort due to wear leveling. Prefer full-disk encryption + key destruction.")
                    .size(12.0)
                    .color(AMBER),
            );
        }
        if !sp.exact {
            ui.label(
                RichText::new("Note: published references disagree on exact pass order for this standard.")
                    .size(12.0)
                    .color(AMBER),
            );
        }
        if self.show_passes {
            let mut parts: Vec<String> = sp
                .passes
                .iter()
                .take(10)
                .enumerate()
                .map(|(i, p)| format!("{}: {}", i + 1, p.label()))
                .collect();
            if sp.passes.len() > 10 {
                parts.push(format!("+{} more", sp.passes.len() - 10));
            }
            if sp.verify {
                parts.push("read-back verify".to_string());
            }
            egui::Frame::new()
                .fill(SURFACE)
                .stroke(Stroke::new(1.0, HAIRLINE))
                .corner_radius(CornerRadius::same(5))
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(parts.join("  ·  ")).font(mono(11.5)).color(TEXT_DIM));
                });
        }
    }

    fn setup_screen(&mut self, ui: &mut Ui, ctx: &egui::Context, hovering: bool) {
        // Reserve height for method block + footer so the file queue naturally fills the rest
        let mut bottom_reserve = 205.0;
        if self.show_passes {
            bottom_reserve += 42.0;
        }
        let sp = self.method.spec();
        if matches!(sp.group, Group::Flash) {
            bottom_reserve += 22.0;
        }
        if !sp.exact {
            bottom_reserve += 22.0;
        }
        let queue_h = (ui.available_height() - bottom_reserve).clamp(150.0, 380.0);

        self.queue_area(ui, hovering, queue_h);
        ui.add_space(10.0);
        self.method_bar(ui);
        ui.add_space(8.0);
        hairline(ui);
        ui.add_space(8.0);

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 18.0;
            ui.checkbox(&mut self.clear_thumbs, RichText::new("Clear thumbnail cache").size(12.5).color(TEXT_DIM))
                .on_hover_text("Briefly restarts Explorer afterwards to unlock and shred thumbnail caches; open folders reopen.");
            ui.checkbox(&mut self.shutdown_when_done, RichText::new("Shut down when finished").size(12.5).color(TEXT_DIM))
                .on_hover_text("Schedules a 60-second cancellable shutdown if all files succeed.");
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let ack_col = if self.understood { TEXT } else { TEXT_DIM };
            ui.checkbox(
                &mut self.understood,
                RichText::new("Permanent: files cannot be recovered").size(13.0).color(ack_col),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let n = self.items.len();
                let ready = n > 0 && self.understood;
                let label = if n == 0 {
                    "Shred".to_string()
                } else {
                    format!("Shred {n} item{}", if n == 1 { "" } else { "s" })
                };
                if primary_btn(ui, &label, ready).clicked() {
                    self.start(ctx.clone());
                }
            });
        });
    }

    fn working_screen(&mut self, ui: &mut Ui) {
        let g = lock_progress(&self.progress);
        let method = g.method.unwrap_or(Method::Nist);
        let steps = (method.passes().len() + method.verify() as usize).max(1) as f64;
        let partial: f64 = g
            .active
            .values()
            .map(|a| {
                let f = if a.len == 0 { 1.0 } else { a.done as f64 / a.len as f64 };
                let step = if a.verifying {
                    a.passes.max(method.passes().len()) as f64
                } else {
                    a.pass.saturating_sub(1) as f64
                };
                (step + f) / steps * a.len as f64
            })
            .sum();
        let frac = if g.cleaning_thumbs {
            1.0
        } else if g.total_bytes == 0 {
            if g.total_files == 0 { 0.0 } else { (g.done_files as f32 / g.total_files as f32).min(1.0) }
        } else {
            ((g.done_bytes as f64 + partial) / g.total_bytes as f64).min(1.0) as f32
        };

        egui::Frame::new()
            .fill(SURFACE)
            .stroke(Stroke::new(1.0, HAIRLINE))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::same(14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let heading = if g.cleaning_thumbs { "Cleaning thumbnail cache" } else { "Shredding" };
                    ui.label(RichText::new(heading).font(semibold(15.5)));
                    ui.label(RichText::new(method.spec().title).size(12.5).color(TEXT_DIM));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if eraseium::CANCEL.load(Ordering::Relaxed) {
                            ui.label(RichText::new("Stopping...").size(12.5).color(AMBER));
                        } else if ui
                            .add(subtle_btn("Stop"))
                            .on_hover_text("Finished files stay shredded; files in progress stop mid-pass and are not restored.")
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            eraseium::CANCEL.store(true, Ordering::Relaxed);
                        }
                        ui.label(RichText::new(format!("{:.0}%", frac * 100.0)).font(mono(14.0)).color(TEXT));
                    });
                });
                ui.add_space(6.0);
                bar(ui, frac, 5.0, if g.cleaning_thumbs { AMBER } else { ACCENT });
                ui.add_space(6.0);
                let el = g.started.map(|s| s.elapsed()).unwrap_or_default();
                let done_b = g.done_bytes.saturating_add(partial as u64).min(g.total_bytes.max(g.done_bytes));
                ui.label(
                    RichText::new(format!(
                        "{} / {} files  ·  {} / {}  ·  {}",
                        g.done_files,
                        g.total_files,
                        human(done_b),
                        human(g.total_bytes),
                        secs(el)
                    ))
                    .font(mono(12.0))
                    .color(TEXT_DIM),
                );
            });

        if !g.cleaning_thumbs {
            ui.add_space(8.0);
            egui::Frame::new()
                .fill(SURFACE)
                .stroke(Stroke::new(1.0, HAIRLINE))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if g.active.is_empty() {
                        ui.label(RichText::new("Preparing...").size(12.5).color(TEXT_MUTED));
                    } else {
                        for (idx, (name, a)) in g.active.iter().take(6).enumerate() {
                            if idx > 0 {
                                ui.add_space(4.0);
                            }
                            let f = if a.len == 0 { 1.0 } else { a.done as f32 / a.len as f32 };
                            let short = std::path::Path::new(name)
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| name.clone());
                            let what = if a.verifying {
                                "verifying".to_string()
                            } else {
                                let label = match method.passes().get(a.pass.wrapping_sub(1)) {
                                    Some(eraseium::Pass::Aes256) => "AES-256".to_string(),
                                    Some(eraseium::Pass::Random) => "random".to_string(),
                                    Some(p) => p.label(),
                                    None => String::new(),
                                };
                                format!("pass {}/{} · {label}", a.pass, a.passes)
                            };
                            ui.horizontal(|ui| {
                                let name_w = (ui.available_width() - 210.0).max(90.0);
                                ui.allocate_ui_with_layout(vec2(name_w, 16.0), Layout::left_to_right(Align::Center), |ui| {
                                    ui.add(Label::new(RichText::new(&short).size(12.5).color(TEXT)).truncate())
                                        .on_hover_text(name);
                                });
                                ui.label(RichText::new(what).size(12.0).color(TEXT_DIM));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(RichText::new(format!("{:.0}%", f * 100.0)).font(mono(12.0)).color(TEXT_DIM));
                                });
                            });
                            bar(ui, f, 2.5, if a.verifying { OK } else { ACCENT });
                        }
                        if g.active.len() > 6 {
                            ui.add_space(4.0);
                            ui.label(RichText::new(format!("+{} more in parallel", g.active.len() - 6)).size(12.0).color(TEXT_MUTED));
                        }
                    }
                });
        }

        ui.add_space(6.0);
        ui.checkbox(&mut self.hide_to_tray, RichText::new("Hide to tray when minimized or closed").size(12.5).color(TEXT_DIM))
            .on_hover_text("Right-click the tray icon to show, stop, or quit.");
        ui.add_space(4.0);
        details(ui, g.run_id, &g.log, false);
    }

    fn done_screen(&mut self, ui: &mut Ui) {
        let (run_id, files, failed, elapsed, bytes, method) = {
            let g = lock_progress(&self.progress);
            (g.run_id, g.done_files, g.failed, g.elapsed, g.total_bytes, g.method.unwrap_or(Method::Nist))
        };
        let stopped = eraseium::CANCEL.load(Ordering::Relaxed);
        let ok = failed == 0 && !stopped;

        egui::Frame::new()
            .fill(SURFACE)
            .stroke(Stroke::new(1.0, HAIRLINE))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (dot_rect, _) = ui.allocate_exact_size(vec2(10.0, 18.0), Sense::hover());
                    ui.painter().circle_filled(dot_rect.center(), 4.5, if ok { OK } else { AMBER });
                    let title = if stopped {
                        "Stopped".to_string()
                    } else if ok {
                        format!("Shredded {files} file{}", if files == 1 { "" } else { "s" })
                    } else {
                        format!("Finished with {failed} error{}", if failed == 1 { "" } else { "s" })
                    };
                    ui.label(RichText::new(title).font(semibold(17.0)));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(subtle_btn("Shred more")).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            *lock_progress(&self.progress) = Progress::default();
                        }
                    });
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "{}  ·  {}  ·  {}{}",
                        human(bytes),
                        secs(elapsed),
                        method.spec().title,
                        if failed > 0 { format!("  ·  {failed} failed") } else { String::new() }
                    ))
                    .font(mono(12.0))
                    .color(TEXT_DIM),
                );
                if stopped {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Remaining files were untouched. Any interrupted file may be partly overwritten and unreadable.")
                            .size(12.5)
                            .color(AMBER),
                    );
                } else if self.shutdown_when_done && !ok {
                    ui.add_space(6.0);
                    ui.label(RichText::new("Shutdown skipped because some files failed.").size(12.5).color(AMBER));
                }
            });

        ui.add_space(8.0);
        details(ui, run_id, &lock_progress(&self.progress).log, failed > 0);
    }
}

fn details(ui: &mut Ui, run_id: u64, log: &[(bool, String)], default_open: bool) {
    egui::CollapsingHeader::new(RichText::new(format!("Log ({})", log.len())).size(12.5).color(TEXT_DIM))
        .id_salt(("log_hdr", run_id, default_open))
        .default_open(default_open)
        .show(ui, |ui| {
            egui::Frame::new()
                .fill(SURFACE)
                .stroke(Stroke::new(1.0, HAIRLINE))
                .corner_radius(CornerRadius::same(5))
                .inner_margin(Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .id_salt("log")
                        .max_height(210.0)
                        .stick_to_bottom(true)
                        .show_rows(ui, 18.0, log.len(), |ui, range| {
                            for (ok, line) in &log[range] {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(if *ok { " ok" } else { "err" })
                                            .font(mono(11.5))
                                            .color(if *ok { OK } else { ACCENT }),
                                    );
                                    ui.add(Label::new(RichText::new(line).font(mono(11.5)).color(TEXT_DIM)).truncate())
                                        .on_hover_text(line);
                                });
                            }
                        });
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
        if let Some(m) = self.autostart.take()
            && !self.items.is_empty()
        {
            self.method = m;
            self.start(ctx.clone());
        }
        if HWND.load(Ordering::Relaxed) == 0 {
            HWND.store(find_own_window(), Ordering::Relaxed);
        }
        let (running, finished, failed) = {
            let g = lock_progress(&self.progress);
            (g.running, g.finished, g.failed)
        };
        if finished
            && self.shutdown_when_done
            && self.shutdown_at.is_none()
            && failed == 0
            && !eraseium::CANCEL.load(Ordering::Relaxed)
        {
            let started = std::process::Command::new("shutdown")
                .args(["/s", "/t", "60", "/c", "Eraseium finished shredding"])
                .creation_flags(0x0800_0000)
                .status()
                .is_ok_and(|s| s.success());
            if started {
                self.shutdown_at = Some(Instant::now());
            } else {
                self.shutdown_when_done = false;
            }
        }
        if self.shutdown_at.is_some() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        let to_tray = running && self.hide_to_tray && self._tray.is_some();
        MIN_TO_TRAY.store(to_tray, Ordering::Relaxed);
        if to_tray && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            set_window_visible(false);
            HIDDEN.store(true, Ordering::Relaxed);
        }
        if finished && HIDDEN.swap(false, Ordering::Relaxed) {
            show_window(&ctx);
        }
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if !running && !finished {
            let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
            self.add_paths(dropped);
        }
        ui.painter().rect_filled(ui.max_rect(), 0.0, BG);
        egui::Frame::new().inner_margin(Margin::symmetric(20, 16)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_height(ui.available_height());
            self.top_bar(ui);
            ui.add_space(10.0);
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
                    self.setup_screen(ui, &ctx, hovering);
                });
            }
        });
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
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip("Eraseium")
        .with_icon(icon)
        .build()
        .ok()?;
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
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = e
        {
            show_window(&c);
        }
    }));
    Some(tray)
}

fn main() -> eframe::Result {
    let mut app = App {
        items: vec![],
        method: Method::Nist,
        show_passes: false,
        understood: false,
        shutdown_when_done: false,
        clear_thumbs: false,
        shutdown_at: None,
        hide_to_tray: true,
        _tray: None,
        run_counter: 0,
        progress: Default::default(),
        logo: None,
        themed: false,
        autostart: None,
    };
    #[cfg(debug_assertions)]
    {
        app.autostart = std::env::var("ERASEIUM_AUTOSTART").ok().and_then(|id| Method::from_id(&id));
    }
    app.add_paths(std::env::args_os().skip(1).map(PathBuf::from));
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([640.0, 560.0])
            .with_min_inner_size([520.0, 440.0])
            .with_icon(egui::IconData {
                rgba: include_bytes!("../assets/icon64.rgba").to_vec(),
                width: 64,
                height: 64,
            }),
        ..Default::default()
    };
    eframe::run_native(
        "Eraseium",
        opts,
        Box::new(|cc| {
            app._tray = make_tray(&cc.egui_ctx);
            watch_minimize();
            #[cfg(debug_assertions)]
            if std::env::var_os("ERASEIUM_TRAYTEST").is_some() {
                let c = cc.egui_ctx.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(3));
                    set_window_visible(false);
                    std::thread::sleep(Duration::from_secs(3));
                    show_window(&c);
                });
            }
            Ok(Box::new(app))
        }),
    )
}
