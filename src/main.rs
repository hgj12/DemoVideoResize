#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod convert;
mod ffmpeg;

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

use eframe::egui::{self, Align, Color32, Layout, RichText};

const VIDEO_EXTENSIONS: &[&str] = &[
    "mov", "mp4", "m4v", "mkv", "avi", "webm", "wmv", "flv", "mpg", "mpeg", "mts", "m2ts", "ts", "3gp",
];
/// Sizes offered in the menu, by the length of the video's shorter side.
const RESOLUTIONS: &[(u32, &str)] = &[
    (2160, "4K (2160p)"),
    (1440, "1440p"),
    (1080, "Full HD (1080p)"),
    (720, "HD (720p)"),
    (480, "480p"),
];
const GREEN: Color32 = Color32::from_rgb(38, 150, 90);
const RED: Color32 = Color32::from_rgb(205, 60, 60);
const ACCENT: Color32 = Color32::from_rgb(70, 95, 220);

enum State {
    /// Added, and waiting for the user to press Convert.
    Ready,
    Waiting,
    Converting(f32),
    Done { output: PathBuf, sizes: String },
    Failed(String),
    Cancelled,
}

struct Job {
    input: PathBuf,
    /// `None` until the file has been read, or if it can't be.
    size: Option<(u32, u32)>,
    /// New length of the shorter side; `None` keeps the original size.
    resolution: Option<u32>,
    /// Where the new file goes; `None` means beside the original. Set when Convert is pressed.
    folder: Option<PathBuf>,
    state: State,
    cancel: Arc<AtomicBool>,
}

type Jobs = Arc<Mutex<Vec<Job>>>;

fn lock(jobs: &Jobs) -> MutexGuard<'_, Vec<Job>> {
    jobs.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct App {
    jobs: Jobs,
    /// Chosen folder for new files; `None` means beside each original.
    folder: Option<PathBuf>,
    worker: Option<JoinHandle<()>>,
}

impl App {
    fn add(&mut self, files: Vec<PathBuf>, ctx: &egui::Context) {
        let files: Vec<_> = files.into_iter().filter(|f| f.is_file()).collect();
        lock(&self.jobs).extend(files.iter().map(|input| Job {
            input: input.clone(),
            size: None,
            resolution: None,
            folder: None,
            state: State::Ready,
            cancel: Arc::default(),
        }));
        let (jobs, ctx) = (Arc::clone(&self.jobs), ctx.clone());
        thread::spawn(move || {
            let Ok(ffmpeg) = ffmpeg::locate() else { return };
            for input in files {
                let size = convert::video_size(&ffmpeg, &input);
                for job in lock(&jobs).iter_mut().filter(|j| j.input == input) {
                    job.size = size;
                }
                ctx.request_repaint();
            }
        });
    }

    fn convert_all(&mut self, ctx: &egui::Context) {
        for job in lock(&self.jobs).iter_mut().filter(|j| matches!(j.state, State::Ready)) {
            job.folder.clone_from(&self.folder);
            job.state = State::Waiting;
        }
        self.start_worker(ctx);
    }

    fn start_worker(&mut self, ctx: &egui::Context) {
        let waiting = lock(&self.jobs).iter().any(|j| matches!(j.state, State::Waiting));
        if waiting && self.worker.as_ref().is_none_or(JoinHandle::is_finished) {
            let (jobs, ctx) = (Arc::clone(&self.jobs), ctx.clone());
            self.worker = Some(thread::spawn(move || work(&jobs, &ctx)));
        }
    }
}

/// Converts waiting videos one at a time until none are left.
fn work(jobs: &Jobs, ctx: &egui::Context) {
    loop {
        let (input, folder, resolution, cancel) = {
            let mut jobs = lock(jobs);
            let Some(job) = jobs.iter_mut().find(|j| matches!(j.state, State::Waiting)) else {
                break;
            };
            job.state = State::Converting(0.0);
            (job.input.clone(), job.folder.clone(), job.resolution, Arc::clone(&job.cancel))
        };
        ctx.request_repaint();
        // Jobs can be cleared meanwhile, so find this one by its cancel flag, not its index.
        let set = |state| {
            if let Some(job) = lock(jobs).iter_mut().find(|j| Arc::ptr_eq(&j.cancel, &cancel)) {
                job.state = state;
            }
            ctx.request_repaint();
        };
        let result = ffmpeg::locate()
            .map_err(convert::Error::from)
            .and_then(|f| {
                convert::convert(&f, &input, folder.as_deref(), resolution, &cancel, |p| {
                    set(State::Converting(p));
                })
            });
        set(match result {
            Ok(output) => State::Done {
                sizes: format!("{} to {}", file_size(&input), file_size(&output)),
                output,
            },
            Err(convert::Error::Cancelled) => State::Cancelled,
            Err(convert::Error::Failed(log)) => State::Failed(log),
        });
    }
    // A video added just as the loop ended is picked up by the next frame.
    ctx.request_repaint();
}

fn file_size(path: &Path) -> String {
    let mb = fs::metadata(path).map_or(0.0, |m| m.len() as f64 / 1e6);
    if mb >= 1000.0 {
        format!("{:.2} GB", mb / 1000.0)
    } else {
        format!("{mb:.1} MB")
    }
}

fn show_in_folder(path: &Path) {
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg("-R").arg(path).spawn();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Explorer needs exactly this quoting; `"` cannot occur in a Windows path.
        let _ = Command::new("explorer")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn();
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = Command::new("xdg-open").arg(path.parent().unwrap_or(path)).spawn();
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let mut new_files: Vec<PathBuf> =
            ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());

        let mut convert = false;
        egui::Frame::central_panel(ui.style()).inner_margin(20).show(ui, |ui| {
            if drop_zone(ui).clicked()
                && let Some(files) = rfd::FileDialog::new()
                    .add_filter("Videos", VIDEO_EXTENSIONS)
                    .add_filter("All files", &["*"])
                    .pick_files()
            {
                new_files.extend(files);
            }
            ui.add_space(12.0);
            folder_picker(ui, &mut self.folder);
            ui.add_space(6.0);

            let mut jobs = lock(&self.jobs);
            let finished =
                |j: &Job| matches!(j.state, State::Done { .. } | State::Failed(_) | State::Cancelled);
            let ready = jobs.iter().filter(|j| matches!(j.state, State::Ready)).count();
            ui.horizontal(|ui| {
                let count = match jobs.len() {
                    0 => "No videos added yet".to_owned(),
                    1 => "1 video".to_owned(),
                    n => format!("{n} videos"),
                };
                ui.label(RichText::new(count).weak());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ready > 0 {
                        let label = match ready {
                            1 => "Convert".to_owned(),
                            n => format!("Convert {n} videos"),
                        };
                        let text = RichText::new(label).strong().color(Color32::WHITE);
                        convert = ui.add(egui::Button::new(text).fill(ACCENT)).clicked();
                    }
                    if jobs.iter().any(finished) && ui.button("Clear finished").clicked() {
                        jobs.retain(|j| !finished(j));
                    }
                });
            });
            ui.add_space(6.0);
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                jobs.retain_mut(|job| {
                    let id = Arc::as_ptr(&job.cancel);
                    ui.push_id(id, |ui| job_row(ui, job)).inner
                });
            });
        });

        if !new_files.is_empty() {
            self.add(new_files, &ctx);
        }
        if convert {
            self.convert_all(&ctx);
        } else {
            self.start_worker(&ctx);
        }
    }

    fn on_exit(&mut self) {
        // Stop ffmpeg and let the worker delete its unfinished file.
        for job in lock(&self.jobs).iter() {
            job.cancel.store(true, Ordering::Relaxed);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Shows where new files are saved, with buttons to change it.
fn folder_picker(ui: &mut egui::Ui, folder: &mut Option<PathBuf>) {
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Change folder").clicked() {
                let mut dialog = rfd::FileDialog::new();
                if let Some(current) = folder.as_ref() {
                    dialog = dialog.set_directory(current);
                }
                if let Some(chosen) = dialog.pick_folder() {
                    *folder = Some(chosen);
                }
            }
            if folder.is_some() && ui.button("Use original folder").clicked() {
                *folder = None;
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let text = match folder {
                    Some(folder) => format!("Save to: {}", folder.display()),
                    None => "Save to: same folder as the original".to_owned(),
                };
                ui.add(egui::Label::new(text).truncate());
            });
        });
    });
}

fn drop_zone(ui: &mut egui::Ui) -> egui::Response {
    let hovering = ui.input(|i| !i.raw.hovered_files.is_empty());
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 150.0), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, true, "Choose videos")
    });
    let highlight = hovering || response.hovered() || response.has_focus();
    let stroke = if highlight { ACCENT } else { ui.visuals().weak_text_color() };
    let painter = ui.painter();
    painter.rect(
        rect,
        12,
        if highlight { ACCENT.gamma_multiply(0.12) } else { ui.visuals().faint_bg_color },
        egui::Stroke::new(1.5, stroke),
        egui::StrokeKind::Inside,
    );
    let text = |dy, text: &str, size, color| {
        let font = egui::FontId::proportional(size);
        painter.text(rect.center() + egui::vec2(0.0, dy), egui::Align2::CENTER_CENTER, text, font, color);
    };
    text(-14.0, "Drop videos here", 24.0, ui.visuals().strong_text_color());
    text(18.0, "or click to choose files", 15.0, ui.visuals().text_color());
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Menu of sizes smaller than the video, or just its size when there are none.
fn resolution_menu(ui: &mut egui::Ui, job: &mut Job) {
    let Some((w, h)) = job.size else {
        ui.label("Ready");
        return;
    };
    let choices: Vec<_> = RESOLUTIONS.iter().filter(|(r, _)| *r < w.min(h)).collect();
    if choices.is_empty() {
        ui.label(format!("{w} x {h}"));
        return;
    }
    let original = format!("Original ({w} x {h})");
    let selected = choices
        .iter()
        .find(|(r, _)| Some(*r) == job.resolution)
        .map_or(original.as_str(), |(_, name)| name);
    ui.horizontal(|ui| {
        let label = ui.label("Resolution");
        egui::ComboBox::from_id_salt("resolution")
            .width(190.0)
            .selected_text(selected)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut job.resolution, None, &original);
                for (r, name) in &choices {
                    ui.selectable_value(&mut job.resolution, Some(*r), *name);
                }
            })
            .response
            .labelled_by(label.id);
    });
}

/// Returns false when the user removes the video from the list.
fn job_row(ui: &mut egui::Ui, job: &mut Job) -> bool {
    let mut keep = true;
    egui::Frame::group(ui.style()).inner_margin(10).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let name = job.input.file_name().unwrap_or_default().to_string_lossy();
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                match &job.state {
                    State::Ready => keep = !ui.button("Remove").clicked(),
                    State::Waiting | State::Converting(_) => {
                        if ui.button("Cancel").clicked() {
                            job.cancel.store(true, Ordering::Relaxed);
                        }
                    }
                    State::Done { output, .. } => {
                        if ui.button("Show file").clicked() {
                            show_in_folder(output);
                        }
                    }
                    State::Failed(_) | State::Cancelled => {
                        if ui.button("Try again").clicked() {
                            job.cancel = Arc::default();
                            job.state = State::Ready;
                        }
                    }
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(name).strong()).truncate());
                });
            });
        });
        if matches!(job.state, State::Waiting) && job.cancel.load(Ordering::Relaxed) {
            job.state = State::Cancelled;
        }
        match &job.state {
            State::Ready => resolution_menu(ui, job),
            State::Waiting => {
                ui.label("Waiting");
            }
            State::Converting(p) => {
                ui.add(egui::ProgressBar::new(*p).show_percentage().fill(ACCENT));
            }
            State::Done { output, sizes } => {
                let output = output.file_name().unwrap_or_default().to_string_lossy();
                ui.colored_label(GREEN, format!("Done: {output}  ({sizes})"));
            }
            State::Cancelled => {
                ui.label("Cancelled");
            }
            State::Failed(log) => {
                ui.colored_label(RED, "This file could not be converted.");
                ui.collapsing("Details", |ui| ui.monospace(log));
            }
        }
    });
    keep
}

/// `--convert FILE [RESOLUTION [FOLDER]]` converts without a window, e.g. `--convert a.mov 720`.
/// The release build uses it to test the packaged app.
fn convert_from_command_line(
    input: &Path,
    resolution: Option<u32>,
    folder: Option<&Path>,
) -> ExitCode {
    let result = ffmpeg::locate()
        .map_err(convert::Error::from)
        .and_then(|f| convert::convert(&f, input, folder, resolution, &AtomicBool::new(false), |_| {}));
    match result {
        Ok(output) => {
            println!("{}", output.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e:?}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let mut args: Vec<_> = env::args_os().skip(1).collect();
    if let [flag, input, rest @ ..] = args.as_slice()
        && flag == "--convert"
    {
        let resolution = rest.first().and_then(|r| r.to_str()?.parse().ok());
        return convert_from_command_line(Path::new(input), resolution, rest.get(1).map(Path::new));
    }
    // `--start FILES` opens the window and converts right away, for testing.
    let start = args.first().is_some_and(|a| a == "--start");
    if start {
        args.remove(0);
    }

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Video Improver")
        .with_inner_size([560.0, 480.0])
        .with_min_inner_size([420.0, 320.0]);
    // The Mac takes its icon from the app bundle.
    if !cfg!(target_os = "macos")
        && let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png"))
    {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    // Files dropped onto the .exe (or its shortcut) arrive as arguments.
    let files = args.into_iter().map(PathBuf::from).collect();
    let result = eframe::run_native(
        "Video Improver",
        options,
        Box::new(|cc| {
            let mut app = App::default();
            app.add(files, &cc.egui_ctx);
            if start {
                app.convert_all(&cc.egui_ctx);
            }
            Ok(Box::new(app))
        }),
    );
    if let Err(e) = result {
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("Video Improver")
            .set_description(format!("The app window could not be opened.\n\n{e}"))
            .show();
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
