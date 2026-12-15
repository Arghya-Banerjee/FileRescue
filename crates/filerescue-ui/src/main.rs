#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod theme;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, Vec2};
use filerescue_core::{
    list_drives, DeletedFile, DriveInfo, RecoveryHealth, RecoveryMode,
    RecoveryProgress, RecoveryStatus, RecoverySummary, RescueError, ScanProgress, ScanSession, ScanSource,
    ScanStage, SessionRecoveryPlan,
};
use theme::{
    apply_theme_visuals, configure_typography_and_spacing, lerp_color, paint_acrylic_backdrop,
    Palette, ThemeMode,
};

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1240.0, 800.0])
            .with_min_inner_size([940.0, 620.0])
            .with_title("FileRescue — Free Windows File Recovery"),
        ..Default::default()
    };

    eframe::run_native(
        "FileRescue",
        options,
        Box::new(|cc| {
            configure_typography_and_spacing(&cc.egui_ctx);
            apply_theme_visuals(&cc.egui_ctx, ThemeMode::System);
            Ok(Box::new(FileRescueApp::new(list_drives())))
        }),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CategoryFilter {
    All,
    FilesOnly,
    FoldersOnly,
    Photos,
    Documents,
    Videos,
    Archives,
}

impl CategoryFilter {
    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::FilesOnly => "Files",
            Self::FoldersOnly => "Folders",
            Self::Photos => "Photos",
            Self::Documents => "Docs",
            Self::Videos => "Videos",
            Self::Archives => "Archives",
        }
    }

    fn matches(self, item: &DeletedFile) -> bool {
        match self {
            Self::All => true,
            Self::FilesOnly => !item.is_dir,
            Self::FoldersOnly => item.is_dir,
            Self::Photos => {
                has_ext(&item.name, &["jpg", "jpeg", "png", "gif", "webp", "bmp", "heic", "raw"])
            }
            Self::Documents => has_ext(
                &item.name,
                &["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "md", "csv"],
            ),
            Self::Videos => has_ext(&item.name, &["mp4", "mkv", "mov", "avi", "wmv", "webm"]),
            Self::Archives => has_ext(&item.name, &["zip", "rar", "7z", "tar", "gz"]),
        }
    }
}

fn has_ext(name: &str, exts: &[&str]) -> bool {
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    exts.iter().any(|e| ext.eq_ignore_ascii_case(e))
}

enum WorkerEvent {
    ScanProgress(ScanProgress),
    ScanFinished(ScanSession),
    ScanCancelled,
    ScanFailed(String),
    RecoveryApproval(SessionRecoveryPlan),
    RecoveryProgress(RecoveryProgress),
    RecoveryFinished(RecoverySummary),
    RecoveryFailed(String),
}

enum BannerKind {
    Success,
    Error,
    Cancelled,
}

fn send_progress(
    tx: &mpsc::Sender<WorkerEvent>, ctx: &egui::Context, next_update: &mut Instant, event: WorkerEvent,
) {
    let now = Instant::now();
    if now >= *next_update {
        *next_update = now + Duration::from_millis(50);
        let _ = tx.send(event);
        ctx.request_repaint();
    }
}

struct FileRescueApp {
    theme_mode: ThemeMode,
    drives: Vec<DriveInfo>,
    selected_source: Option<ScanSource>,
    output_dir: Option<PathBuf>,
    preserve_structure: bool,
    salvage_readable_prefix: bool,

    // Scan state
    scanning: bool,
    scan_progress: Option<ScanProgress>,
    session: Option<Arc<ScanSession>>,
    selected_ids: HashSet<u64>,

    // Filters
    search_query: String,
    category_filter: CategoryFilter,
    no_conflict_only: bool,
    filtered_indices: Vec<usize>,
    filters_dirty: bool,

    // Recovery state
    recovering: bool,
    recovery_progress: Option<RecoveryProgress>,
    recovery_started_at: Option<Instant>,
    last_summary: Option<RecoverySummary>,
    recovery_details: Vec<String>,

    // Status / errors
    status_banner: Option<(BannerKind, String)>,
    pending_recovery: Option<SessionRecoveryPlan>,

    // Background channel & cancellation
    cancel_flag: Arc<AtomicBool>,
    rx: Option<mpsc::Receiver<WorkerEvent>>,
}

impl FileRescueApp {
    fn new(drives: Vec<DriveInfo>) -> Self {
        let selected_source = drives.first().map(|d| ScanSource::Drive(d.letter));
        Self {
            theme_mode: ThemeMode::System,
            drives,
            selected_source,
            output_dir: None,
            preserve_structure: true,
            salvage_readable_prefix: false,
            scanning: false,
            scan_progress: None,
            session: None,
            selected_ids: HashSet::new(),
            search_query: String::new(),
            category_filter: CategoryFilter::All,
            no_conflict_only: false,
            filtered_indices: Vec::new(),
            filters_dirty: true,
            recovering: false,
            recovery_progress: None,
            recovery_started_at: None,
            last_summary: None,
            recovery_details: Vec::new(),
            status_banner: None,
            pending_recovery: None,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            rx: None,
        }
    }

    fn refresh_drives(&mut self) {
        self.drives = list_drives();
    }

    fn select_source(&mut self, source: ScanSource) {
        if self.selected_source.as_ref() != Some(&source) {
            self.selected_source = Some(source);
            self.clear_scan();
        }
    }

    fn clear_scan(&mut self) {
        self.session = None;
        self.scan_progress = None;
        self.selected_ids.clear();
        self.filtered_indices.clear();
        self.filters_dirty = true;
        self.pending_recovery = None;
        self.last_summary = None;
        self.recovery_details.clear();
        self.status_banner = None;
    }

    fn rebuild_filter_if_needed(&mut self) {
        if !self.filters_dirty {
            return;
        }
        self.filters_dirty = false;
        let query = self.search_query.trim().to_ascii_lowercase();
        self.filtered_indices.clear();

        let Some(session) = &self.session else {
            return;
        };
        for (idx, item) in session.items().iter().enumerate() {
            if !self.category_filter.matches(item) {
                continue;
            }
            if self.no_conflict_only && item.health != RecoveryHealth::Good {
                continue;
            }
            if !query.is_empty()
                && !item.name.to_ascii_lowercase().contains(&query)
                && !item.path.to_ascii_lowercase().contains(&query)
            {
                continue;
            }
            self.filtered_indices.push(idx);
        }
    }

    fn start_scan(&mut self, ctx: &egui::Context) {
        if self.scanning || self.recovering || self.pending_recovery.is_some() {
            return;
        }
        let Some(source) = self.selected_source.clone() else {
            self.status_banner = Some((BannerKind::Error, "Please select a drive or disk image first.".into()));
            return;
        };

        self.clear_scan();
        self.scanning = true;

        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = cancel.clone();
        self.launch_worker(ctx, move |tx, ctx| {
            let mut next_update = Instant::now();
            let mut stage = None;
            match ScanSession::scan(source, &cancel, |progress| {
                if stage != Some(progress.stage) {
                    stage = Some(progress.stage);
                    next_update = Instant::now();
                }
                send_progress(tx, ctx, &mut next_update, WorkerEvent::ScanProgress(progress));
            }) {
                Ok(session) => WorkerEvent::ScanFinished(session),
                Err(RescueError::Cancelled) => WorkerEvent::ScanCancelled,
                Err(RescueError::AccessDenied) => WorkerEvent::ScanFailed(
                    "Access denied. Please restart FileRescue as Administrator to read raw drives."
                        .into(),
                ),
                Err(e) => WorkerEvent::ScanFailed(e.to_string()),
            }
        });
    }

    fn start_recovery(&mut self, ctx: &egui::Context) {
        if self.scanning || self.recovering || self.pending_recovery.is_some() {
            return;
        }
        let Some(session) = self.session.clone() else {
            return;
        };
        let Some(dest_dir) = self.output_dir.clone() else {
            self.status_banner = Some((BannerKind::Error, "Please choose an output folder first.".into()));
            return;
        };
        if self.selected_ids.is_empty() {
            self.status_banner =
                Some((BannerKind::Error, "No files or folders are checked for recovery.".into()));
            return;
        }

        let selected_ids = self.selected_ids.clone();
        let preserve_structure = self.preserve_structure;
        let mode = if self.salvage_readable_prefix {
            RecoveryMode::SalvageReadablePrefix
        } else {
            RecoveryMode::CompleteOnly
        };
        self.run_recovery(ctx, false, move || {
            session.plan_recovery_with_mode(&selected_ids, &dest_dir, preserve_structure, mode)
        });
    }

    fn run_recovery(
        &mut self,
        ctx: &egui::Context,
        approved: bool,
        prepare: impl FnOnce() -> Result<SessionRecoveryPlan, RescueError> + Send + 'static,
    ) {
        if self.scanning || self.recovering {
            return;
        }

        self.recovering = true;
        self.recovery_progress = None;
        self.recovery_started_at = Some(Instant::now());
        self.last_summary = None;
        self.recovery_details.clear();
        self.status_banner = None;

        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = cancel.clone();
        self.launch_worker(ctx, move |tx, ctx| {
            let mut next_update = Instant::now();
            match prepare() {
                Ok(plan) if plan.requires_confirmation() && !approved => {
                    WorkerEvent::RecoveryApproval(plan)
                }
                Ok(plan) => match plan.recover(approved, &cancel, |progress| {
                    send_progress(tx, ctx, &mut next_update, WorkerEvent::RecoveryProgress(progress));
                }) {
                    Ok(summary) => WorkerEvent::RecoveryFinished(summary),
                    Err(error) => WorkerEvent::RecoveryFailed(error.to_string()),
                },
                Err(error) => WorkerEvent::RecoveryFailed(error.to_string()),
            }
        });
    }

    fn launch_worker(
        &mut self,
        ctx: &egui::Context,
        work: impl FnOnce(&mpsc::Sender<WorkerEvent>, &egui::Context) -> WorkerEvent + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        match thread::Builder::new().spawn(move || {
            let event = work(&tx, &ctx);
            let _ = tx.send(event);
            ctx.request_repaint();
        }) {
            Ok(_) => self.rx = Some(rx),
            Err(error) => self.worker_failed(format!("The background job could not start ({error}).")),
        }
    }

    fn worker_failed(&mut self, message: String) {
        self.rx = None;
        self.scanning = false;
        self.recovering = false;
        self.recovery_started_at = None;
        self.status_banner = Some((BannerKind::Error, message));
    }

    fn poll_worker(&mut self) {
        let Some(rx) = self.rx.take() else {
            return;
        };
        loop {
            let ev = match rx.try_recv() {
                Ok(event) => event,
                Err(mpsc::TryRecvError::Empty) => {
                    self.rx = Some(rx);
                    return;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.worker_failed("The background job ended before reporting a result.".into());
                    return;
                }
            };
            match ev {
                WorkerEvent::ScanProgress(p) => {
                    self.scan_progress = Some(p);
                }
                WorkerEvent::ScanFinished(session) => {
                    self.scanning = false;
                    let count = session.items().len();
                    let cancelled = session.cancelled();
                    self.session = Some(Arc::new(session));
                    self.filters_dirty = true;
                    self.status_banner = Some(if cancelled {
                        (BannerKind::Cancelled, format!("Scan cancelled. {count} deleted items were ready to show."))
                    } else {
                        (BannerKind::Success, format!("Scan complete. Found {count} deleted items."))
                    });
                    return;
                }
                WorkerEvent::ScanCancelled => {
                    self.scanning = false;
                    self.status_banner = Some((BannerKind::Cancelled, "Scan cancelled.".into()));
                    return;
                }
                WorkerEvent::ScanFailed(msg) | WorkerEvent::RecoveryFailed(msg) => {
                    self.worker_failed(msg);
                    return;
                }
                WorkerEvent::RecoveryProgress(p) => {
                    self.recovery_progress = Some(p);
                }
                WorkerEvent::RecoveryFinished(summary) => {
                    self.recovering = false;
                    self.recovery_started_at = None;
                    let (mut partial, mut failed, mut skipped, mut cancelled) = (0, 0, 0, 0);
                    for outcome in &summary.outcomes {
                        match &outcome.status {
                            RecoveryStatus::Complete { path, sha256: Some(sha256), .. } => {
                                self.recovery_details.push(format!("Exported · {} · SHA-256 {} · Original unverified",
                                    path.display(), digest_hex(sha256)));
                            }
                            RecoveryStatus::Complete { .. } => {}
                            RecoveryStatus::Partial { path, bytes, reason, sha256 } => {
                                partial += 1;
                                self.recovery_details.push(format!("Partial · {} saved as {} ({}) — {reason} · SHA-256 {}",
                                    outcome.source_path, path.display(), format_bytes(*bytes), digest_hex(sha256)));
                            }
                            RecoveryStatus::Failed { reason } => {
                                failed += 1;
                                self.recovery_details.push(format!("Failed · {} — {reason}", outcome.source_path));
                            }
                            RecoveryStatus::Skipped { reason } => {
                                skipped += 1;
                                self.recovery_details.push(format!("Skipped · {} — {reason}", outcome.source_path));
                            }
                            RecoveryStatus::Cancelled => cancelled += 1,
                        }
                    }
                    let (kind, title) = if summary.cancelled {
                        (BannerKind::Cancelled, "Recovery cancelled")
                    } else if failed + skipped + partial != 0 {
                        (BannerKind::Error, "Recovery finished with issues")
                    } else {
                        (BannerKind::Success, "Export complete")
                    };
                    let msg = format!(
                        "{title} · {} files · {} folders · {partial} partial · {failed} failed · {skipped} skipped · {cancelled} cancelled\n{} handled · {} written · {} committed",
                        summary.recovered_files, summary.recovered_dirs,
                        format_bytes(summary.bytes_handled), format_bytes(summary.bytes_written),
                        format_bytes(summary.bytes_committed),
                    );
                    self.last_summary = Some(summary);
                    self.status_banner = Some((kind, msg));
                    return;
                }
                WorkerEvent::RecoveryApproval(plan) => {
                    self.recovering = false;
                    self.recovery_started_at = None;
                    if self.cancel_flag.load(Ordering::Relaxed) {
                        self.status_banner = Some((BannerKind::Cancelled, "Recovery cancelled.".into()));
                    } else {
                        self.pending_recovery = Some(plan);
                    }
                    return;
                }
            }
        }
    }

    fn toggle_item_selection(&mut self, item_idx: usize, checked: bool) {
        let Some(session) = &self.session else {
            return;
        };
        let item = &session.items()[item_idx];
        let id = item.id;
        let is_dir = item.is_dir;
        let folder_prefix = if is_dir {
            Some(format!("{}\\", item.path.trim_end_matches(['\\', '/'])))
        } else {
            None
        };

        if checked {
            self.selected_ids.insert(id);
        } else {
            self.selected_ids.remove(&id);
        }

        // Checking or unchecking a folder also checks/unchecks all discovered items inside it.
        if let Some(prefix) = folder_prefix {
            let prefix_lower = prefix.to_ascii_lowercase();
            for other in session.items() {
                if other.path.to_ascii_lowercase().starts_with(&prefix_lower) {
                    if checked {
                        self.selected_ids.insert(other.id);
                    } else {
                        self.selected_ids.remove(&other.id);
                    }
                }
            }
        }
    }
}

impl eframe::App for FileRescueApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_worker();
        self.rebuild_filter_if_needed();

        let p = apply_theme_visuals(ctx, self.theme_mode);
        let busy = self.scanning || self.recovering || self.pending_recovery.is_some();
        let cancelling = self.cancel_flag.load(Ordering::Relaxed);

        // Subtle breathing pulse only while scanning or recovering
        let pulse = if busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(32));
            let t = ctx.input(|i| i.time) as f32;
            (t * 2.2).sin() * 0.5 + 0.5
        } else {
            0.0
        };

        paint_acrylic_backdrop(ctx, &p, pulse);

        // Top Acrylic Header Bar (borderless translucent)
        egui::TopBottomPanel::top("top_header")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(p.glass_bar)
                    .inner_margin(Margin::symmetric(20, 12)),
            )
            .exact_height(64.0)
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    egui::Frame::new()
                        .fill(p.accent_soft)
                        .corner_radius(10)
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.label(RichText::new("FR").size(15.0).strong().color(p.accent));
                        });

                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(
                            RichText::new("FileRescue")
                                .size(21.0)
                                .strong()
                                .color(p.text_primary),
                        );
                        ui.label(
                            RichText::new("Free & Open-Source Windows File Recovery")
                                .size(13.0)
                                .color(p.text_muted),
                        );
                    });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let refresh_btn = egui::Button::new(
                            RichText::new("Refresh Drives")
                                .size(14.0)
                                .strong()
                                .color(p.text_primary),
                        )
                        .fill(p.glass_button)
                        .stroke(Stroke::NONE)
                        .corner_radius(10)
                        .min_size(Vec2::new(134.0, 36.0));
                        if ui.add_enabled(!busy, refresh_btn).clicked() {
                            self.refresh_drives();
                        }

                        ui.add_space(10.0);

                        // Theme Mode Segmented Pill (System | Dark | Light)
                        egui::Frame::new()
                            .fill(p.glass_card)
                            .corner_radius(10)
                            .inner_margin(Margin::same(3))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 3.0;
                                    for mode in ThemeMode::ALL {
                                        let active = self.theme_mode == mode;
                                        let anim = ctx.animate_bool_responsive(
                                            egui::Id::new(("theme_mode", mode as u8)),
                                            active,
                                        );
                                        let bg = lerp_color(Color32::TRANSPARENT, p.accent, anim);
                                        let fg = lerp_color(p.text_secondary, p.text_on_accent, anim);
                                        let btn = egui::Button::new(
                                            RichText::new(mode.label())
                                                .size(13.0)
                                                .strong()
                                                .color(fg),
                                        )
                                        .fill(bg)
                                        .stroke(Stroke::NONE)
                                        .corner_radius(8)
                                        .min_size(Vec2::new(64.0, 28.0));
                                        if ui.add(btn).clicked() {
                                            self.theme_mode = mode;
                                        }
                                    }
                                });
                            });
                    });
                });
            });

        // Left Acrylic Sidebar: Drive & Output Controls (borderless translucent)
        egui::SidePanel::left("sidebar")
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(p.glass_panel)
                    .inner_margin(Margin::symmetric(16, 14)),
            )
            .exact_width(342.0)
            .show(ctx, |ui| {
                step_header(ui, "1", "Select Source Drive", &p);
                ui.add_space(8.0);

                let mut clicked_drive = None;
                egui::ScrollArea::vertical()
                    .id_salt("drive_list_scroll")
                    .max_height(268.0)
                    .show(ui, |ui| {
                        for drive in &self.drives {
                            let is_selected = matches!(
                                self.selected_source,
                                Some(ScanSource::Drive(l)) if l == drive.letter
                            );
                            let sel_t = ctx.animate_bool_responsive(
                                egui::Id::new(("drive_sel", drive.letter)),
                                is_selected,
                            );

                            let hover_id = ui.make_persistent_id(("drive_hover", drive.letter));
                            let was_hovered = ui.ctx().memory(|m| {
                                m.data.get_temp::<bool>(hover_id).unwrap_or(false)
                            });
                            let hover_t = ctx.animate_bool_responsive(hover_id, was_hovered);
                            let base_fill = lerp_color(p.glass_card, p.glass_card_hover, hover_t);
                            let fill = lerp_color(base_fill, p.glass_card_selected, sel_t);
                            let border = if is_selected {
                                Stroke::new(1.5_f32, p.border_accent)
                            } else {
                                Stroke::NONE
                            };

                            let resp = egui::Frame::new()
                                .fill(fill)
                                .stroke(border)
                                .corner_radius(12)
                                .inner_margin(Margin::symmetric(12, 10))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        let title = if drive.label.is_empty() {
                                            format!("{}:\\ ({})", drive.letter, drive.kind.label())
                                        } else {
                                            format!("{}:\\ {}", drive.letter, drive.label)
                                        };
                                        ui.label(
                                            RichText::new(title)
                                                .size(15.0)
                                                .strong()
                                                .color(p.text_primary),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if !drive.filesystem.is_empty() {
                                                    pill_badge(
                                                        ui,
                                                        &drive.filesystem,
                                                        p.accent_soft,
                                                        p.accent,
                                                    );
                                                }
                                            },
                                        );
                                    });
                                    ui.add_space(3.0);
                                    ui.label(
                                        RichText::new(format!(
                                            "{} free of {}",
                                            format_bytes(drive.free_bytes),
                                            format_bytes(drive.total_bytes)
                                        ))
                                        .size(13.0)
                                        .color(p.text_secondary),
                                    );
                                    ui.label(RichText::new(format!("{} · {}",
                                        drive.storage.trim_label(), drive.storage.seek_label()))
                                        .size(12.5).color(p.text_secondary))
                                        .on_hover_text("Device properties are independent of deleted-file content.");
                                })
                                .response;

                            let click_resp = resp.interact(egui::Sense::click());
                            let hovered_now = click_resp.hovered();
                            ui.ctx().memory_mut(|m| m.data.insert_temp(hover_id, hovered_now));
                            if !busy && click_resp.clicked() {
                                clicked_drive = Some(drive.letter);
                            }
                            ui.add_space(6.0);
                        }
                    });
                if let Some(letter) = clicked_drive {
                    self.select_source(ScanSource::Drive(letter));
                }

                ui.add_space(4.0);
                let img_btn = egui::Button::new(
                    RichText::new("Load Disk Image (.img)...")
                        .size(14.0)
                        .strong()
                        .color(p.text_primary),
                )
                .fill(p.glass_button)
                .stroke(Stroke::NONE)
                .corner_radius(10)
                .min_size(Vec2::new(ui.available_width(), 36.0));
                if ui.add_enabled(!busy, img_btn).clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("Raw Disk Image", &["img", "raw", "bin"])
                        .pick_file()
                    {
                        self.select_source(ScanSource::Image(path));
                    }
                }

                if let Some(ScanSource::Image(path)) = &self.selected_source {
                    ui.add_space(6.0);
                    egui::Frame::new()
                        .fill(p.info_bg)
                        .corner_radius(8)
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(format!("Image: {}", path.display()))
                                    .size(13.0)
                                    .strong()
                                    .color(p.info),
                            );
                        });
                }

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    let scan_fill = if self.scanning {
                        lerp_color(p.accent, p.accent_hover, pulse)
                    } else {
                        p.accent
                    };
                    let scan_w = if self.scanning {
                        (ui.available_width() - 94.0).max(160.0)
                    } else {
                        ui.available_width()
                    };
                    let scan_btn = egui::Button::new(
                        RichText::new(if self.scanning && cancelling {
                            "Cancelling scan..."
                        } else if self.scanning {
                            "Scanning..."
                        } else {
                            "Scan for Deleted Files"
                        })
                        .size(15.0)
                        .strong()
                        .color(p.text_on_accent),
                    )
                    .fill(scan_fill)
                    .stroke(Stroke::NONE)
                    .corner_radius(10)
                    .min_size(Vec2::new(scan_w, 42.0));

                    if ui
                        .add_enabled(!busy && self.selected_source.is_some(), scan_btn)
                        .clicked()
                    {
                        self.start_scan(ctx);
                    }
                    if self.scanning {
                        let cancel_btn = egui::Button::new(
                            RichText::new("Cancel")
                                .size(14.0)
                                .strong()
                                .color(p.text_primary),
                        )
                        .fill(p.glass_button)
                        .stroke(Stroke::NONE)
                        .corner_radius(10)
                        .min_size(Vec2::new(86.0, 42.0));
                        if ui.add_enabled(!cancelling, cancel_btn).clicked() {
                            self.cancel_flag.store(true, Ordering::Relaxed);
                        }
                    }
                });

                if let Some(session) = &self.session {
                    let age = observation_age(session.allocation_observed_at());
                    let observation = match session.storage_capabilities() {
                        Some(storage) => format!("Live volume · {} · {} (observed {}) · Bitmap observed {}",
                            storage.trim_label(), storage.seek_label(), observation_age(storage.observed_at), age),
                        None => format!("Volume image · Bitmap observed {age}"),
                    };
                    ui.label(RichText::new(observation).size(12.5).color(p.text_secondary));
                }

                if let Some(prog) = &self.scan_progress {
                    if self.scanning {
                        ui.add_space(8.0);
                        let stage = match prog.stage {
                            ScanStage::Preparing => "Checking NTFS geometry".into(),
                            ScanStage::ReadingBitmap => "Reading allocation bitmap".into(),
                            ScanStage::ResolvingPaths => "Resolving paths and checking allocation".into(),
                            ScanStage::ReadingRecords => {
                                let frac = prog.records_scanned as f32 / prog.total_records.max(1) as f32;
                                ui.add(egui::ProgressBar::new(frac).desired_height(18.0).show_percentage());
                                format!(
                                "Records: {} / {}   |   Found: {}",
                                prog.records_scanned, prog.total_records, prog.deleted_found
                                )
                            }
                        };
                        ui.label(RichText::new(stage).size(13.0).color(p.text_secondary));
                    }
                }

                ui.add_space(18.0);

                // Step 2 Header
                step_header(ui, "2", "Output Destination", &p);
                ui.add_space(8.0);

                let out_text = match &self.output_dir {
                    Some(dir) => dir.display().to_string(),
                    None => "No output folder chosen yet".to_string(),
                };
                egui::Frame::new()
                    .fill(p.glass_card)
                    .corner_radius(10)
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(out_text)
                                .size(13.5)
                                .color(if self.output_dir.is_some() {
                                    p.text_primary
                                } else {
                                    p.text_muted
                                }),
                        );
                    });

                ui.add_space(8.0);
                let out_btn = egui::Button::new(
                    RichText::new("Choose Output Folder...")
                        .size(14.0)
                        .strong()
                        .color(p.text_primary),
                )
                .fill(p.glass_button)
                .stroke(Stroke::NONE)
                .corner_radius(10)
                .min_size(Vec2::new(ui.available_width(), 36.0));
                if ui.add_enabled(!busy, out_btn).clicked() {
                    if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                        self.output_dir = Some(folder);
                    }
                }

                ui.add_space(8.0);
                ui.checkbox(
                    &mut self.preserve_structure,
                    RichText::new("Preserve original folder structure")
                        .size(14.0)
                        .color(p.text_primary),
                );
                ui.add_enabled(!busy, egui::Checkbox::new(
                    &mut self.salvage_readable_prefix, "Keep readable prefixes as .partial files",
                )).on_hover_text("If a source read fails, save the fully copied prefix as a separate partial file.");
            });

        // Bottom Acrylic Action Bar
        egui::TopBottomPanel::bottom("bottom_bar")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(p.glass_bar)
                    .inner_margin(Margin::symmetric(20, 12)),
            )
            .exact_height(68.0)
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    let selected_count = self.selected_ids.len();
                    let selected_bytes: u64 = self
                        .session
                        .as_deref()
                        .into_iter()
                        .flat_map(ScanSession::items)
                        .filter(|it| self.selected_ids.contains(&it.id))
                        .map(|it| it.size_bytes)
                        .sum();

                    ui.label(
                        RichText::new(format!(
                            "Selected: {} item(s) ({})",
                            selected_count,
                            format_bytes(selected_bytes)
                        ))
                        .size(15.0)
                        .strong()
                        .color(p.text_primary),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let can_recover = !busy && selected_count > 0 && self.output_dir.is_some();
                        let rec_fill = if self.recovering {
                            lerp_color(p.emerald, p.emerald_hover, pulse)
                        } else {
                            p.emerald
                        };
                        let btn = egui::Button::new(
                            RichText::new(if self.recovering {
                                format!("Recovering ({selected_count})...")
                            } else {
                                format!("Recover Selected ({selected_count})")
                            })
                            .size(15.0)
                            .strong()
                            .color(p.text_on_accent),
                        )
                        .fill(rec_fill)
                        .stroke(Stroke::NONE)
                        .corner_radius(10)
                        .min_size(Vec2::new(214.0, 42.0));

                        if ui.add_enabled(can_recover, btn).clicked() {
                            self.start_recovery(ctx);
                        }

                        if self.last_summary.is_some() {
                            if let Some(out) = &self.output_dir {
                                ui.add_space(6.0);
                                let open_btn = egui::Button::new(
                                    RichText::new("Open Output Folder")
                                        .size(14.0)
                                        .strong()
                                        .color(p.text_primary),
                                )
                                .fill(p.glass_button)
                                .stroke(Stroke::NONE)
                                .corner_radius(10)
                                .min_size(Vec2::new(164.0, 38.0));
                                if ui.add(open_btn).clicked() {
                                    let _ = std::process::Command::new("explorer.exe").arg(out).spawn();
                                }
                            }
                        }
                    });
                });
            });

        // Recovery progress while the worker is active.
        if self.recovering {
            egui::TopBottomPanel::bottom("recovery_progress_bar")
                .show_separator_line(false)
                .frame(
                    egui::Frame::new()
                        .fill(p.glass_panel)
                        .inner_margin(Margin::symmetric(20, 12)),
                )
                .show(ctx, |ui| {
                    let progress = self.recovery_progress.as_ref();
                    let frac = progress.map_or(0.0, recovery_fraction);
                    let elapsed_secs = self
                        .recovery_started_at
                        .map(|t| t.elapsed().as_secs_f32())
                        .unwrap_or(0.0);

                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(if cancelling { "Cancelling recovery..." } else { "Recovering Files" })
                                .size(15.0)
                                .strong()
                                .color(p.emerald),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let cancel_rec_btn = egui::Button::new(
                                RichText::new("Cancel Recovery")
                                    .size(13.5)
                                    .strong()
                                    .color(p.danger),
                            )
                            .fill(p.danger_bg)
                            .stroke(Stroke::NONE)
                            .corner_radius(8)
                            .min_size(Vec2::new(132.0, 30.0));
                            if ui.add_enabled(!cancelling, cancel_rec_btn).clicked() {
                                self.cancel_flag.store(true, Ordering::Relaxed);
                            }
                            ui.add_space(12.0);
                            ui.label(
                                RichText::new(format!("Elapsed {}", format_duration(elapsed_secs)))
                                    .size(13.5)
                                    .strong()
                                    .color(p.text_primary),
                            );
                        });
                    });
                    if let Some(progress) = progress {
                        ui.label(format!("{} / {} items finished · {} handled · {} written · {} committed",
                            progress.items_finished, progress.total_items, format_bytes(progress.bytes_handled),
                            format_bytes(progress.bytes_written), format_bytes(progress.bytes_committed)));
                        ui.add(egui::Label::new(progress.current_name.as_str()).truncate())
                            .on_hover_text(progress.current_name.as_str());
                    } else {
                        ui.label("Preparing recovery...");
                    }
                    ui.add_space(6.0);
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .desired_width(ui.available_width())
                            .desired_height(16.0)
                            .fill(p.emerald)
                            .animate(true),
                    );
                });
        }

        // Central Panel: Search, Filters, and Virtual-Scrolled File Table
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(Color32::TRANSPARENT)
                    .inner_margin(Margin::same(16)),
            )
            .show(ctx, |ui| {
                // Status Banner
                if let Some((kind, msg)) = &self.status_banner {
                    let (fill, text_c) = match kind {
                        BannerKind::Success => (p.emerald_soft, p.emerald_hover),
                        BannerKind::Error => (p.danger_bg, p.danger),
                        BannerKind::Cancelled => (p.amber_bg, p.amber),
                    };
                    egui::Frame::new()
                        .fill(fill)
                        .corner_radius(12)
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(msg).size(14.5).strong().color(text_c));
                            if !self.recovery_details.is_empty() {
                                ui.collapsing("File details", |ui| {
                                    let row_height = ui.text_style_height(&egui::TextStyle::Body);
                                    egui::ScrollArea::vertical().max_height(144.0)
                                        .show_rows(ui, row_height, self.recovery_details.len(), |ui, rows| {
                                            for row in rows {
                                                let detail = self.recovery_details[row].as_str();
                                                ui.add(egui::Label::new(detail).truncate()).on_hover_text(detail);
                                            }
                                        });
                                });
                            }
                        });
                    ui.add_space(10.0);
                }

                // Borderless Translucent Filter & Search Bar
                egui::Frame::new()
                    .fill(p.glass_card)
                    .corner_radius(12)
                    .inner_margin(Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new("Search:")
                                    .size(14.0)
                                    .strong()
                                    .color(p.text_secondary),
                            );
                            let search_edit = egui::TextEdit::singleline(&mut self.search_query)
                                .hint_text("Filename or path...")
                                .text_color(p.text_primary)
                                .desired_width(240.0)
                                .min_size(Vec2::new(240.0, 30.0));
                            if ui.add(search_edit).changed() {
                                self.filters_dirty = true;
                            }

                            ui.add_space(6.0);
                            for cat in [
                                CategoryFilter::All,
                                CategoryFilter::FilesOnly,
                                CategoryFilter::FoldersOnly,
                                CategoryFilter::Photos,
                                CategoryFilter::Documents,
                                CategoryFilter::Videos,
                                CategoryFilter::Archives,
                            ] {
                                let selected = self.category_filter == cat;
                                let anim = ctx.animate_bool_responsive(
                                    egui::Id::new(("cat_filter", cat as u8)),
                                    selected,
                                );
                                let fill = lerp_color(p.glass_button, p.accent, anim);
                                let fg = lerp_color(p.text_secondary, p.text_on_accent, anim);
                                let chip = egui::Button::new(
                                    RichText::new(cat.label()).size(13.5).strong().color(fg),
                                )
                                .fill(fill)
                                .stroke(Stroke::NONE)
                                .corner_radius(8)
                                .min_size(Vec2::new(0.0, 30.0));
                                if ui.add(chip).clicked() {
                                    self.category_filter = cat;
                                    self.filters_dirty = true;
                                }
                            }

                            ui.add_space(6.0);
                            if ui
                                .checkbox(
                                    &mut self.no_conflict_only,
                                    RichText::new("No Allocation Conflict")
                                        .size(14.0)
                                        .color(p.text_primary),
                                )
                                .changed()
                            {
                                self.filters_dirty = true;
                            }
                        });
                    });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("Showing {} item(s)", self.filtered_indices.len()))
                            .size(13.5)
                            .strong()
                            .color(p.text_secondary),
                    );
                    ui.add_space(8.0);
                    let sel_all_btn = egui::Button::new(
                        RichText::new("Select All Visible")
                            .size(13.0)
                            .strong()
                            .color(p.text_primary),
                    )
                    .fill(p.glass_button)
                    .stroke(Stroke::NONE)
                    .corner_radius(8)
                    .min_size(Vec2::new(132.0, 30.0));
                    if ui.add(sel_all_btn).clicked() {
                        if let Some(session) = &self.session {
                            self.selected_ids.extend(
                                self.filtered_indices.iter().map(|&idx| session.items()[idx].id),
                            );
                        }
                    }

                    let clear_btn = egui::Button::new(
                        RichText::new("Clear Selection")
                            .size(13.0)
                            .strong()
                            .color(p.text_primary),
                    )
                    .fill(p.glass_button)
                    .stroke(Stroke::NONE)
                    .corner_radius(8)
                    .min_size(Vec2::new(124.0, 30.0));
                    if ui.add(clear_btn).clicked() {
                        self.selected_ids.clear();
                    }
                });
                ui.add_space(10.0);

                let session = self.session.clone();
                let items = session.as_deref().map_or(&[][..], ScanSession::items);
                if items.is_empty() && !self.scanning {
                    ui.centered_and_justified(|ui| {
                        egui::Frame::new()
                            .fill(p.glass_card)
                            .corner_radius(18)
                            .inner_margin(Margin::symmetric(34, 30))
                            .show(ui, |ui| {
                                ui.set_max_width(480.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new("Ready to Rescue Deleted Files")
                                            .size(20.0)
                                            .strong()
                                            .color(p.text_primary),
                                    );
                                    ui.add_space(8.0);
                                    ui.label(
                                        RichText::new(
                                            "Select a drive or disk image on the left and click \"Scan for Deleted Files\".",
                                        )
                                        .size(14.5)
                                        .color(p.text_secondary),
                                    );
                                    ui.add_space(14.0);
                                    ui.label(
                                        RichText::new(
                                            "Tip: Always recover files to a different drive or USB stick when possible.",
                                        )
                                        .size(13.5)
                                        .strong()
                                        .color(p.amber),
                                    );
                                });
                            });
                    });
                    return;
                }

                // Borderless Translucent Table Container
                egui::Frame::new()
                    .fill(p.glass_panel)
                    .corner_radius(14)
                    .inner_margin(Margin::same(0))
                    .show(ui, |ui| {
                        // Table Header
                        egui::Frame::new()
                            .fill(p.glass_table_header)
                            .corner_radius(CornerRadius {
                                nw: 14,
                                ne: 14,
                                sw: 0,
                                se: 0,
                            })
                            .inner_margin(Margin::symmetric(12, 9))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.add_sized([30.0, 20.0], egui::Label::new(""));
                                    ui.add_sized(
                                        [58.0, 20.0],
                                        egui::Label::new(
                                            RichText::new("Type")
                                                .size(13.5)
                                                .strong()
                                                .color(p.text_secondary),
                                        ),
                                    );
                                    ui.add_sized(
                                        [220.0, 20.0],
                                        egui::Label::new(
                                            RichText::new("Name")
                                                .size(13.5)
                                                .strong()
                                                .color(p.text_secondary),
                                        ),
                                    );
                                    ui.add_sized(
                                        [96.0, 20.0],
                                        egui::Label::new(
                                            RichText::new("Size")
                                                .size(13.5)
                                                .strong()
                                                .color(p.text_secondary),
                                        ),
                                    );
                                    ui.add_sized(
                                        [100.0, 20.0],
                                        egui::Label::new(
                                            RichText::new("Allocation")
                                                .size(13.5)
                                                .strong()
                                                .color(p.text_secondary),
                                        ),
                                    );
                                    ui.label(
                                        RichText::new("Original Path")
                                            .size(13.5)
                                            .strong()
                                            .color(p.text_secondary),
                                    );
                                });
                            });

                        // Virtual-scrolled Rows (handles 100k+ items smoothly)
                        let row_height = 34.0;
                        let total_rows = self.filtered_indices.len();
                        let mut pending_toggle: Option<(usize, bool)> = None;

                        egui::ScrollArea::vertical()
                            .id_salt("results_table")
                            .auto_shrink([false, false])
                            .show_rows(ui, row_height, total_rows, |ui, row_range| {
                                for row in row_range {
                                    let item_idx = self.filtered_indices[row];
                                    let item = &items[item_idx];
                                    let mut checked = self.selected_ids.contains(&item.id);

                                    let base_bg = if row % 2 == 0 {
                                        p.glass_table_even
                                    } else {
                                        p.glass_table_odd
                                    };

                                    let row_id = ui.make_persistent_id(("row_hover", item.id));
                                    let was_hovered = ui.ctx().memory(|m| {
                                        m.data.get_temp::<bool>(row_id).unwrap_or(false)
                                    });
                                    let hover_t = ctx.animate_bool_responsive(row_id, was_hovered);
                                    let bg = lerp_color(base_bg, p.glass_table_hover, hover_t);

                                    let frame_resp = egui::Frame::new()
                                        .fill(bg)
                                        .inner_margin(Margin::symmetric(12, 4))
                                        .show(ui, |ui| {
                                            ui.set_min_height(row_height - 8.0);
                                            ui.horizontal(|ui| {
                                                if ui.checkbox(&mut checked, "").changed() {
                                                    pending_toggle = Some((item_idx, checked));
                                                }

                                                let (kind_tag, kind_bg, kind_fg) = if item.is_dir {
                                                    ("DIR", p.accent_soft, p.info)
                                                } else {
                                                    ("FILE", p.glass_button, p.text_secondary)
                                                };
                                                ui.allocate_ui(Vec2::new(58.0, 22.0), |ui| {
                                                    pill_badge(ui, kind_tag, kind_bg, kind_fg);
                                                });

                                                ui.add_sized(
                                                    [220.0, 22.0],
                                                    egui::Label::new(
                                                        RichText::new(&item.name)
                                                            .size(14.0)
                                                            .color(p.text_primary),
                                                    )
                                                    .truncate(),
                                                );

                                                let size_str = if item.is_dir {
                                                    "—".to_string()
                                                } else {
                                                    format_bytes(item.size_bytes)
                                                };
                                                ui.add_sized(
                                                    [96.0, 22.0],
                                                    egui::Label::new(
                                                        RichText::new(size_str)
                                                            .size(13.5)
                                                            .color(p.text_secondary),
                                                    ),
                                                );

                                                let (health_bg, health_fg) = match item.health {
                                                    RecoveryHealth::Good => {
                                                        (p.emerald_soft, p.emerald_hover)
                                                    }
                                                    RecoveryHealth::PartiallyOverwritten => {
                                                        (p.amber_bg, p.amber)
                                                    }
                                                    RecoveryHealth::Overwritten => {
                                                        (p.danger_bg, p.danger)
                                                    }
                                                    RecoveryHealth::Unknown => {
                                                        (p.glass_button, p.text_muted)
                                                    }
                                                };
                                                ui.allocate_ui(Vec2::new(100.0, 22.0), |ui| {
                                                    pill_badge(
                                                        ui,
                                                        item.health.label(),
                                                        health_bg,
                                                        health_fg,
                                                    );
                                                }).response.on_hover_text(format!(
                                                    "Mapped clusters: {} free, {} allocated, {} unknown\nLogical bytes: {} sparse, {} uninitialized, {} missing\nOriginal content unverified",
                                                    item.allocation.clusters.free, item.allocation.clusters.reused,
                                                    item.allocation.clusters.unknown, item.allocation.sparse_bytes,
                                                    item.allocation.uninitialized_bytes, item.allocation.missing_bytes,
                                                ));

                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&item.path)
                                                            .size(13.0)
                                                            .color(p.text_muted),
                                                    )
                                                    .truncate(),
                                                );
                                            });
                                        })
                                        .response;

                                    let hovered_now = frame_resp.hovered();
                                    ui.ctx().memory_mut(|m| m.data.insert_temp(row_id, hovered_now));
                                }
                            });

                        if let Some((idx, checked)) = pending_toggle {
                            self.toggle_item_selection(idx, checked);
                        }
                    });
            });

        if let Some(plan) = &self.pending_recovery {
            let mut proceed = false;
            let mut close = false;

            let modal = egui::Modal::new(egui::Id::new("same_volume_recovery"))
                .frame(
                    egui::Frame::new()
                        .fill(p.glass_modal)
                        .stroke(Stroke::new(1.5_f32, p.amber_border))
                        .corner_radius(16)
                        .inner_margin(Margin::same(22)),
                )
                .show(ctx, |ui| {
                    ui.set_width(460.0);
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(p.amber_bg)
                        .corner_radius(10)
                        .inner_margin(Margin::symmetric(14, 12))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(
                                    "Your output folder is on the volume you scanned.",
                                )
                                .size(15.5)
                                .strong()
                                .color(p.amber),
                            );
                        });
                    ui.add_space(12.0);
                    ui.label(plan.destination().display().to_string());
                    ui.label(
                        RichText::new(
                            "Writing here can overwrite the deleted data you are trying to recover.",
                        )
                        .size(14.5)
                        .color(p.text_primary),
                    );
                    ui.add_space(18.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let proceed_btn = egui::Button::new(
                                RichText::new("Recover Anyway")
                                    .size(14.5)
                                    .strong()
                                    .color(Color32::from_rgb(17, 24, 39)),
                            )
                            .fill(Color32::from_rgb(250, 204, 21))
                            .stroke(Stroke::NONE)
                            .corner_radius(10)
                            .min_size(Vec2::new(150.0, 38.0));
                            if ui.add(proceed_btn).clicked() {
                                proceed = true;
                                close = true;
                            }

                            ui.add_space(8.0);
                            let cancel_btn = egui::Button::new(
                                RichText::new("Cancel")
                                    .size(14.5)
                                    .strong()
                                    .color(p.text_primary),
                            )
                            .fill(p.glass_button)
                            .stroke(Stroke::NONE)
                            .corner_radius(10)
                            .min_size(Vec2::new(104.0, 38.0));
                            if ui.add(cancel_btn).clicked() {
                                close = true;
                            }
                        });
                    });
                });

            if close || modal.should_close() {
                let plan = self.pending_recovery.take();
                if let (true, Some(plan)) = (proceed, plan) {
                    self.run_recovery(ctx, true, move || Ok(plan));
                }
            }
        }
    }
}

fn step_header(ui: &mut egui::Ui, num: &str, title: &str, p: &Palette) {
    ui.horizontal(|ui| {
        egui::Frame::new()
            .fill(p.accent_soft)
            .corner_radius(8)
            .inner_margin(Margin::symmetric(8, 2))
            .show(ui, |ui| {
                ui.label(RichText::new(num).size(13.5).strong().color(p.accent));
            });
        ui.label(
            RichText::new(title)
                .size(16.0)
                .strong()
                .color(p.text_primary),
        );
    });
}

fn pill_badge(ui: &mut egui::Ui, text: &str, bg: Color32, fg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(6)
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(12.0).strong().color(fg));
        });
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let b = bytes as f64;
    if b >= TB {
        format!("{:.2} TB", b / TB)
    } else if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn recovery_fraction(progress: &RecoveryProgress) -> f32 {
    let active = if progress.items_finished < progress.current_index && progress.current_size != 0 {
        (progress.current_bytes_written as f32 / progress.current_size as f32).min(0.99)
    } else {
        0.0
    };
    (progress.items_finished as f32 + active) / progress.total_items.max(1) as f32
}

#[cfg(test)]
mod worker_tests {
    use super::*;
    use filerescue_core::RecoveryOutcome;

    #[test]
    fn fr007_worker_disconnect_releases_scan_and_recovery_busy_states() {
        for scanning in [true, false] {
            let mut app = FileRescueApp::new(Vec::new());
            let (tx, rx) = mpsc::channel();
            app.scanning = scanning;
            app.recovering = !scanning;
            app.rx = Some(rx);
            app.poll_worker();
            assert!(app.rx.is_some(), "an empty connected channel should remain active");
            drop(tx);

            app.poll_worker();
            assert!(!app.scanning && !app.recovering);
            assert!(app.rx.is_none());
            assert!(matches!(app.status_banner, Some((BannerKind::Error, ref message)) if message.contains("before reporting a result")));
        }
    }

    #[test]
    fn fr007_terminal_result_survives_disconnect_and_lists_each_error() {
        let mut app = FileRescueApp::new(Vec::new());
        let (tx, rx) = mpsc::channel();
        app.recovering = true;
        app.rx = Some(rx);
        let outcomes = ["first.bin", "second.bin"].into_iter().enumerate().map(|(index, name)| {
            RecoveryOutcome {
                item_id: index as u64,
                source_path: name.into(),
                status: RecoveryStatus::Failed { reason: format!("reason {index}") },
            }
        }).collect();
        assert!(tx.send(WorkerEvent::RecoveryFinished(RecoverySummary {
            outcomes, cancelled: true, ..RecoverySummary::default()
        })).is_ok());
        drop(tx);

        app.poll_worker();
        assert!(!app.recovering && app.rx.is_none());
        assert!(matches!(app.status_banner, Some((BannerKind::Cancelled, ref message)) if message.starts_with("Recovery cancelled")));
        assert_eq!(app.recovery_details.iter().map(String::as_str).collect::<Vec<_>>(),
            ["Failed · first.bin — reason 0", "Failed · second.bin — reason 1"]);
    }
}

fn digest_hex(digest: &[u8; 32]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(64);
    for byte in digest {
        write!(text, "{byte:02x}").unwrap();
    }
    text
}

fn observation_age(time: std::time::SystemTime) -> String {
    match time.elapsed() {
        Ok(age) => format!("{} ago", format_duration(age.as_secs_f32())),
        Err(_) => "at scan time".into(),
    }
}

fn format_duration(secs: f32) -> String {
    let total = secs.max(0.0).round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}h {m:02}m {s:02}s")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}
