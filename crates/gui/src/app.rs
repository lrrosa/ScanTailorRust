//! The main window: the menus, the stages with their options, the page list, the main view,
//! the status bar and the dialogs.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Button, Color32, ComboBox, Context, FontId, Key, KeyboardShortcut, Layout,
    Modifiers, Panel, ProgressBar, Rect, Response, RichText, ScrollArea, Sense, Stroke, Ui,
    ViewportCommand, pos2, vec2,
};
use scantailor_core::finereader;
use scantailor_core::io::{INPUT_EXTENSIONS, collect_inputs, is_supported_input};
use scantailor_core::pdf::write::{LIKELY_NOISE, SkipCause};
use scantailor_core::project::{NewerProjectVersion, PROJECT_VERSION};
use scantailor_core::{
    AccelMode, Accelerator, BatchReport, Dpi, OutputStatus, PageId, PdfReport, ProcessingOptions,
    Project, SubPage,
};
use serde::{Deserialize, Serialize};

use crate::doc::{Doc, Order, Pick};
use crate::fonts::SystemFonts;
use crate::i18n::{self, Language, tr, trc, trn};
use crate::interact;
use crate::panels::{self, Action, number};
use crate::scene;
use crate::stage::Stage;
use crate::update::{self, Updater};
use crate::view::{Xf, elide, paint_check, paint_play};
use crate::worker::{BatchPages, Workers};

const SETTINGS_KEY: &str = "settings";
const MAX_RECENT: usize = 10;
const MAX_LOG: usize = 500;
/// Height of a row of the page list.
const ROW_HEIGHT: f32 = 150.0;
const LABEL_HEIGHT: f32 = 18.0;
/// Longest side of the textures of the main view.
const VIEW_SIZE: u32 = 4096;
/// Longest wait for the page before a screenshot is taken anyway.
const SHOT_TIMEOUT: Duration = Duration::from_secs(120);

const ERROR: Color32 = Color32::from_rgb(220, 60, 50);
const DONE: Color32 = Color32::from_rgb(60, 170, 90);
const WARNING: Color32 = Color32::from_rgb(230, 160, 40);

/// What the application remembers between runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub accel: AccelMode,
    /// Images processed at the same time; `None` = from the number of cores.
    pub jobs: Option<usize>,
    /// Analyze all images while the window is idle, not only those shown.
    pub background_analysis: bool,
    pub recent: Vec<PathBuf>,
    pub last_dir: Option<PathBuf>,
    pub stage: Stage,
    /// The language of the interface (its code); `None` = the one of the system.
    pub language: Option<String>,
    /// Look for a new version when the program starts.
    pub check_updates: bool,
    /// A new version the user chose to skip: not offered when the program starts.
    pub skipped_version: Option<String>,
    /// The project to open when the program starts: the one that was open when it closed to
    /// install an update.
    pub reopen: Option<PathBuf>,
    /// The version of the program that saved the settings.
    pub version: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            accel: AccelMode::Auto,
            jobs: None,
            background_analysis: true,
            recent: Vec::new(),
            last_dir: None,
            stage: Stage::Orientation,
            language: None,
            check_updates: true,
            skipped_version: None,
            reopen: None,
            version: None,
        }
    }
}

/// Images processed at the same time by default, as in the command line tool.
pub fn default_jobs() -> usize {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    (cores / 4).clamp(1, 4)
}

/// Worker threads: at least two, so that a long analysis does not hold up the textures.
fn worker_count(jobs: usize) -> usize {
    jobs.max(2)
}

/// What the command line asks for.
#[derive(Default)]
pub struct Startup {
    pub accel: Option<AccelMode>,
    pub jobs: Option<usize>,
    /// A project file, or images and folders of images.
    pub open: Vec<PathBuf>,
    /// Output folder of a project made from images.
    pub output: Option<PathBuf>,
    pub stage: Option<Stage>,
    pub page: Option<PageId>,
    /// The language of the interface for this run.
    pub lang: Option<&'static Language>,
    /// Save a picture of the window once the page is shown, then quit.
    pub screenshot: Option<PathBuf>,
}

struct LogLine {
    text: String,
    error: bool,
}

/// What replaces the open project, once its unsaved changes are dealt with.
enum Next {
    New,
    /// A project file; `None` asks for one.
    Open(Option<PathBuf>),
    /// A new project from these images and folders.
    Inputs(Vec<PathBuf>),
    Quit,
    /// Install this update, close and start the new version.
    Update(update::Staged),
}

struct NewProject {
    inputs: Vec<PathBuf>,
    /// Number of images in the inputs.
    found: Result<usize, String>,
    output: String,
    dpi: u32,
    error: Option<String>,
}

impl NewProject {
    fn new(inputs: Vec<PathBuf>) -> Self {
        let mut np = Self {
            inputs: Vec::new(),
            found: Ok(0),
            output: String::new(),
            dpi: 300,
            error: None,
        };
        np.add(inputs);
        np
    }

    fn add(&mut self, paths: Vec<PathBuf>) {
        for p in paths {
            if !self.inputs.contains(&p) {
                self.inputs.push(p);
            }
        }
        self.inputs_changed();
    }

    fn inputs_changed(&mut self) {
        self.found = collect_inputs(&self.inputs)
            .map(|v| v.len())
            .map_err(|e| format!("{e:#}"));
        if self.output.trim().is_empty() && !self.inputs.is_empty() {
            self.output = default_output(&self.inputs).display().to_string();
        }
        self.error = None;
    }
}

/// Whether `path` is a project file to open: a file that is not an image, and not the batch
/// file of a FineReader project (whose pages make a new project).
fn is_project_file(path: &Path) -> bool {
    path.is_file() && !is_supported_input(path) && finereader::project_dir(path).is_none()
}

fn new_project_message(n: usize, out: &Path) -> String {
    trn!(
        "New project: {n} image, output to {folder}",
        "New project: {n} images, output to {folder}",
        n,
        folder = out.display()
    )
}

/// `out` next to the first input; for a FineReader project, which is only read, a folder beside
/// it: `<project> (ScanTailor)`.
fn default_output(inputs: &[PathBuf]) -> PathBuf {
    if let Some(fr) = inputs.first().and_then(|p| finereader::project_of(p)) {
        let name = fr.file_name().unwrap_or_default().to_string_lossy();
        let beside = fr.parent().unwrap_or(&fr);
        return beside.join(format!("{name} (ScanTailor)"));
    }
    let dir = match inputs.first() {
        Some(p) if p.is_dir() => p.clone(),
        Some(p) => p.parent().map(Path::to_path_buf).unwrap_or_default(),
        None => PathBuf::from("."),
    };
    dir.join("out")
}

struct SettingsDraft {
    accel: AccelMode,
    auto_jobs: bool,
    jobs: usize,
    background: bool,
    check_updates: bool,
}

enum Dialog {
    NewProject(NewProject),
    /// Images dropped on an open project: added to it, or a new project.
    Dropped(Vec<PathBuf>),
    Unsaved(Next),
    Settings(SettingsDraft),
    About,
    /// A check for updates asked for from the menu, under way.
    CheckingUpdates,
    /// A new version, to install or not.
    Update(update::Release),
    /// The new version downloading.
    Updating,
    /// No new version.
    UpToDate,
    Report {
        report: BatchReport,
        cancelled: bool,
        elapsed: Duration,
    },
    /// A PDF written.
    Pdf(PdfReport, Duration),
    Log,
    Error(String),
}

struct Shot {
    path: PathBuf,
    started: Instant,
    /// Frames in a row with nothing left to load.
    calm_frames: u32,
    requested: bool,
}

pub struct App {
    settings: Settings,
    accel: Arc<Accelerator>,
    workers: Workers,
    jobs: usize,
    doc: Option<Doc>,
    stage: Stage,
    /// Bumped for each project opened; replies for older ones are dropped.
    epoch: u64,
    log: Vec<LogLine>,
    dialog: Option<Dialog>,
    /// What to show once `dialog` is closed: reports and errors that came while it was open.
    waiting: VecDeque<Dialog>,
    /// The window may close even with unsaved changes.
    allow_close: bool,
    /// The window had the focus in the last frame.
    focused: bool,
    title: String,
    /// A page to show once its image is analyzed (from the command line).
    goto_page: Option<PageId>,
    /// The language comes from the command line, not from the settings.
    lang_override: bool,
    /// The fonts of the system for the characters egui lacks, chosen for the language.
    fonts: SystemFonts,
    shot: Option<Shot>,
    updater: Updater,
    /// A new version found when the program started, offered once no dialog is open.
    offer: Option<update::Release>,
}

/// Shows `new` once the dialog `open` is closed: the user may be filling it in, or about to
/// answer it. Only the log, which asks nothing, gives way, and comes back after.
fn show_dialog(open: &mut Option<Dialog>, waiting: &mut VecDeque<Dialog>, new: Dialog) {
    match open {
        None => *open = Some(new),
        Some(Dialog::Log) => {
            *open = Some(new);
            waiting.push_front(Dialog::Log);
        }
        Some(_) => waiting.push_back(new),
    }
}

fn shortcut(key: Key) -> KeyboardShortcut {
    KeyboardShortcut::new(Modifiers::COMMAND, key)
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, startup: Startup) -> Self {
        let settings: Settings = if startup.screenshot.is_some() {
            Settings::default()
        } else {
            cc.storage
                .and_then(|s| eframe::get_value(s, SETTINGS_KEY))
                .unwrap_or_default()
        };
        let lang = startup
            .lang
            .or_else(|| settings.language.as_deref().and_then(i18n::find))
            .unwrap_or_else(i18n::system);
        i18n::set_language(lang);
        let fonts = SystemFonts::install(&cc.egui_ctx, lang.code);
        cc.egui_ctx.all_styles_mut(|s| {
            s.number_formatter = egui::style::NumberFormatter::new(i18n::format_number);
        });
        let mut log = Vec::new();
        let mode = startup.accel.unwrap_or(settings.accel);
        let accel = Arc::new(match Accelerator::new(mode) {
            Ok(a) => a,
            Err(e) => {
                log.push(LogLine {
                    text: tr!("{error}; using the CPU", error = format!("{e:#}")),
                    error: true,
                });
                Accelerator::cpu()
            }
        });
        match accel.gpu_info() {
            Some(g) => log::info!("GPU: {} ({})", g.name, g.backend),
            None => log::info!("GPU: not used"),
        }
        let jobs = startup
            .jobs
            .or(settings.jobs)
            .unwrap_or_else(default_jobs)
            .max(1);
        let workers = Workers::new(cc.egui_ctx.clone(), accel.clone(), worker_count(jobs));
        let mut updater = Updater::new();
        // Screenshots run offline and change nothing.
        if startup.screenshot.is_none() {
            update::clean_up(updater.install());
            if settings.check_updates {
                updater.check(&cc.egui_ctx, false);
            }
        }
        let mut app = Self {
            stage: startup.stage.unwrap_or(settings.stage),
            settings,
            accel,
            workers,
            jobs,
            doc: None,
            epoch: 0,
            log,
            dialog: None,
            waiting: VecDeque::new(),
            allow_close: false,
            focused: true,
            title: String::new(),
            goto_page: startup.page,
            lang_override: startup.lang.is_some(),
            fonts,
            shot: startup.screenshot.map(|path| Shot {
                path,
                started: Instant::now(),
                calm_frames: 0,
                requested: false,
            }),
            updater,
            offer: None,
        };
        // The project of before an update, unless the command line names another.
        let reopen = app.settings.reopen.take();
        if !startup.open.is_empty() {
            app.open_args(&startup.open, startup.output.as_deref());
        } else if let Some(path) = reopen.filter(|p| p.is_file()) {
            app.open_project(&path);
        }
        // Last, to be the message of the status bar.
        let current = env!("CARGO_PKG_VERSION");
        let previous = app.settings.version.replace(current.to_string());
        let newer = |old: &str| {
            let parse = |v: &str| semver::Version::parse(v).ok();
            parse(old)
                .zip(parse(current))
                .is_some_and(|(old, new)| new > old)
        };
        if previous.as_deref().is_some_and(newer) {
            app.message(tr!(
                "ScanTailor was updated to version {version}",
                version = current
            ));
        }
        app
    }

    // ---- messages ------------------------------------------------------------------------------

    fn push_log(&mut self, text: String, error: bool) {
        self.log.push(LogLine { text, error });
        if self.log.len() > MAX_LOG {
            self.log.remove(0);
        }
    }

    fn message(&mut self, text: impl Into<String>) {
        let text = text.into();
        log::info!("{text}");
        self.push_log(text, false);
    }

    fn error(&mut self, text: impl Into<String>) {
        let text = text.into();
        log::warn!("{text}");
        self.push_log(text, true);
    }

    /// An error the user must see now.
    fn fail(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.error(text.clone());
        self.show(Dialog::Error(text));
    }

    /// [`show_dialog`], for what comes without the user asking for it now.
    fn show(&mut self, dialog: Dialog) {
        show_dialog(&mut self.dialog, &mut self.waiting, dialog);
    }

    // ---- projects ------------------------------------------------------------------------------

    fn set_doc(&mut self, project: Project, path: Option<PathBuf>) {
        if let Some(old) = &mut self.doc {
            old.cancel_batch();
        }
        self.workers.clear();
        self.epoch += 1;
        // What was left to say about the old one.
        self.waiting
            .retain(|d| !matches!(d, Dialog::Report { .. } | Dialog::Pdf(..)));
        self.doc = Some(Doc::new(project, path, self.epoch));
    }

    fn open_project(&mut self, path: &Path) {
        if finereader::project_dir(path).is_some() {
            // Its pages make a new project, whose output folder the dialog asks for.
            self.dialog = Some(Dialog::NewProject(NewProject::new(vec![
                path.to_path_buf(),
            ])));
            return;
        }
        match Project::load(path) {
            Ok(p) => {
                let n = p.images.len();
                self.set_doc(p, Some(path.to_path_buf()));
                self.add_recent(path);
                self.message(trn!(
                    "Opened {path} ({n} image)",
                    "Opened {path} ({n} images)",
                    n,
                    path = path.display()
                ));
            }
            Err(e) => match e.downcast_ref::<NewerProjectVersion>() {
                Some(newer) => self.fail(tr!(
                    "{path} was saved by a newer version of ScanTailor (project version \
                     {version}; this one reads up to {supported}). Help > Check for Updates… \
                     finds the new version.",
                    path = newer.path.display(),
                    version = newer.version,
                    supported = PROJECT_VERSION
                )),
                None => self.fail(format!("{e:#}")),
            },
        }
    }

    /// Opens what the command line names: a project file, or images and folders (FineReader
    /// projects among them).
    fn open_args(&mut self, paths: &[PathBuf], output: Option<&Path>) {
        if paths.len() == 1 && is_project_file(&paths[0]) {
            self.open_project(&paths[0]);
            if let (Some(doc), Some(out)) = (&mut self.doc, output) {
                doc.set_output_dir(std::path::absolute(out).unwrap_or(out.to_path_buf()));
            }
            return;
        }
        match collect_inputs(paths) {
            Ok(files) if !files.is_empty() => {
                let out = output.map_or_else(|| default_output(paths), Path::to_path_buf);
                let n = files.len();
                self.set_doc(
                    Project::new(&files, &out, ProcessingOptions::default()),
                    None,
                );
                if let Some(doc) = &mut self.doc {
                    doc.dirty = true;
                }
                self.message(new_project_message(n, &out));
            }
            Ok(_) => self.fail(tr!("No images found.")),
            Err(e) => self.fail(format!("{e:#}")),
        }
    }

    fn add_recent(&mut self, path: &Path) {
        let p = std::path::absolute(path).unwrap_or(path.to_path_buf());
        self.settings.recent.retain(|r| r != &p);
        self.settings.recent.insert(0, p.clone());
        self.settings.recent.truncate(MAX_RECENT);
        if let Some(dir) = p.parent() {
            self.settings.last_dir = Some(dir.to_path_buf());
        }
    }

    fn file_dialog(&self) -> rfd::FileDialog {
        let d = rfd::FileDialog::new();
        match &self.settings.last_dir {
            Some(dir) => d.set_directory(dir),
            None => d,
        }
    }

    /// Saves the project, asking for a file if it has none (or `save_as`). Returns whether it
    /// was saved.
    fn save(&mut self, save_as: bool) -> bool {
        let Some(doc) = &self.doc else {
            return false;
        };
        let path = match (&doc.path, save_as) {
            (Some(p), false) => p.clone(),
            _ => {
                let mut d = self
                    .file_dialog()
                    .set_title(tr!("Save Project"))
                    .add_filter(tr!("ScanTailor project"), &["json"])
                    .set_file_name(format!("{}.json", doc.name()));
                if let Some(dir) = doc.path.as_ref().and_then(|p| p.parent()) {
                    d = d.set_directory(dir);
                }
                match d.save_file() {
                    Some(p) => p,
                    None => return false,
                }
            }
        };
        let result = self.doc.as_mut().map(|d| d.save(&path));
        match result {
            Some(Ok(())) => {
                self.add_recent(&path);
                self.message(tr!("Saved {path}", path = path.display()));
                true
            }
            Some(Err(e)) => {
                self.fail(format!("{e:#}"));
                false
            }
            None => false,
        }
    }

    /// Does `next`, after asking what to do with the unsaved changes, if any.
    fn request(&mut self, ctx: &Context, next: Next) {
        if self.doc.as_ref().is_some_and(|d| d.dirty) {
            self.dialog = Some(Dialog::Unsaved(next));
        } else {
            self.proceed(ctx, next);
        }
    }

    fn proceed(&mut self, ctx: &Context, next: Next) {
        match next {
            Next::New => self.dialog = Some(Dialog::NewProject(NewProject::new(Vec::new()))),
            Next::Inputs(paths) => self.dialog = Some(Dialog::NewProject(NewProject::new(paths))),
            Next::Open(path) => {
                let path = path.or_else(|| {
                    self.file_dialog()
                        .set_title(tr!("Open Project"))
                        .add_filter(
                            tr!("ScanTailor or ABBYY FineReader project"),
                            &["json", "pac"],
                        )
                        .pick_file()
                });
                if let Some(p) = path {
                    self.open_project(&p);
                }
            }
            Next::Quit => {
                if let Some(doc) = &mut self.doc {
                    doc.cancel_batch();
                }
                self.allow_close = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            Next::Update(staged) => match update::install(&staged) {
                Ok(restart) => {
                    log::info!("update to {} installed, restarting", staged.version);
                    update::restart_after_exit(restart);
                    // The new version opens the project again.
                    self.settings.reopen = self
                        .doc
                        .as_ref()
                        .and_then(|d| d.path.as_deref())
                        .map(|p| std::path::absolute(p).unwrap_or(p.to_path_buf()));
                    self.proceed(ctx, Next::Quit);
                }
                Err(e) => self.fail(tr!(
                    "Cannot install the update: {error}",
                    error = format!("{e:#}")
                )),
            },
        }
    }

    // ---- stages and actions ------------------------------------------------------------------

    fn set_stage(&mut self, s: Stage) {
        if s == self.stage {
            return;
        }
        self.stage = s;
        if let Some(doc) = &mut self.doc {
            doc.live = Default::default();
            doc.scroll_to_current = true;
        }
    }

    /// The ▶ button of a stage: analyze all images, or write all pages.
    fn run_all(&mut self, s: Stage) {
        self.set_stage(s);
        let Some(doc) = &mut self.doc else {
            return;
        };
        if s == Stage::Output {
            doc.start_batch(&self.workers, BatchPages::All, self.jobs);
        } else {
            doc.analyze_all = true;
        }
    }

    fn on_action(&mut self, action: Action) {
        let Some(doc) = &mut self.doc else {
            return;
        };
        match action {
            Action::WriteAll => doc.start_batch(&self.workers, BatchPages::All, self.jobs),
            Action::FindPictures(id) => doc.find_pictures(&self.workers, id),
            Action::WriteChanged => {
                // The pages of the images not analyzed yet are found by the batch.
                if doc.project.unanalyzed().is_empty() && doc.changed_pages().is_empty() {
                    self.message(tr!("All pages are up to date."));
                } else {
                    doc.start_batch(&self.workers, BatchPages::Changed, self.jobs);
                }
            }
            Action::WritePages(pages) => {
                doc.start_batch(&self.workers, BatchPages::Only(pages), self.jobs)
            }
            Action::ChooseOutputDir => {
                let dir = rfd::FileDialog::new()
                    .set_title(tr!("Output Folder"))
                    .set_directory(&doc.project.output_dir)
                    .pick_folder();
                if let Some(dir) = dir {
                    doc.set_output_dir(dir);
                }
            }
            Action::ExportPdf => {
                let mut d = rfd::FileDialog::new()
                    .set_title(tr!("Export PDF"))
                    .add_filter(tr!("PDF document"), &["pdf"])
                    .set_file_name(format!("{}.pdf", doc.name()));
                if doc.project.output_dir.is_dir() {
                    d = d.set_directory(&doc.project.output_dir);
                }
                if let Some(mut path) = d.save_file() {
                    if path.extension().is_none() {
                        path.set_extension("pdf");
                    }
                    doc.start_pdf(&self.workers, path, self.jobs);
                }
            }
        }
    }

    fn restart_workers(&mut self, ctx: &Context) {
        let accel = match Accelerator::new(self.settings.accel) {
            Ok(a) => a,
            Err(e) => {
                self.error(tr!("{error}; using the CPU", error = format!("{e:#}")));
                Accelerator::cpu()
            }
        };
        self.accel = Arc::new(accel);
        self.jobs = self.settings.jobs.unwrap_or_else(default_jobs).max(1);
        self.workers = Workers::new(ctx.clone(), self.accel.clone(), worker_count(self.jobs));
        if let Some(doc) = &mut self.doc {
            doc.reset_pending();
        }
    }

    // ---- each frame ----------------------------------------------------------------------------

    fn take_replies(&mut self) {
        let replies = self.workers.poll();
        let mut errors = Vec::new();
        let mut report = None;
        let mut pdf = None;
        if let Some(doc) = &mut self.doc {
            errors.extend(replies.into_iter().filter_map(|r| doc.on_reply(r)));
            report = doc.last_report.take();
            pdf = doc.last_pdf.take();
        }
        for e in errors {
            self.error(e);
        }
        if let Some(done) = pdf {
            match done.result {
                Ok(r) => {
                    self.message(trn!(
                        "Exported {n} page to {path}",
                        "Exported {n} pages to {path}",
                        r.pages.len(),
                        path = done.path.display()
                    ));
                    if self.shot.is_none() {
                        self.show(Dialog::Pdf(r, done.elapsed));
                    }
                }
                Err(_) if done.cancelled => self.message(tr!("The PDF export was cancelled.")),
                Err(e) => self.fail(tr!("Cannot export the PDF: {error}", error = e)),
            }
        }
        if let Some((report, cancelled, elapsed)) = report {
            let seconds = i18n::decimal(elapsed.as_secs_f64(), 1);
            let n = report.outputs.len();
            self.message(if cancelled {
                trn!(
                    "Cancelled after writing {n} page in {seconds} s",
                    "Cancelled after writing {n} pages in {seconds} s",
                    n,
                    seconds = seconds
                )
            } else {
                trn!(
                    "Wrote {n} page in {seconds} s",
                    "Wrote {n} pages in {seconds} s",
                    n,
                    seconds = seconds
                )
            });
            if self.shot.is_none()
                && (cancelled || !report.errors.is_empty() || report.outputs.len() > 1)
            {
                self.show(Dialog::Report {
                    report,
                    cancelled,
                    elapsed,
                });
            }
        }
    }

    /// What the check for updates found, or the download of an update.
    fn take_update_events(&mut self, ctx: &Context) {
        let Some(event) = self.updater.poll() else {
            return;
        };
        match event {
            update::Event::Checked {
                manual: true,
                result,
            } => {
                if matches!(self.dialog, Some(Dialog::CheckingUpdates)) {
                    self.dialog = None;
                }
                match result {
                    Ok(Some(release)) => self.show(Dialog::Update(release)),
                    Ok(None) => self.show(Dialog::UpToDate),
                    Err(e) => self.fail(tr!("Cannot check for updates: {error}", error = e)),
                }
            }
            // The check when the program starts says nothing unless it finds a new version.
            update::Event::Checked {
                manual: false,
                result,
            } => match result {
                Ok(Some(release)) => {
                    log::info!("version {} is available", release.version);
                    let version = release.version.to_string();
                    if self.settings.skipped_version.as_ref() != Some(&version) {
                        self.offer = Some(release);
                    }
                }
                Ok(None) => log::info!("no new version"),
                Err(e) => log::warn!("cannot check for updates: {e}"),
            },
            update::Event::Ready(staged) => {
                if matches!(self.dialog, Some(Dialog::Updating)) {
                    self.dialog = None;
                }
                self.request(ctx, Next::Update(staged));
            }
            update::Event::Failed(None) => {}
            update::Event::Failed(Some(e)) => {
                if matches!(self.dialog, Some(Dialog::Updating)) {
                    self.dialog = None;
                }
                self.fail(tr!("Cannot download the update: {error}", error = e));
            }
        }
    }

    /// Shows the page asked for on the command line once it exists.
    fn goto_page(&mut self) {
        let (Some(id), Some(doc)) = (self.goto_page, &mut self.doc) else {
            return;
        };
        if doc.entries.contains(&id) {
            doc.select(id, self.stage);
            doc.selection.clear();
            self.goto_page = None;
        } else if id.image >= doc.images.len()
            || doc.is_analyzed(id.image)
            || doc.images[id.image].error.is_some()
        {
            self.goto_page = None;
            self.error(tr!("There is no page {page}.", page = id));
        } else if doc.current.image != id.image {
            // Its image is analyzed first when shown.
            doc.select(
                PageId {
                    image: id.image,
                    sub: SubPage::Single,
                },
                self.stage,
            );
        }
    }

    fn handle_input(&mut self, ctx: &Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() && self.dialog.is_none() {
            if dropped.len() == 1 && is_project_file(&dropped[0]) {
                self.request(ctx, Next::Open(Some(dropped[0].clone())));
            } else if self.doc.as_ref().is_some_and(|d| d.batch.is_none()) {
                self.dialog = Some(Dialog::Dropped(dropped));
            } else {
                self.request(ctx, Next::Inputs(dropped));
            }
        }

        // Output files may have been deleted or changed while another program had the focus.
        let focused = ctx.input(|i| i.focused);
        if focused
            && !self.focused
            && let Some(doc) = &mut self.doc
        {
            doc.refresh_statuses();
        }
        self.focused = focused;

        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close {
            if self.doc.as_ref().is_some_and(|d| d.dirty) {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.dialog = Some(Dialog::Unsaved(Next::Quit));
            } else if let Some(doc) = &mut self.doc {
                doc.cancel_batch();
            }
        }

        if self.dialog.is_some() {
            return;
        }
        let save_as = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::S);
        let (save_as, save, open, new, quit) = ctx.input_mut(|i| {
            (
                i.consume_shortcut(&save_as),
                i.consume_shortcut(&shortcut(Key::S)),
                i.consume_shortcut(&shortcut(Key::O)),
                i.consume_shortcut(&shortcut(Key::N)),
                i.consume_shortcut(&shortcut(Key::Q)),
            )
        });
        if save_as || save {
            self.save(save_as);
        }
        if open {
            self.request(ctx, Next::Open(None));
        }
        if new {
            self.request(ctx, Next::New);
        }
        if quit {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        // Not while a text is edited, where these keys act on the text.
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let (prev, next, first, last) = ctx.input(|i| {
            (
                i.key_pressed(Key::PageUp),
                i.key_pressed(Key::PageDown),
                i.key_pressed(Key::Home),
                i.key_pressed(Key::End),
            )
        });
        let redo_shift = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
        let (redo, undo) = ctx.input_mut(|i| {
            // Ctrl+Shift+Z first: Ctrl+Z matches it too.
            let redo = i.consume_shortcut(&redo_shift) | i.consume_shortcut(&shortcut(Key::Y));
            (redo, i.consume_shortcut(&shortcut(Key::Z)))
        });
        if let Some(doc) = &mut self.doc {
            if undo {
                doc.undo();
            } else if redo {
                doc.redo();
            }
        }
        let (select_all, delete) = ctx.input_mut(|i| {
            (
                i.consume_shortcut(&shortcut(Key::A)),
                // Backspace is the Delete key of Mac keyboards.
                i.consume_key(Modifiers::NONE, Key::Delete)
                    | i.consume_key(Modifiers::NONE, Key::Backspace),
            )
        });
        if let Some(doc) = &mut self.doc {
            if select_all {
                doc.pick(Pick::All, self.stage);
            }
            if delete && self.stage == Stage::Content {
                // Back to the automatic content box.
                doc.update_page(doc.current, |o| {
                    o.content_box = None;
                    o.blank = false;
                    o.full_page = false;
                });
            }
            let delta = match (prev, next, first, last) {
                (true, ..) => -1,
                (_, true, ..) => 1,
                (_, _, true, _) => isize::MIN / 2,
                (.., true) => isize::MAX / 2,
                _ => 0,
            };
            if delta != 0 {
                doc.step(delta, self.stage);
            }
        }
    }

    fn schedule(&mut self, ctx: &Context) {
        let Some(doc) = &mut self.doc else {
            return;
        };
        let max_side = ctx.input(|i| i.max_texture_side) as u32;
        doc.schedule(
            &self.workers,
            self.stage,
            self.settings.background_analysis,
            VIEW_SIZE.min(max_side),
        );
    }

    fn update_title(&mut self, ctx: &Context) {
        let title = match &self.doc {
            Some(d) => format!(
                "{}{} — ScanTailor",
                d.name(),
                if d.dirty { " *" } else { "" }
            ),
            None => "ScanTailor".to_string(),
        };
        if title != self.title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }

    /// With `--screenshot`: once the page and the visible thumbnails are ready, saves a
    /// picture of the window and quits.
    fn screenshot(&mut self, ctx: &Context) {
        let ready = self.goto_page.is_none()
            && self
                .doc
                .as_ref()
                .is_none_or(|d| d.settled(self.stage) && d.batch.is_none());
        let Some(shot) = &mut self.shot else {
            return;
        };
        if shot.requested {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(50));
        shot.calm_frames = if ready { shot.calm_frames + 1 } else { 0 };
        let timed_out = shot.started.elapsed() > SHOT_TIMEOUT;
        if shot.calm_frames < 5 && !timed_out {
            return;
        }
        if timed_out {
            log::warn!("screenshot: the page is still not ready, taking it anyway");
        }
        shot.requested = true;
        self.allow_close = true;
        let path = shot.path.clone();
        let ctx2 = ctx.clone();
        ctx.request_screenshot(move |img| {
            let (w, h) = (img.width() as u32, img.height() as u32);
            match image::RgbaImage::from_raw(w, h, img.as_raw().to_vec()) {
                Some(buf) => match buf.save(&path) {
                    Ok(()) => log::info!("screenshot saved to {}", path.display()),
                    Err(e) => log::error!("cannot save {}: {e}", path.display()),
                },
                None => log::error!("screenshot: unexpected image size"),
            }
            ctx2.send_viewport_cmd(ViewportCommand::Close);
        });
    }

    // ---- panels --------------------------------------------------------------------------------

    fn menu_bar(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let has_doc = self.doc.is_some();
        let idle = self.doc.as_ref().is_some_and(|d| d.batch.is_none());
        Panel::top("menu").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button(tr!("File"), |ui| {
                    let item = |text: &str, key: Option<KeyboardShortcut>| {
                        let b = Button::new(text.to_string());
                        match key {
                            Some(k) => b.shortcut_text(ctx.format_shortcut(&k)),
                            None => b,
                        }
                    };
                    if ui
                        .add(item(tr!("New Project…"), Some(shortcut(Key::N))))
                        .clicked()
                    {
                        self.request(&ctx, Next::New);
                    }
                    if ui
                        .add(item(tr!("Open Project…"), Some(shortcut(Key::O))))
                        .clicked()
                    {
                        self.request(&ctx, Next::Open(None));
                    }
                    let recent = self.settings.recent.clone();
                    ui.add_enabled_ui(!recent.is_empty(), |ui| {
                        ui.menu_button(tr!("Open Recent"), |ui| {
                            for p in recent {
                                if ui.button(p.display().to_string()).clicked() {
                                    self.request(&ctx, Next::Open(Some(p)));
                                }
                            }
                            ui.separator();
                            if ui.button(tr!("Clear List")).clicked() {
                                self.settings.recent.clear();
                            }
                        });
                    });
                    ui.separator();
                    if ui
                        .add_enabled(idle, item(tr!("Add Images…"), None))
                        .on_hover_text(tr!("Add images to the project, after its others"))
                        .clicked()
                        && let Some(files) = self
                            .file_dialog()
                            .set_title(tr!("Add Images"))
                            .add_filter(tr!("Images"), INPUT_EXTENSIONS)
                            .pick_files()
                    {
                        if let Some(dir) = files.first().and_then(|f| f.parent()) {
                            self.settings.last_dir = Some(dir.to_path_buf());
                        }
                        self.add_to_project(&files);
                    }
                    if ui
                        .add_enabled(idle, item(tr!("Add Folders…"), None))
                        .on_hover_text(tr!(
                            "Add the images of folders to the project, after its others"
                        ))
                        .clicked()
                        && let Some(dirs) = self
                            .file_dialog()
                            .set_title(tr!("Add Folders"))
                            .pick_folders()
                    {
                        if let Some(d) = dirs.first() {
                            self.settings.last_dir =
                                d.parent().map(Path::to_path_buf).or(Some(d.clone()));
                        }
                        self.add_to_project(&dirs);
                    }
                    ui.separator();
                    if ui
                        .add_enabled(has_doc, item(tr!("Save"), Some(shortcut(Key::S))))
                        .clicked()
                    {
                        self.save(false);
                    }
                    let save_as =
                        KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::S);
                    if ui
                        .add_enabled(has_doc, item(tr!("Save As…"), Some(save_as)))
                        .clicked()
                    {
                        self.save(true);
                    }
                    ui.separator();
                    if ui
                        .add_enabled(idle, item(tr!("Export PDF…"), None))
                        .on_hover_text(tr!(
                            "Put the written pages in one PDF file, in the order of the book"
                        ))
                        .clicked()
                    {
                        self.on_action(Action::ExportPdf);
                    }
                    ui.separator();
                    if ui.add(item(tr!("Quit"), Some(shortcut(Key::Q)))).clicked() {
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                    }
                });
                ui.menu_button(tr!("Edit"), |ui| {
                    let item = |text: &str, key: KeyboardShortcut| {
                        Button::new(text.to_string()).shortcut_text(ctx.format_shortcut(&key))
                    };
                    let (can_undo, can_redo) = self
                        .doc
                        .as_ref()
                        .map_or((false, false), |d| (d.can_undo(), d.can_redo()));
                    if ui
                        .add_enabled(can_undo, item(tr!("Undo"), shortcut(Key::Z)))
                        .on_hover_text(tr!(
                            "Takes back the latest change of the settings of the pages or of \
                             the options"
                        ))
                        .clicked()
                        && let Some(doc) = &mut self.doc
                    {
                        doc.undo();
                    }
                    if ui
                        .add_enabled(can_redo, item(tr!("Redo"), shortcut(Key::Y)))
                        .clicked()
                        && let Some(doc) = &mut self.doc
                    {
                        doc.redo();
                    }
                });
                ui.menu_button(tr!("View"), |ui| {
                    if ui
                        .add_enabled(
                            has_doc,
                            Button::new(tr!("Fit Page")).shortcut_text(tr!("double click")),
                        )
                        .clicked()
                        && let Some(doc) = &mut self.doc
                    {
                        doc.view.fit();
                    }
                    ui.checkbox(
                        &mut self.settings.background_analysis,
                        tr!("Analyze All Images in the Background"),
                    );
                    ui.separator();
                    ui.menu_button(tr!("Theme"), theme_menu);
                    ui.menu_button(tr!("Language"), |ui| self.language_menu(ui));
                });
                ui.add_enabled_ui(has_doc, |ui| {
                    ui.menu_button(tr!("Select"), |ui| {
                        if let Some(pick) = pick_menu(ui, self.stage)
                            && let Some(doc) = &mut self.doc
                        {
                            doc.pick(pick, self.stage);
                        }
                    });
                });
                ui.menu_button(tr!("Tools"), |ui| {
                    if ui
                        .add_enabled(idle, Button::new(tr!("Analyze All Images")))
                        .clicked()
                        && let Some(doc) = &mut self.doc
                    {
                        doc.analyze_all = true;
                    }
                    if ui
                        .add_enabled(idle, Button::new(tr!("Write All Pages")))
                        .clicked()
                    {
                        self.run_all(Stage::Output);
                    }
                    if ui
                        .add_enabled(idle, Button::new(tr!("Write Changed Pages")))
                        .on_hover_text(tr!(
                            "The pages never written, or whose settings, analysis, layout or \
                             input changed since they were written"
                        ))
                        .clicked()
                    {
                        self.set_stage(Stage::Output);
                        self.on_action(Action::WriteChanged);
                    }
                    ui.separator();
                    if ui.button(tr!("Settings…")).clicked() {
                        self.dialog = Some(Dialog::Settings(SettingsDraft {
                            accel: self.settings.accel,
                            auto_jobs: self.settings.jobs.is_none(),
                            jobs: self.jobs,
                            background: self.settings.background_analysis,
                            check_updates: self.settings.check_updates,
                        }));
                    }
                    if ui.button(tr!("Log")).clicked() {
                        self.dialog = Some(Dialog::Log);
                    }
                });
                ui.menu_button(tr!("Help"), |ui| {
                    if ui.button(tr!("Check for Updates…")).clicked() {
                        self.dialog = Some(if self.updater.fetching().is_some() {
                            Dialog::Updating
                        } else {
                            self.updater.check(&ctx, true);
                            Dialog::CheckingUpdates
                        });
                    }
                    ui.separator();
                    if ui.button(tr!("About ScanTailor…")).clicked() {
                        self.dialog = Some(Dialog::About);
                    }
                });
            });
        });
    }

    fn language_menu(&mut self, ui: &mut Ui) {
        let system = i18n::system();
        let follow = self.settings.language.is_none() && !self.lang_override;
        let mut chosen = None;
        let label = tr!("System Language: {language}", language = system.name);
        if ui.radio(follow, label).clicked() {
            chosen = Some(None);
        }
        ui.separator();
        for lang in i18n::LANGUAGES {
            let on = !follow && i18n::current().code == lang.code;
            if ui.radio(on, lang.name).clicked() {
                chosen = Some(Some(lang));
            }
        }
        if let Some(choice) = chosen {
            self.settings.language = choice.map(|l| l.code.to_string());
            self.lang_override = false;
            i18n::set_language(choice.unwrap_or(system));
            self.fonts.follow(ui.ctx(), i18n::current().code);
            ui.ctx().request_repaint();
        }
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        let mut cancel = false;
        let mut open_log = false;
        Panel::bottom("status").show(ui, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (text, tip) = match self.accel.gpu_info() {
                    Some(g) => (
                        format!("GPU: {}", g.name),
                        tr!(
                            "{gpu} ({backend}, {kind}), driver {driver} {details}",
                            gpu = g.name,
                            backend = g.backend,
                            kind = g.device_type,
                            driver = g.driver,
                            details = g.driver_info
                        ),
                    ),
                    None => (
                        "CPU".to_string(),
                        match self.accel.init_error() {
                            Some(e) => tr!("No GPU: {error}", error = e),
                            None => tr!("The GPU is turned off in the settings.").to_string(),
                        },
                    ),
                };
                ui.label(text).on_hover_text(tip);
                if let Some(doc) = &self.doc {
                    ui.separator();
                    ui.label(trn!(
                        "{done} of {n} image analyzed",
                        "{done} of {n} images analyzed",
                        doc.images.len(),
                        done = doc.analyzed_count()
                    ));
                    if !self.workers.idle() {
                        ui.spinner();
                    }
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    match self.doc.as_ref().and_then(|d| d.batch.as_ref()) {
                        Some(b) => {
                            let f = if b.total > 0 {
                                b.done as f32 / b.total as f32
                            } else {
                                0.0
                            };
                            let secs = b.started.elapsed().as_secs();
                            let text = if b.total > 0 {
                                let progress = tr!(
                                    "{phase} {done} of {total}",
                                    phase = b.phase.title(),
                                    done = b.done,
                                    total = b.total
                                );
                                format!("{progress} · {}:{:02}", secs / 60, secs % 60)
                            } else {
                                format!("{}…", b.phase.title())
                            };
                            ui.add(
                                ProgressBar::new(f)
                                    .text(text)
                                    .desired_width(280.0)
                                    .animate(true),
                            );
                            cancel = ui.button(tr!("Cancel")).clicked();
                        }
                        None => {
                            if let Some(l) = self.log.last() {
                                let mut text = RichText::new(&l.text);
                                if l.error {
                                    text = text.color(ERROR);
                                }
                                open_log = ui
                                    .add(egui::Label::new(text).truncate().sense(Sense::click()))
                                    .on_hover_text(tr!("Click to see the log"))
                                    .clicked();
                            }
                        }
                    }
                });
            });
        });
        if cancel && let Some(doc) = &mut self.doc {
            doc.cancel_batch();
        }
        if open_log {
            self.dialog = Some(Dialog::Log);
        }
    }

    fn stage_panel(&mut self, ui: &mut Ui) {
        Panel::left("stages")
            .default_size(320.0)
            .size_range(250.0..=560.0)
            .resizable(true)
            .show(ui, |ui| {
                ui.add_space(6.0);
                let idle = self.doc.as_ref().is_some_and(|d| d.batch.is_none());
                for s in Stage::ALL {
                    ui.horizontal(|ui| {
                        let w = (ui.available_width() - 34.0).max(40.0);
                        let text = format!("{}.  {}", s.number(), s.title());
                        let b = Button::selectable(self.stage == s, text).min_size(vec2(w, 26.0));
                        if ui.add(b).clicked() {
                            self.set_stage(s);
                        }
                        let tip = if s == Stage::Output {
                            tr!("Write all pages")
                        } else {
                            tr!("Analyze all images")
                        };
                        let run = ui
                            .add_enabled(idle, Button::new("").min_size(vec2(26.0, 26.0)))
                            .on_hover_text(tip);
                        let color = if idle {
                            ui.style().interact(&run).fg_stroke.color
                        } else {
                            ui.visuals().weak_text_color()
                        };
                        paint_play(ui.painter(), run.rect, color);
                        if run.clicked() {
                            self.run_all(s);
                        }
                    });
                }
                ui.separator();
                let mut action = None;
                ScrollArea::vertical()
                    .id_salt("options")
                    .auto_shrink([false, false])
                    .show(ui, |ui| match &mut self.doc {
                        Some(doc) => action = panels::stage_panel(ui, doc, self.stage),
                        None => {
                            ui.label(tr!("No project is open."));
                        }
                    });
                if let Some(a) = action {
                    self.on_action(a);
                }
            });
    }

    fn page_panel(&mut self, ui: &mut Ui) {
        let stage = self.stage;
        Panel::right("pages")
            .default_size(220.0)
            .size_range(150.0..=480.0)
            .resizable(true)
            .show(ui, |ui| {
                if let Some(doc) = &mut self.doc {
                    page_list(ui, doc, stage);
                }
            });
    }

    fn central(&mut self, ui: &mut Ui) {
        match &mut self.doc {
            Some(doc) => interact::main_view(ui, doc, self.stage, &self.workers),
            None => self.welcome(ui),
        }
    }

    fn welcome(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.22).max(20.0));
            ui.heading(RichText::new("ScanTailor").size(28.0));
            ui.label(tr!("Split, deskew, crop and binarize scanned pages."));
            ui.add_space(16.0);
            if ui
                .add(Button::new(tr!("New Project…")).min_size(vec2(180.0, 30.0)))
                .clicked()
            {
                self.request(&ctx, Next::New);
            }
            if ui
                .add(Button::new(tr!("Open Project…")).min_size(vec2(180.0, 30.0)))
                .clicked()
            {
                self.request(&ctx, Next::Open(None));
            }
            ui.add_space(8.0);
            ui.label(
                RichText::new(tr!("or drop images, folders or a project file here"))
                    .color(ui.visuals().weak_text_color()),
            );
            let recent = self.settings.recent.clone();
            if !recent.is_empty() {
                ui.add_space(24.0);
                ui.label(RichText::new(tr!("Recent projects")).strong());
                for p in recent {
                    if ui.link(p.display().to_string()).clicked() {
                        self.request(&ctx, Next::Open(Some(p)));
                    }
                }
            }
        });
    }

    // ---- dialogs -------------------------------------------------------------------------------

    fn dialogs(&mut self, ctx: &Context) {
        if self.dialog.is_none() {
            let next = self.waiting.pop_front();
            self.dialog = next.or_else(|| self.offer.take().map(Dialog::Update));
        }
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        let keep = match dialog {
            Dialog::NewProject(np) => self.new_project_dialog(ctx, np),
            Dialog::Unsaved(next) => self.unsaved_dialog(ctx, next),
            Dialog::Dropped(paths) => self.dropped_dialog(ctx, paths),
            Dialog::Settings(draft) => self.settings_dialog(ctx, draft),
            Dialog::About => self.about_dialog(ctx),
            Dialog::CheckingUpdates => self.checking_dialog(ctx),
            Dialog::Update(release) => self.update_dialog(ctx, release),
            Dialog::Updating => self.updating_dialog(ctx),
            Dialog::UpToDate => up_to_date_dialog(ctx),
            Dialog::Report {
                report,
                cancelled,
                elapsed,
            } => self.report_dialog(ctx, report, cancelled, elapsed),
            Dialog::Pdf(report, elapsed) => pdf_dialog(ctx, report, elapsed),
            Dialog::Log => self.log_dialog(ctx),
            Dialog::Error(text) => error_dialog(ctx, text),
        };
        // A dialog may have opened another one, which waits if this one stays.
        if let Some(d) = keep
            && let Some(other) = self.dialog.replace(d)
        {
            self.waiting.push_front(other);
        }
    }

    /// Images dropped on an open project: added to it, or made a new project.
    fn dropped_dialog(&mut self, ctx: &Context, paths: Vec<PathBuf>) -> Option<Dialog> {
        let mut choice = None;
        let r = egui::Modal::new(egui::Id::unique("dropped")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.heading(tr!("Add these images to the project?"));
            ui.label(tr!("They go after the images it has."));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button(tr!("Add to the Project")).clicked() {
                    choice = Some(0);
                }
                if ui.button(tr!("New Project…")).clicked() {
                    choice = Some(1);
                }
                if ui.button(tr!("Cancel")).clicked() {
                    choice = Some(2);
                }
            });
        });
        if choice.is_none() && r.should_close() {
            choice = Some(2);
        }
        match choice {
            Some(0) => {
                self.add_to_project(&paths);
                None
            }
            Some(1) => {
                // The dialog it opens stays.
                self.request(ctx, Next::Inputs(paths));
                None
            }
            Some(_) => None,
            None => Some(Dialog::Dropped(paths)),
        }
    }

    /// Adds the images of `paths` (files and folders) to the open project.
    fn add_to_project(&mut self, paths: &[PathBuf]) {
        let inputs = match collect_inputs(paths) {
            Ok(i) => i,
            Err(e) => {
                self.error(format!("{e:#}"));
                return;
            }
        };
        let Some(doc) = &mut self.doc else {
            return;
        };
        let added = doc.add_images(&inputs);
        if added == 0 {
            self.message(tr!("The project has these images already."));
        } else {
            self.message(trn!(
                "Added {n} image to the project",
                "Added {n} images to the project",
                added
            ));
        }
    }

    fn unsaved_dialog(&mut self, ctx: &Context, next: Next) -> Option<Dialog> {
        let name = self.doc.as_ref().map(Doc::name).unwrap_or_default();
        let mut choice = None;
        let r = egui::Modal::new(egui::Id::unique("unsaved")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.heading(tr!("Save the changes to “{name}”?", name = name));
            ui.label(tr!("They will be lost if you do not save them."));
            if matches!(next, Next::Update(_)) {
                ui.label(tr!(
                    "ScanTailor closes to install the update, then starts again."
                ));
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button(tr!("Save")).clicked() {
                    choice = Some(0);
                }
                let discard = match next {
                    Next::Quit => tr!("Quit Without Saving"),
                    Next::Update(_) => tr!("Update Without Saving"),
                    _ => tr!("Don't Save"),
                };
                if ui.button(discard).clicked() {
                    choice = Some(1);
                }
                if ui.button(tr!("Cancel")).clicked() {
                    choice = Some(2);
                }
            });
        });
        if choice.is_none() && r.should_close() {
            choice = Some(2);
        }
        match choice {
            Some(0) => {
                if self.save(false) {
                    self.proceed(ctx, next);
                }
                None
            }
            Some(1) => {
                self.proceed(ctx, next);
                None
            }
            Some(_) => None,
            None => Some(Dialog::Unsaved(next)),
        }
    }

    fn new_project_dialog(&mut self, ctx: &Context, mut np: NewProject) -> Option<Dialog> {
        let (mut create, mut cancel) = (false, false);
        let mut add_dirs = false;
        let mut add_files = false;
        let mut browse = false;
        let r = egui::Modal::new(egui::Id::unique("new project")).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.heading(tr!("New Project"));
            ui.add_space(8.0);
            ui.label(RichText::new(tr!("Scanned images")).strong());
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
                    if np.inputs.is_empty() {
                        ui.label(
                            RichText::new(tr!("Add folders of scans, or image files."))
                                .color(ui.visuals().weak_text_color()),
                        );
                    }
                    let mut remove = None;
                    for (i, p) in np.inputs.iter().enumerate() {
                        ui.horizontal(|ui| {
                            if ui.small_button("×").on_hover_text(tr!("Remove")).clicked() {
                                remove = Some(i);
                            }
                            ui.label(p.display().to_string());
                        });
                    }
                    if let Some(i) = remove {
                        np.inputs.remove(i);
                        np.inputs_changed();
                    }
                });
            });
            ui.horizontal(|ui| {
                add_dirs = ui.button(tr!("Add Folder…")).clicked();
                add_files = ui.button(tr!("Add Images…")).clicked();
                match &np.found {
                    Ok(0) => {}
                    Ok(n) => {
                        ui.label(trn!("{n} image", "{n} images", *n));
                    }
                    Err(e) => {
                        ui.colored_label(ERROR, e);
                    }
                }
            });
            ui.add_space(8.0);
            ui.label(RichText::new(tr!("Output folder")).strong());
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut np.output).desired_width(440.0));
                browse = ui.button(tr!("Browse…")).clicked();
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(tr!("Resolution of the images that do not record one:"));
                ui.add(number(&mut np.dpi, 50..=2400).suffix(" DPI"));
            });
            if let Some(e) = &np.error {
                ui.colored_label(ERROR, e);
            }
            ui.add_space(8.0);
            ui.separator();
            ui.horizontal(|ui| {
                let ok = matches!(np.found, Ok(n) if n > 0) && !np.output.trim().is_empty();
                create = ui.add_enabled(ok, Button::new(tr!("Create"))).clicked();
                cancel = ui.button(tr!("Cancel")).clicked();
            });
        });
        if add_dirs
            && let Some(dirs) = self
                .file_dialog()
                .set_title(tr!("Add Folders"))
                .pick_folders()
        {
            if let Some(d) = dirs.first() {
                self.settings.last_dir = d.parent().map(Path::to_path_buf).or(Some(d.clone()));
            }
            np.add(dirs);
        }
        if add_files
            && let Some(files) = self
                .file_dialog()
                .set_title(tr!("Add Images"))
                .add_filter(tr!("Images"), INPUT_EXTENSIONS)
                .pick_files()
        {
            if let Some(dir) = files.first().and_then(|f| f.parent()) {
                self.settings.last_dir = Some(dir.to_path_buf());
            }
            np.add(files);
        }
        if browse {
            let mut d = rfd::FileDialog::new().set_title(tr!("Output Folder"));
            let current = PathBuf::from(np.output.trim());
            if current.is_dir() {
                d = d.set_directory(&current);
            } else if let Some(parent) = current.parent().filter(|p| p.is_dir()) {
                d = d.set_directory(parent);
            }
            if let Some(dir) = d.pick_folder() {
                np.output = dir.display().to_string();
            }
        }
        if cancel || (r.should_close() && !create) {
            return None;
        }
        if !create {
            return Some(Dialog::NewProject(np));
        }
        match collect_inputs(&np.inputs) {
            Ok(files) if !files.is_empty() => {
                let options = ProcessingOptions {
                    default_input_dpi: Dpi::square(np.dpi),
                    ..Default::default()
                };
                let out = PathBuf::from(np.output.trim());
                let n = files.len();
                self.set_doc(Project::new(&files, &out, options), None);
                if let Some(doc) = &mut self.doc {
                    doc.dirty = true;
                }
                self.set_stage(Stage::Orientation);
                self.message(new_project_message(n, &out));
                None
            }
            Ok(_) => {
                np.error = Some(tr!("No images found.").into());
                Some(Dialog::NewProject(np))
            }
            Err(e) => {
                np.error = Some(format!("{e:#}"));
                Some(Dialog::NewProject(np))
            }
        }
    }

    fn settings_dialog(&mut self, ctx: &Context, mut d: SettingsDraft) -> Option<Dialog> {
        let (mut ok, mut cancel) = (false, false);
        let busy = self.doc.as_ref().is_some_and(|d| d.batch.is_some());
        let r = egui::Modal::new(egui::Id::unique("settings")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading(tr!("Settings"));
            ui.add_space(8.0);
            ui.add_enabled_ui(!busy, |ui| {
                ui.label(RichText::new(tr!("Image processing")).strong());
                ui.horizontal(|ui| {
                    ui.radio_value(&mut d.accel, AccelMode::Auto, tr!("GPU when available"));
                    ui.radio_value(&mut d.accel, AccelMode::Gpu, "GPU");
                    ui.radio_value(&mut d.accel, AccelMode::Cpu, tr!("CPU only"));
                });
                let now = match self.accel.gpu_info() {
                    Some(g) => tr!(
                        "In use: {gpu} ({backend})",
                        gpu = g.name,
                        backend = g.backend
                    ),
                    None => tr!("In use: the CPU").to_string(),
                };
                ui.label(
                    RichText::new(now)
                        .small()
                        .color(ui.visuals().weak_text_color()),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(tr!("Images processed at the same time:"));
                    ui.checkbox(&mut d.auto_jobs, tr!("automatic ({n})", n = default_jobs()));
                    ui.add_enabled(!d.auto_jobs, number(&mut d.jobs, 1..=32));
                });
            });
            if busy {
                ui.label(
                    RichText::new(tr!(
                        "Pages are being written: wait or cancel to change these."
                    ))
                    .small(),
                );
            }
            ui.add_space(6.0);
            ui.checkbox(
                &mut d.background,
                tr!("Analyze all images in the background"),
            );
            ui.add_space(8.0);
            ui.label(RichText::new(tr!("Updates")).strong());
            ui.checkbox(
                &mut d.check_updates,
                tr!("Check for updates when ScanTailor starts"),
            );
            ui.add_space(8.0);
            ui.separator();
            ui.horizontal(|ui| {
                ok = ui.button(tr!("OK")).clicked();
                cancel = ui.button(tr!("Cancel")).clicked();
            });
        });
        if cancel || (r.should_close() && !ok) {
            return None;
        }
        if !ok {
            return Some(Dialog::Settings(d));
        }
        self.settings.background_analysis = d.background;
        self.settings.check_updates = d.check_updates;
        let jobs = (!d.auto_jobs).then_some(d.jobs.max(1));
        if !busy && (d.accel != self.settings.accel || jobs != self.settings.jobs) {
            self.settings.accel = d.accel;
            self.settings.jobs = jobs;
            self.restart_workers(ctx);
            let text = match self.accel.gpu_info() {
                Some(g) => trn!(
                    "Processing on the GPU {gpu}, {n} image at a time",
                    "Processing on the GPU {gpu}, {n} images at a time",
                    self.jobs,
                    gpu = g.name
                ),
                None => trn!(
                    "Processing on the CPU, {n} image at a time",
                    "Processing on the CPU, {n} images at a time",
                    self.jobs
                ),
            };
            self.message(text);
        }
        None
    }

    fn about_dialog(&mut self, ctx: &Context) -> Option<Dialog> {
        let mut close = false;
        // Modal, like the other dialogs: the window behind takes no clicks while it is open.
        let r = egui::Modal::new(egui::Id::unique("about")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading(format!("ScanTailor {}", env!("CARGO_PKG_VERSION")));
            ui.label(tr!(
                "A Rust port of ScanTailor Universal: post-processing of scanned pages."
            ));
            ui.hyperlink_to(
                "github.com/lrrosa/ScanTailorRust",
                "https://github.com/lrrosa/ScanTailorRust",
            );
            ui.label(tr!("License: GNU GPL version 3 or later."));
            ui.add_space(8.0);
            let gpu = match self.accel.gpu_info() {
                Some(g) => format!("GPU: {} ({}, {})", g.name, g.backend, g.device_type),
                None => tr!("GPU: not used").to_string(),
            };
            ui.label(gpu);
            let s = self.accel.stats();
            ui.label(tr!(
                "Operations on the GPU: {gpu}, on the CPU: {cpu}, GPU fallbacks: {fallbacks}",
                gpu = s.gpu_ops,
                cpu = s.cpu_ops,
                fallbacks = s.gpu_fallbacks
            ));
            ui.add_space(8.0);
            ui.label(RichText::new(tr!("Keyboard and mouse")).strong());
            egui::Grid::new("keys").num_columns(2).show(ui, |ui| {
                for (k, what) in [
                    ("Page Up / Page Down", tr!("previous / next page")),
                    ("Home / End", tr!("first / last page")),
                    (
                        tr!("Ctrl+click, Shift+click"),
                        tr!("select pages in the list"),
                    ),
                    ("Ctrl+A", tr!("select all pages")),
                    (
                        tr!("Right click in the list"),
                        tr!("select the following pages, or every other page"),
                    ),
                    (
                        trc!("key", "Delete"),
                        tr!("Select Content: back to the automatic content box"),
                    ),
                    (tr!("Mouse wheel"), tr!("zoom")),
                    (
                        tr!("Drag"),
                        tr!("move the page (or the handle under the pointer)"),
                    ),
                    (tr!("Double click"), tr!("fit the page in the window")),
                    ("Ctrl+N, Ctrl+O, Ctrl+S", tr!("new, open, save")),
                ] {
                    ui.label(k);
                    ui.label(what);
                    ui.end_row();
                }
            });
            ui.add_space(10.0);
            close = ui.button(tr!("Close")).clicked();
        });
        (!close && !r.should_close()).then_some(Dialog::About)
    }

    fn checking_dialog(&mut self, ctx: &Context) -> Option<Dialog> {
        if !self.updater.checking() {
            // The answer has come.
            return None;
        }
        let mut cancel = false;
        let r = egui::Modal::new(egui::Id::unique("checking updates")).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.heading(tr!("Checking for Updates"));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(tr!("Asking GitHub for the latest version…"));
            });
            ui.add_space(8.0);
            cancel = ui.button(tr!("Cancel")).clicked();
        });
        if cancel || r.should_close() {
            self.updater.cancel();
            return None;
        }
        Some(Dialog::CheckingUpdates)
    }

    fn update_dialog(&mut self, ctx: &Context, release: update::Release) -> Option<Dialog> {
        let busy = self.doc.as_ref().is_some_and(|d| d.batch.is_some());
        let installs = release.download.is_ok();
        // 0: update (or open the page of the release), 1: later, 2: skip this version.
        let mut choice = None;
        let r = egui::Modal::new(egui::Id::unique("update")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading(tr!("A New Version of ScanTailor"));
            ui.add_space(6.0);
            ui.label(tr!(
                "ScanTailor {new} is available. You have version {current}.",
                new = release.version,
                current = env!("CARGO_PKG_VERSION")
            ));
            ui.hyperlink_to(tr!("What's new in this version"), &release.page);
            if let Err(why) = &release.download {
                ui.add_space(4.0);
                ui.label(tr!(
                    "{reason} Download the new version from its page.",
                    reason = why
                ));
            }
            ui.add_space(8.0);
            ui.checkbox(
                &mut self.settings.check_updates,
                tr!("Check for updates when ScanTailor starts"),
            );
            if busy && installs {
                ui.label(
                    RichText::new(tr!("Pages are being written: wait or cancel to update."))
                        .small(),
                );
            }
            ui.add_space(8.0);
            ui.separator();
            ui.horizontal(|ui| {
                let first = if installs {
                    tr!("Update Now")
                } else {
                    tr!("Open Download Page")
                };
                if ui
                    .add_enabled(!(busy && installs), Button::new(first))
                    .clicked()
                {
                    choice = Some(0);
                }
                if ui.button(tr!("Later")).clicked() {
                    choice = Some(1);
                }
                if ui.button(tr!("Skip This Version")).clicked() {
                    choice = Some(2);
                }
            });
        });
        if choice.is_none() && r.should_close() {
            choice = Some(1);
        }
        match choice {
            Some(0) if installs => {
                self.updater.fetch(ctx, release);
                Some(Dialog::Updating)
            }
            Some(0) => {
                ctx.open_url(egui::OpenUrl::new_tab(&release.page));
                None
            }
            Some(2) => {
                self.settings.skipped_version = Some(release.version.to_string());
                None
            }
            Some(_) => None,
            None => Some(Dialog::Update(release)),
        }
    }

    fn updating_dialog(&mut self, ctx: &Context) -> Option<Dialog> {
        let Some((version, progress)) = self.updater.fetching() else {
            // Done: what follows comes from `take_update_events`.
            return None;
        };
        let version = version.to_string();
        let (done, total) = progress.bytes();
        let preparing = progress.preparing();
        let mut cancel = false;
        // Not closed by a click outside or Escape: only by Cancel.
        egui::Modal::new(egui::Id::unique("updating")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.heading(tr!("Updating ScanTailor"));
            ui.add_space(6.0);
            if preparing {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(tr!("Preparing version {version}…", version = version));
                });
            } else {
                ui.label(tr!("Downloading version {version}…", version = version));
                let megabytes = |bytes: u64| i18n::decimal(bytes as f64 / 1e6, 1);
                let (fraction, text) = if total > 0 {
                    (
                        done as f32 / total as f32,
                        tr!(
                            "{done} of {total} MB",
                            done = megabytes(done),
                            total = megabytes(total)
                        ),
                    )
                } else {
                    (0.0, format!("{} MB", megabytes(done)))
                };
                ui.add(ProgressBar::new(fraction).text(text).animate(true));
            }
            ui.add_space(8.0);
            cancel = ui.button(tr!("Cancel")).clicked();
        });
        if cancel {
            self.updater.cancel();
            return None;
        }
        Some(Dialog::Updating)
    }

    fn report_dialog(
        &mut self,
        ctx: &Context,
        report: BatchReport,
        cancelled: bool,
        elapsed: Duration,
    ) -> Option<Dialog> {
        let mut close = false;
        let out_dir = self
            .doc
            .as_ref()
            .map(|d| d.project.output_dir.clone())
            .unwrap_or_default();
        let title = if cancelled {
            tr!("Cancelled")
        } else {
            tr!("Done")
        };
        let r = egui::Modal::new(egui::Id::unique("report")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.heading(title);
            ui.add_space(6.0);
            ui.label(trn!(
                "{n} page written to {folder} in {seconds} s.",
                "{n} pages written to {folder} in {seconds} s.",
                report.outputs.len(),
                folder = out_dir.display(),
                seconds = i18n::decimal(elapsed.as_secs_f64(), 1)
            ));
            if !report.errors.is_empty() {
                ui.add_space(6.0);
                let errors = trn!("{n} error:", "{n} errors:", report.errors.len());
                ui.colored_label(ERROR, errors);
                ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
                    for e in &report.errors {
                        let name = e.file_name();
                        let during = match e.stage {
                            "analyze" => tr!("analysis"),
                            "output" => tr!("output"),
                            other => other,
                        };
                        ui.label(format!("{name} ({during}): {}", e.error));
                    }
                });
            }
            let flagged: Vec<String> = report
                .outputs
                .iter()
                .filter(|o| !o.ink_outside.sides().is_empty())
                .map(|o| o.page.to_string())
                .collect();
            if !flagged.is_empty() {
                ui.add_space(6.0);
                ui.colored_label(
                    WARNING,
                    trn!(
                        "Ink just outside the content box, which may cut text, on {n} page \
                             (marked in the list):",
                        "Ink just outside the content box, which may cut text, on {n} pages \
                             (marked in the list):",
                        flagged.len()
                    ),
                );
                ScrollArea::vertical()
                    .id_salt("ink outside")
                    .max_height(120.0)
                    .show(ui, |ui| ui.label(flagged.join(", ")));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(tr!("Open Folder")).clicked() {
                    open_folder(&out_dir);
                }
                close = ui.button(tr!("Close")).clicked();
            });
        });
        (!close && !r.should_close()).then_some(Dialog::Report {
            report,
            cancelled,
            elapsed,
        })
    }

    fn log_dialog(&mut self, ctx: &Context) -> Option<Dialog> {
        let mut open = true;
        let mut clear = false;
        egui::Window::new(tr!("Log"))
            .id(egui::Id::unique("log"))
            .default_size([560.0, 320.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .max_height(ui.available_height() - 30.0)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for l in &self.log {
                            let mut t = RichText::new(&l.text).monospace();
                            if l.error {
                                t = t.color(ERROR);
                            }
                            ui.label(t);
                        }
                    });
                clear = ui.button(tr!("Clear")).clicked();
            });
        if clear {
            self.log.clear();
        }
        open.then_some(Dialog::Log)
    }
}

/// The themes, as words: the icons of egui's own theme buttons are not in its fonts.
fn theme_menu(ui: &mut Ui) {
    let mut theme = ui.ctx().options(|o| o.theme_preference);
    let before = theme;
    ui.radio_value(&mut theme, egui::ThemePreference::System, tr!("System"));
    ui.radio_value(&mut theme, egui::ThemePreference::Light, tr!("Light"));
    ui.radio_value(&mut theme, egui::ThemePreference::Dark, tr!("Dark"));
    if theme != before {
        ui.ctx().set_theme(theme);
    }
}

fn up_to_date_dialog(ctx: &Context) -> Option<Dialog> {
    let mut ok = false;
    let r = egui::Modal::new(egui::Id::unique("up to date")).show(ctx, |ui| {
        ui.set_max_width(400.0);
        ui.heading(tr!("ScanTailor Is Up to Date"));
        ui.add_space(6.0);
        ui.label(tr!(
            "Version {version} is the latest one.",
            version = env!("CARGO_PKG_VERSION")
        ));
        ui.add_space(10.0);
        ok = ui.button(tr!("OK")).clicked();
    });
    (!ok && !r.should_close()).then_some(Dialog::UpToDate)
}

/// What a PDF export did: the pages in it, those left out and why, those that may be out of
/// date.
fn pdf_dialog(ctx: &Context, report: PdfReport, elapsed: Duration) -> Option<Dialog> {
    let mut close = false;
    let r = egui::Modal::new(egui::Id::unique("pdf report")).show(ctx, |ui| {
        ui.set_width(460.0);
        ui.heading(tr!("PDF Exported"));
        ui.add_space(6.0);
        ui.label(trn!(
            "{n} page in {file} ({size} MB), made in {seconds} s.",
            "{n} pages in {file} ({size} MB), made in {seconds} s.",
            report.pages.len(),
            file = report.path.display(),
            size = i18n::decimal(report.bytes as f64 / 1e6, 1),
            seconds = i18n::decimal(elapsed.as_secs_f64(), 1)
        ));
        if let Some(o) = &report.ocr {
            ui.label(trn!(
                "Text read on {n} page ({words} words).",
                "Text read on {n} pages ({words} words).",
                o.recognized + o.cached,
                words = o.words
            ));
            if o.dropped_words > 0 {
                ui.label(trn!(
                    "{n} unsure word left out.",
                    "{n} unsure words left out.",
                    o.dropped_words
                ));
            }
            if o.many_unsure() {
                ui.label(trn!(
                    "{n} word is unsure, mostly a bit of a picture or a stain: a least confidence \
                     of {least} leaves it out.",
                    "{n} words are unsure, mostly bits of pictures and stains: a least confidence \
                     of {least} leaves them out.",
                    o.unsure_words,
                    least = LIKELY_NOISE
                ));
            }
            if o.failed > 0 {
                ui.add_space(6.0);
                ui.colored_label(
                    WARNING,
                    trn!(
                        "The text of {n} page could not be read:",
                        "The text of {n} pages could not be read:",
                        o.failed
                    ),
                );
                ScrollArea::vertical()
                    .id_salt("unread")
                    .max_height(120.0)
                    .show(ui, |ui| {
                        for p in &report.pages {
                            if let Some(e) = p.ocr.as_ref().and_then(|o| o.error.as_ref()) {
                                ui.label(format!("{}: {e}", p.page));
                            }
                        }
                    });
            }
        }
        if !report.skipped.is_empty() {
            ui.add_space(6.0);
            ui.colored_label(
                WARNING,
                trn!(
                    "{n} page left out:",
                    "{n} pages left out:",
                    report.skipped.len()
                ),
            );
            ScrollArea::vertical()
                .id_salt("left out")
                .max_height(160.0)
                .show(ui, |ui| {
                    for s in &report.skipped {
                        let why = match s.cause {
                            SkipCause::NotAnalyzed => tr!("not analyzed yet").to_string(),
                            SkipCause::NotWritten => tr!("not written yet").to_string(),
                            SkipCause::FileGone => tr!("its file is gone").to_string(),
                            SkipCause::Unreadable => s.reason.clone(),
                        };
                        ui.label(format!("{}: {why}", s.page));
                    }
                });
        }
        let stale: Vec<String> = report
            .pages
            .iter()
            .filter(|p| p.warning.is_some())
            .map(|p| p.page.to_string())
            .collect();
        if !stale.is_empty() {
            ui.add_space(6.0);
            ui.colored_label(
                WARNING,
                trn!(
                    "{n} page written before the last changes, or not from this project:",
                    "{n} pages written before the last changes, or not from this project:",
                    stale.len()
                ),
            );
            ScrollArea::vertical()
                .id_salt("stale")
                .max_height(120.0)
                .show(ui, |ui| ui.label(stale.join(", ")));
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button(tr!("Open PDF")).clicked() {
                open_folder(&report.path);
            }
            if let Some(dir) = report.path.parent()
                && ui.button(tr!("Open Folder")).clicked()
            {
                open_folder(dir);
            }
            close = ui.button(tr!("Close")).clicked();
        });
    });
    (!close && !r.should_close()).then_some(Dialog::Pdf(report, elapsed))
}

fn error_dialog(ctx: &Context, text: String) -> Option<Dialog> {
    let mut ok = false;
    let r = egui::Modal::new(egui::Id::unique("error")).show(ctx, |ui| {
        ui.set_max_width(460.0);
        ui.heading(tr!("Something went wrong"));
        ui.add_space(6.0);
        ui.label(&text);
        ui.add_space(10.0);
        ok = ui.button(tr!("OK")).clicked();
    });
    (!ok && !r.should_close()).then_some(Dialog::Error(text))
}

/// Opens a folder, or a file with the program the system has for it.
fn open_folder(path: &Path) {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    if let Err(e) = std::process::Command::new(program).arg(path).spawn() {
        log::warn!("cannot open {}: {e}", path.display());
    }
}

// ---- the page list ---------------------------------------------------------------------------

fn page_list(ui: &mut Ui, doc: &mut Doc, stage: Stage) {
    let count = doc.list(stage).len();
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let what = if stage.per_image() {
            trn!("{n} image", "{n} images", count)
        } else {
            trn!("{n} page", "{n} pages", count)
        };
        ui.label(RichText::new(what).strong());
        if !stage.per_image() {
            let before = doc.order;
            ComboBox::from_id_salt("order")
                .selected_text(doc.order.title())
                .width(ui.available_width() - 8.0)
                .show_ui(ui, |ui| {
                    for o in Order::ALL {
                        ui.selectable_value(&mut doc.order, o, o.title());
                    }
                })
                .response
                .on_hover_text(tr!("Sort the pages to find those that need a look"));
            if doc.order != before {
                doc.scroll_to_current = true;
            }
        }
    });
    ui.separator();
    let list = doc.list(stage);
    let current = doc.current_in(&list, stage);
    // Images that may be in the wrong orientation, by their proportions or by their text.
    let doubtful: HashSet<usize> = if stage == Stage::Orientation {
        let odd = doc.aspect_outliers().into_iter().map(|o| o.image);
        let by_text = (0..doc.images.len()).filter(|&i| doc.maybe_upside_down(i));
        odd.chain(by_text).collect()
    } else {
        HashSet::new()
    };
    let pitch = ROW_HEIGHT + ui.spacing().item_spacing.y;
    let mut area = ScrollArea::vertical()
        .id_salt("page list")
        .auto_shrink([false, false]);
    if doc.scroll_to_current
        && let Some(c) = current
    {
        let shown = doc.visible.clone();
        if !(c > shown.start && c + 2 < shown.end) {
            let h = ui.available_height();
            area =
                area.vertical_scroll_offset((c as f32 * pitch - (h - ROW_HEIGHT) / 2.0).max(0.0));
        }
    }
    doc.scroll_to_current = false;
    let mut clicked = None;
    let mut right_clicked = None;
    let mut picked = None;
    let out = area.show_rows(ui, ROW_HEIGHT, list.len(), |ui, range| {
        for i in range.clone() {
            let entry = list[i];
            let (rect, resp) =
                ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
            if ui.is_rect_visible(rect) {
                let selected = doc.selection.contains(&entry);
                paint_row(
                    ui,
                    doc,
                    stage,
                    entry,
                    rect,
                    Some(i) == current,
                    selected,
                    doubtful.contains(&entry.image),
                    &resp,
                );
            }
            if resp.clicked() {
                clicked = Some((i, ui.input(|inp| inp.modifiers)));
            }
            if resp.secondary_clicked() {
                right_clicked = Some(i);
            }
            resp.context_menu(|ui| {
                if let Some(p) = pick_menu(ui, stage) {
                    picked = Some(p);
                }
            });
        }
        range
    });
    doc.visible = out.inner;
    if let Some((i, m)) = clicked {
        click_entry(doc, &list, i, m, stage);
    }
    if let Some(i) = right_clicked {
        // The menu acts from the row clicked, as the current one. Outside the selection, the
        // click selects that row alone, as in file managers.
        if !doc.selection.contains(&list[i]) {
            doc.selection.clear();
        }
        doc.select(list[i], stage);
        doc.scroll_to_current = false;
    }
    if let Some(p) = picked {
        doc.pick(p, stage);
    }
}

/// The items that select several entries of the page list at once, from the current one; the
/// one clicked.
fn pick_menu(ui: &mut Ui, stage: Stage) -> Option<Pick> {
    let images = stage.per_image();
    let items = [
        (Pick::All, tr!("Select All")),
        (
            Pick::Following,
            if images {
                tr!("Select This and the Following Images")
            } else {
                tr!("Select This and the Following Pages")
            },
        ),
        (
            Pick::EveryOther,
            if images {
                tr!("Select Every Other Image from This One")
            } else {
                tr!("Select Every Other Page from This One")
            },
        ),
        (Pick::Invert, tr!("Invert Selection")),
    ];
    let select_all = ui.ctx().format_shortcut(&shortcut(Key::A));
    let mut picked = None;
    for (pick, text) in items {
        let mut b = Button::new(text);
        if pick == Pick::All {
            b = b.shortcut_text(select_all.clone());
        }
        if ui.add(b).clicked() {
            picked = Some(pick);
        }
    }
    picked
}

fn click_entry(doc: &mut Doc, list: &[PageId], i: usize, m: Modifiers, stage: Stage) {
    let entry = list[i];
    let current = doc.current_in(list, stage);
    if m.command {
        if doc.selection.is_empty()
            && let Some(c) = current
        {
            doc.selection.insert(list[c]);
        }
        if !doc.selection.remove(&entry) {
            doc.selection.insert(entry);
            doc.select(entry, stage);
        }
    } else if m.shift
        && let Some(c) = current
    {
        let (a, b) = (c.min(i), c.max(i));
        doc.selection = list[a..=b].iter().copied().collect();
    } else {
        doc.selection.clear();
        doc.select(entry, stage);
    }
    // The row is on screen already.
    doc.scroll_to_current = false;
}

#[allow(clippy::too_many_arguments)]
fn paint_row(
    ui: &Ui,
    doc: &mut Doc,
    stage: Stage,
    entry: PageId,
    rect: Rect,
    current: bool,
    selected: bool,
    doubtful: bool,
    resp: &Response,
) {
    let painter = ui.painter_at(rect);
    let visuals = ui.visuals().clone();
    let bg = rect.shrink2(vec2(2.0, 1.0));
    if current {
        painter.rect_filled(bg, 4.0, visuals.selection.bg_fill);
    } else if selected {
        painter.rect_filled(bg, 4.0, visuals.selection.bg_fill.gamma_multiply(0.45));
    } else if resp.hovered() {
        painter.rect_filled(bg, 4.0, visuals.widgets.hovered.weak_bg_fill);
    }
    let thumb = Rect::from_min_max(
        rect.min + vec2(8.0, 6.0),
        pos2(rect.max.x - 8.0, rect.max.y - LABEL_HEIGHT - 4.0),
    );
    match scene::scene_for(doc, entry, stage) {
        Some(sc) => {
            let xf = Xf::fit(&sc.rect, thumb, 2.0);
            let tex = doc.images[entry.image].thumb.as_ref();
            scene::paint_scene(&painter, &sc, tex, &xf);
            scene::paint_overlays(&painter, doc, stage, entry, &sc, &xf, true);
        }
        None => {
            let h = thumb.height() * 0.9;
            let r = Rect::from_center_size(thumb.center(), vec2(h * 0.72, h));
            painter.rect_filled(r, 2.0, visuals.widgets.inactive.bg_fill);
        }
    }

    // `book.pdf #3` for a page of a file of several.
    let name = doc.project.images[entry.image].file_name();
    let side = match entry.sub {
        SubPage::Single => None,
        SubPage::Left => Some(tr!("left")),
        SubPage::Right => Some(tr!("right")),
    };
    let max_chars = ((rect.width() - 16.0) / 6.6) as usize;
    let label = match side {
        Some(side) if !stage.per_image() => {
            let room = max_chars.saturating_sub(side.chars().count() + 3);
            format!("{} · {side}", elide(&name, room))
        }
        _ => elide(&name, max_chars),
    };
    let color = if current {
        visuals.selection.stroke.color
    } else {
        visuals.text_color()
    };
    painter.text(
        pos2(rect.center().x, rect.max.y - LABEL_HEIGHT / 2.0 - 3.0),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(12.0),
        color,
    );

    // A mark for the state of the page.
    let mark = pos2(rect.max.x - 16.0, rect.min.y + 16.0);
    let st = &doc.images[entry.image];
    if st.error.is_some() {
        painter.circle_filled(mark, 8.0, ERROR);
        painter.text(
            mark,
            Align2::CENTER_CENTER,
            "!",
            FontId::proportional(12.0),
            Color32::WHITE,
        );
    } else if doc.is_busy(entry.image)
        && (stage == Stage::Orientation || !doc.is_analyzed(entry.image))
    {
        let t = ui.input(|i| i.time) as f32;
        painter.circle_filled(mark, 8.0, Color32::from_black_alpha(140));
        painter.circle_stroke(mark, 5.0, Stroke::new(1.5, Color32::from_gray(110)));
        let dot = mark + vec2((t * 6.0).cos(), (t * 6.0).sin()) * 5.0;
        painter.circle_filled(dot, 2.0, Color32::WHITE);
        ui.ctx().request_repaint_after(Duration::from_millis(50));
    } else if stage == Stage::Output && doc.ink_outside.contains(&entry) {
        // Written, with ink just outside the content box.
        painter.circle_filled(mark, 8.0, WARNING);
        painter.text(
            mark,
            Align2::CENTER_CENTER,
            "!",
            FontId::proportional(12.0),
            Color32::WHITE,
        );
    } else if stage == Stage::Output && doc.output_status(entry) == OutputStatus::UpToDate {
        painter.circle_filled(mark, 8.0, DONE);
        paint_check(&painter, mark, 10.0, Stroke::new(2.0, Color32::WHITE));
    } else if stage == Stage::Output
        && matches!(
            doc.output_status(entry),
            OutputStatus::Outdated | OutputStatus::Missing
        )
    {
        // Written, but no longer what the settings give.
        painter.circle_filled(mark, 8.0, Color32::from_black_alpha(140));
        paint_check(
            &painter,
            mark,
            10.0,
            Stroke::new(2.0, Color32::from_gray(150)),
        );
    } else if doubtful {
        // Its proportions differ from those of most images, or its text looks upside down: the
        // panel tells.
        painter.circle_filled(mark, 8.0, WARNING);
        painter.text(
            mark,
            Align2::CENTER_CENTER,
            "?",
            FontId::proportional(12.0),
            Color32::WHITE,
        );
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.take_replies();
        self.take_update_events(&ctx);
        self.goto_page();
        self.handle_input(&ctx);

        self.menu_bar(ui);
        self.status_bar(ui);
        self.stage_panel(ui);
        self.page_panel(ui);
        let frame = if self.doc.is_some() {
            egui::Frame::NONE
        } else {
            egui::Frame::central_panel(ui.style())
        };
        egui::CentralPanel::default()
            .frame(frame)
            .show(ui, |ui| self.central(ui));
        self.dialogs(&ctx);

        self.schedule(&ctx);
        self.update_title(&ctx);
        self.screenshot(&ctx);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if self.shot.is_none() {
            self.settings.stage = self.stage;
            eframe::set_value(storage, SETTINGS_KEY, &self.settings);
        }
    }

    fn persist_egui_memory(&self) -> bool {
        self.shot.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_output_is_next_to_the_inputs() {
        let dir = std::env::temp_dir();
        assert_eq!(default_output(std::slice::from_ref(&dir)), dir.join("out"));
        let file = dir.join("scan.tif");
        assert_eq!(default_output(&[file]), dir.join("out"));
    }

    /// Not in the folder of a FineReader project, which is only read.
    #[test]
    fn default_output_is_beside_a_finereader_project() {
        let fr = std::env::temp_dir().join(format!("st-gui-fr-{}", std::process::id()));
        std::fs::create_dir_all(&fr).unwrap();
        std::fs::write(fr.join(finereader::BATCH_FILE), b"FR5BU").unwrap();
        let name = fr.file_name().unwrap().to_string_lossy();
        let beside = std::env::temp_dir().join(format!("{name} (ScanTailor)"));
        assert_eq!(default_output(std::slice::from_ref(&fr)), beside);
        assert_eq!(default_output(&[fr.join(finereader::BATCH_FILE)]), beside);
        assert!(!is_project_file(&fr.join(finereader::BATCH_FILE)));
        let _ = std::fs::remove_dir_all(&fr);
    }

    /// The report of a batch that ends while a dialog is open does not take its place.
    #[test]
    fn reports_wait_for_the_open_dialog() {
        let report = || Dialog::Report {
            report: BatchReport::default(),
            cancelled: false,
            elapsed: Duration::ZERO,
        };
        let (mut open, mut waiting) = (None, VecDeque::new());
        show_dialog(&mut open, &mut waiting, Dialog::Unsaved(Next::Quit));
        show_dialog(&mut open, &mut waiting, report());
        show_dialog(&mut open, &mut waiting, Dialog::Error("an error".into()));
        assert!(matches!(open, Some(Dialog::Unsaved(Next::Quit))));
        assert!(matches!(waiting.pop_front(), Some(Dialog::Report { .. })));
        assert!(matches!(waiting.pop_front(), Some(Dialog::Error(_))));
        assert!(waiting.is_empty());

        // The log is only looked at: it comes back after the report.
        let mut open = Some(Dialog::Log);
        show_dialog(&mut open, &mut waiting, report());
        assert!(matches!(open, Some(Dialog::Report { .. })));
        assert!(matches!(waiting.pop_front(), Some(Dialog::Log)));
    }
}
