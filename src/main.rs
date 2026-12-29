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
const GREEN: Color32 = Color32::from_rgb(38, 150, 90);
const RED: Color32 = Color32::from_rgb(205, 60, 60);
const ACCENT: Color32 = Color32::from_rgb(70, 95, 220);

enum State {
    Waiting,
    Converting(f32),
    Done { output: PathBuf, sizes: String },
    Failed(String),
    Cancelled,
}

struct Job {
    input: PathBuf,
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
    worker: Option<JoinHandle<()>>,
}

impl App {
    fn add(&mut self, files: Vec<PathBuf>, ctx: &egui::Context) {
        let mut jobs = lock(&self.jobs);
        jobs.extend(files.into_iter().filter(|f| f.is_file()).map(|input| Job {
            input,
            state: State::Waiting,
            cancel: Arc::default(),
        }));
        drop(jobs);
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
        let (input, cancel) = {
            let mut jobs = lock(jobs);
            let Some(job) = jobs.iter_mut().find(|j| matches!(j.state, State::Waiting)) else {
                break;
            };
            job.state = State::Converting(0.0);
            (job.input.clone(), Arc::clone(&job.cancel))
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
            .and_then(|f| convert::convert(&f, &input, &cancel, |p| set(State::Converting(p))));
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

            let mut jobs = lock(&self.jobs);
            let active = |j: &Job| matches!(j.state, State::Waiting | State::Converting(_));
            ui.horizontal(|ui| {
                ui.label(RichText::new("The new MP4 is saved next to the original.").weak());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if jobs.iter().any(|j| !active(j)) && ui.button("Clear finished").clicked() {
                        jobs.retain(active);
                    }
                });
            });
            ui.add_space(6.0);
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                for (i, job) in jobs.iter_mut().enumerate() {
                    ui.push_id(i, |ui| job_row(ui, job));
                }
            });
        });

        if !new_files.is_empty() {
            self.add(new_files, &ctx);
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

fn job_row(ui: &mut egui::Ui, job: &mut Job) {
    egui::Frame::group(ui.style()).inner_margin(10).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let name = job.input.file_name().unwrap_or_default().to_string_lossy();
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                match &job.state {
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
                            job.state = State::Waiting;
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
}

/// `--convert FILE` converts without a window. The release build uses it to test the packaged app.
fn convert_from_command_line(input: &Path) -> ExitCode {
    let result = ffmpeg::locate()
        .map_err(convert::Error::from)
        .and_then(|f| convert::convert(&f, input, &AtomicBool::new(false), |_| {}));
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
    let args: Vec<_> = env::args_os().skip(1).collect();
    if let [flag, input] = args.as_slice()
        && flag == "--convert"
    {
        return convert_from_command_line(Path::new(input));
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
