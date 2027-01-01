//! The server state (open project, accelerator, last loaded source image, work in the
//! background) and the tools.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::Engine;
use scantailor_core::imageproc::lone::LoneMark;
use scantailor_core::imageproc::{Affine2, PointF, Rect, RectF};
use scantailor_core::io::{self, Dpi, InputImage, OutputImage, SourceImage};
use scantailor_core::ocr::tesseract::split_languages;
use scantailor_core::pdf::write::{LIKELY_NOISE, OcrSummary};
use scantailor_core::preview::SheetView;
use scantailor_core::project::{BatchError, FillZone, OcrIgnoreZone, OcrZone, PictureZone};
use scantailor_core::specks::{self, Doubt, PageMarks};
use scantailor_core::stages::dewarp::Dewarping;
use scantailor_core::{
    Accelerator, AspectOutlier, BwZone, DEFAULT_DEPTH_PERCEPTION, DEFAULT_TEXT_COLORS,
    DewarpCurves, FULL_BOX_SENSITIVITY, ImageAnalysis, ImageOverrides, Orientation,
    OrientationSource, OutputFiles, OutputRecord, PageAnalysis, PageId, PageOverrides, PagePlan,
    PdfBilevelCompression, PdfImageCompression, PdfStep, PictureShape, PictureZoneKind,
    PipelineStage, ProcessingOptions, Project, SplitLayout, ocr, preview,
};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::Ctx;
use crate::job::{Event, Job, Work};
use crate::tools::{self, Tool};

const NO_PROJECT: &str = "no project is open: call new_project or open_project first";

/// The tools that may be called while work runs in the background: those that leave the
/// project, which the work has a copy of, as it is.
const WHILE_WORKING: &[&str] = &[
    "server_info",
    "get_project",
    "save_project",
    "list_pages",
    "get_page",
    "preview_page",
    "preview_analysis",
    "preview_sheet",
    "find_specks",
    "job_status",
];

/// How long a call waits for the work it started, unless told otherwise: many clients give up
/// on a call after 60 seconds.
pub const DEFAULT_WAIT: u64 = 45;
/// How often the work in the background is looked at.
const POLL: Duration = Duration::from_millis(100);

/// The project saved by itself while the pages are written, in the folder of the pages.
const AUTOSAVE: &str = "scantailor-autosave.json";
const AUTOSAVE_EVERY: Duration = Duration::from_secs(15);

/// The results of more pages than this are summed up, unless `details` asks for all of them.
const MAX_LISTED: usize = 40;
/// The pages of `list_pages` and the images of `get_project` shown when no limit is given.
pub const PAGE_LIMIT: usize = 100;

pub struct Server {
    accel: Arc<Accelerator>,
    jobs: usize,
    /// Directories the server may read and write in; empty = anywhere.
    allow: Vec<PathBuf>,
    project: Option<Project>,
    project_file: Option<PathBuf>,
    /// The project changed since it was opened or saved.
    dirty: bool,
    cache: SourceCache,
    /// The work running in the background.
    job: Option<Job>,
    /// How the last work ended, and its tool, until other work starts.
    finished: Option<(&'static str, Result<Value, String>)>,
    /// The file the project was saved to by itself ([`AUTOSAVE`]), until the user's is.
    autosaved: Option<PathBuf>,
    /// When it last was, in the work that runs.
    autosaved_at: Option<Instant>,
}

fn project(p: &Option<Project>) -> Result<&Project> {
    p.as_ref().context(NO_PROJECT)
}

fn project_mut(p: &mut Option<Project>) -> Result<&mut Project> {
    p.as_mut().context(NO_PROJECT)
}

impl Server {
    pub fn new(accel: Accelerator, jobs: usize, allow: &[PathBuf]) -> Self {
        Self {
            accel: Arc::new(accel),
            jobs: jobs.max(1),
            allow: allow.iter().map(|p| normalize(p)).collect(),
            project: None,
            project_file: None,
            dirty: false,
            cache: SourceCache::default(),
            job: None,
            finished: None,
            autosaved: None,
            autosaved_at: None,
        }
    }

    /// Gives back the memory that only a server at work needs: the GPU and the last source
    /// image. The project stays open, and the calls that need the others get them again.
    pub fn release(&mut self) {
        self.accel.release();
        self.cache = SourceCache::default();
    }

    pub fn call(&mut self, name: &str, args: &Value, ctx: &Ctx) -> Result<Vec<Value>> {
        let tool = tools::find(name).with_context(|| format!("unknown tool {name:?}"))?;
        let empty = json!({});
        let a = Args::new(if args.is_null() { &empty } else { args }, tool)?;
        self.poll();
        if let Some(job) = &self.job {
            ensure!(
                WHILE_WORKING.contains(&name),
                "{} is running ({}): wait for it with job_status, or stop it with job_status \
                 stop true",
                job.tool,
                job.progress().message
            );
        }
        match name {
            "server_info" => Ok(text(self.server_info())),
            "new_project" => self.new_project(&a).map(text),
            "open_project" => {
                let path: String = a.req("path")?;
                self.open(Path::new(&path)).map(text)
            }
            "save_project" => self.save_project(&a).map(text),
            "get_project" => {
                let (offset, limit) = paging(&a)?;
                self.project_summary(offset, limit).map(text)
            }
            "set_options" => self.set_options(&a).map(text),
            "analyze" => self.analyze(&a, ctx).map(text),
            "list_pages" => self.list_pages(&a).map(text),
            "get_page" => {
                let id = self.page_arg(&a)?;
                self.ensure_analyzed(id.image)?;
                self.page_details(id).map(text)
            }
            "set_page" => self.set_page(&a).map(text),
            "set_pages" => self.set_pages(&a, ctx).map(text),
            "set_image" => self.set_image(&a).map(text),
            "preview_page" => self.preview_page(&a),
            "preview_analysis" => self.preview_analysis(&a),
            "preview_sheet" => self.preview_sheet(&a, ctx),
            "find_specks" => self.find_specks(&a, ctx),
            "process" => self.process(&a, ctx).map(text),
            "export_pdf" => self.export_pdf(&a, ctx).map(text),
            "job_status" => self.job_status(&a, ctx).map(text),
            _ => bail!("tool {name} is not implemented"),
        }
    }

    fn server_info(&self) -> Value {
        json!({
            "server": {"name": "scantailor-mcp", "version": env!("CARGO_PKG_VERSION")},
            "accelerator": {
                "mode": self.accel.mode(),
                "gpu": self.accel.gpu_info(),
                "gpu_unavailable_because": self.accel.init_error(),
                "operations": self.accel.stats(),
            },
            "parallel_images": self.jobs,
            "allowed_directories": if self.allow.is_empty() { json!("any") } else { json!(self.allow) },
            "input_extensions": io::INPUT_EXTENSIONS,
            "ocr": ocr_info(),
            "running": self.job.as_ref().map(|job| job.tool),
            "project": self.project.as_ref().map(|p| json!({
                "file": self.project_file,
                "images": p.images.len(),
                "analyzed_images": p.images.len() - p.unanalyzed().len(),
                "output_dir": p.output_dir,
                "unsaved_changes": self.dirty,
            })),
        })
    }

    // ---- work in the background -------------------------------------------------------------

    /// Whether work runs in the background: [`Server::poll`] has to be called now and then.
    pub fn is_working(&self) -> bool {
        self.job.is_some()
    }

    /// Takes what the work in the background sent since the last time.
    pub fn poll(&mut self) {
        while let Some(event) = self.job.as_ref().and_then(|job| job.next(Duration::ZERO)) {
            self.take(event);
        }
    }

    /// Stops the work in the background and waits for its end.
    pub fn stop_work(&mut self) {
        while let Some(job) = &self.job {
            job.stop();
            if let Some(event) = job.next(POLL) {
                self.take(event);
            }
        }
    }

    /// Puts what the work found and wrote in the project.
    fn take(&mut self, event: Event) {
        match event {
            Event::Analyzed(list) => {
                if let Some(p) = &mut self.project {
                    for (i, analysis) in list {
                        p.images[i].analysis = Some(analysis);
                        p.images[i].previous_analysis = None;
                    }
                }
                self.dirty = true;
            }
            Event::Written(outputs) => {
                if let Some(p) = &mut self.project {
                    p.record_outputs(&outputs);
                }
                self.dirty = true;
            }
            Event::Done(result) => {
                let Some(job) = self.job.take() else { return };
                if job.tool == "process" && self.dirty {
                    self.autosave();
                }
                self.finished = Some((job.tool, result.map_err(|e| format!("{e:#}"))));
                return;
            }
        }
        // While pages are written: hours of work may be in what the client loses with the
        // server.
        if self.job.as_ref().is_some_and(|job| job.tool == "process")
            && self
                .autosaved_at
                .is_none_or(|at| at.elapsed() >= AUTOSAVE_EVERY)
        {
            self.autosave();
        }
    }

    /// Saves the project beside the pages, apart from the file of the user.
    fn autosave(&mut self) {
        let Some(p) = &self.project else { return };
        let path = p.output_dir.join(AUTOSAVE);
        let saved = std::fs::create_dir_all(&p.output_dir)
            .map_err(anyhow::Error::from)
            .and_then(|()| p.save(&path));
        match saved {
            Ok(()) => self.autosaved = Some(path),
            Err(e) => log::warn!("the project was not saved to {}: {e:#}", path.display()),
        }
        self.autosaved_at = Some(Instant::now());
    }

    /// Runs `work` on a copy of the project, and waits for it as the call `a` says. Returns its
    /// result, or how far it is.
    fn run(
        &mut self,
        tool: &'static str,
        a: &Args,
        ctx: &Ctx,
        work: impl FnOnce(Project, &Accelerator, usize, &Work) -> Result<Value> + Send + 'static,
    ) -> Result<Value> {
        let wait = wait_arg(a)?;
        let p = project(&self.project)?.clone();
        let (accel, jobs) = (self.accel.clone(), self.jobs);
        self.finished = None;
        self.autosaved_at = None;
        self.job = Some(Job::start(tool, move |w| work(p, &accel, jobs, w))?);
        if !self.wait(wait, ctx)? {
            return Ok(self.working());
        }
        // It stays for job_status too.
        match &self.finished {
            Some((_, Ok(v))) => Ok(self.with_autosave(tool, v.clone())),
            Some((_, Err(e))) => Err(anyhow!(e.clone())),
            None => bail!("internal error: no result"),
        }
    }

    /// Waits up to `wait` for the work in the background, with progress; returns whether it
    /// ended. A cancelled call stops the work.
    fn wait(&mut self, wait: Duration, ctx: &Ctx) -> Result<bool> {
        let until = Instant::now() + wait;
        let tell = |job: &Job| {
            let p = job.progress();
            if p.total > 0 {
                ctx.notify(p.done, p.total, &p.message);
            }
        };
        while let Some(job) = &self.job {
            if ctx.check().is_err() {
                self.stop_work();
                break;
            }
            tell(job);
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            if let Some(event) = job.next(left.min(POLL)) {
                // This may be the end, right after steps not told yet.
                tell(job);
                self.take(event);
            }
        }
        ctx.check()?;
        Ok(true)
    }

    /// How far the work in the background is.
    fn working(&self) -> Value {
        let Some(job) = &self.job else {
            return json!({"running": null});
        };
        let p = job.progress();
        let v = json!({
            "running": job.tool,
            "done": p.done,
            "total": p.total,
            "message": p.message,
            "seconds": job.started.elapsed().as_secs_f64(),
            "note": "it goes on in the background: call job_status to wait for the rest and get \
                the result, or job_status with stop true to stop it. The pages can be looked at \
                meanwhile, not changed.",
        });
        self.with_autosave(job.tool, v)
    }

    /// The result `v` of `tool`, with the file the project was saved to by itself while the
    /// pages were written.
    fn with_autosave(&self, tool: &str, mut v: Value) -> Value {
        if tool == "process"
            && let Some(path) = &self.autosaved
            && let Some(o) = v.as_object_mut()
        {
            o.insert("autosaved".into(), json!(path));
        }
        v
    }

    fn job_status(&mut self, a: &Args, ctx: &Ctx) -> Result<Value> {
        let wait = wait_arg(a)?;
        if a.get::<bool>("stop")?.unwrap_or(false) {
            self.stop_work();
        }
        if !self.wait(wait, ctx)? {
            return Ok(self.working());
        }
        match &self.finished {
            Some((tool, Ok(v))) => {
                Ok(json!({"finished": tool, "result": self.with_autosave(tool, v.clone())}))
            }
            Some((tool, Err(e))) => bail!("{tool} failed: {e}"),
            None => Ok(json!({
                "running": null,
                "note": "no work was started (analyze, process, export_pdf or set_pages) since the \
                    server started",
            })),
        }
    }

    // ---- project ----------------------------------------------------------------------------

    fn new_project(&mut self, a: &Args) -> Result<Value> {
        let inputs: Vec<String> = a.req("inputs")?;
        ensure!(!inputs.is_empty(), "inputs is empty");
        let paths = inputs
            .iter()
            .map(|p| check_path(&self.allow, Path::new(p)))
            .collect::<Result<Vec<_>>>()?;
        let files = io::collect_inputs(&paths)?;
        ensure!(
            !files.is_empty(),
            "no images in the inputs (extensions: {})",
            io::INPUT_EXTENSIONS.join(", ")
        );
        for f in &files {
            check_path(&self.allow, &f.path)?;
        }
        let output_dir = check_path(&self.allow, Path::new(&a.req::<String>("output_dir")?))?;
        let mut options = ProcessingOptions::default();
        if let Some(patch) = a.raw("options") {
            options = patch_options(&options, patch)?;
        }
        let replaced_unsaved = self.project.is_some() && self.dirty;
        self.project = Some(Project::new(&files, &output_dir, options));
        self.project_file = None;
        self.dirty = true;
        self.autosaved = None;
        let mut v = self.project_summary(0, PAGE_LIMIT)?;
        if replaced_unsaved {
            v["note"] = json!("the previous project had unsaved changes");
        }
        let autosave = output_dir.join(AUTOSAVE);
        if autosave.is_file() {
            v["autosaved"] = json!(autosave);
            v["autosaved_note"] = json!(
                "the output folder has the project of an earlier process that was not saved: to \
                 go on with it instead, open it with open_project, and process with \
                 only_changed true writes the pages that are left"
            );
        }
        Ok(v)
    }

    /// Opens a project file (the `open_project` tool and `--project`).
    pub fn open(&mut self, path: &Path) -> Result<Value> {
        let path = check_path(&self.allow, path)?;
        let p = Project::load(&path)?;
        for img in &p.images {
            check_path(&self.allow, &img.path)?;
        }
        check_path(&self.allow, &p.output_dir)?;
        self.project = Some(p);
        self.autosaved = None;
        self.dirty = false;
        // The file saved by the server is not one of the user's: it is still to be saved.
        if path.file_name().is_some_and(|n| n == AUTOSAVE) {
            self.project_file = None;
            self.dirty = true;
            self.autosaved = Some(path);
        } else {
            self.project_file = Some(path);
        }
        self.project_summary(0, PAGE_LIMIT)
    }

    fn save_project(&mut self, a: &Args) -> Result<Value> {
        let path = match a.get::<String>("path")? {
            Some(p) => check_path(&self.allow, Path::new(&p))?,
            None => self
                .project_file
                .clone()
                .context("the project has no file yet: give a path")?,
        };
        let p = project(&self.project)?;
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("cannot create {}", dir.display()))?;
        }
        p.save(&path)?;
        let images = p.images.len();
        // What was saved by itself is in this file now.
        if let Some(auto) = self.autosaved.take()
            && auto != path
        {
            match std::fs::remove_file(&auto) {
                Ok(()) => log::debug!("{} removed", auto.display()),
                Err(e) => log::warn!("cannot remove {}: {e}", auto.display()),
            }
        }
        self.project_file = Some(path.clone());
        self.dirty = false;
        Ok(json!({"saved": path, "images": images}))
    }

    fn project_summary(&self, offset: usize, limit: usize) -> Result<Value> {
        let p = project(&self.project)?;
        let images: Vec<Value> = (0..p.images.len())
            .skip(offset)
            .take(limit)
            .map(|i| image_entry(p, i))
            .collect();
        let mut v = json!({
            "project_file": self.project_file,
            "unsaved_changes": self.dirty,
            "output_dir": p.output_dir,
            "options": options_value(&p.options),
            "image_count": p.images.len(),
            "analyzed_images": p.images.len() - p.unanalyzed().len(),
            "offset": offset,
            "images": images,
        });
        next_offset(&mut v, offset, limit, p.images.len());
        Ok(v)
    }

    fn set_options(&mut self, a: &Args) -> Result<Value> {
        let output_dir = a
            .get::<String>("output_dir")?
            .map(|d| check_path(&self.allow, Path::new(&d)))
            .transpose()?;
        let p = project_mut(&mut self.project)?;
        let analyzed = |p: &Project| p.images.len() - p.unanalyzed().len();
        let before = analyzed(p);
        if let Some(patch) = a.raw("options") {
            let options = patch_options(&p.options, patch)?;
            p.set_options(options);
        }
        if let Some(dir) = output_dir {
            p.output_dir = dir;
        }
        let discarded = before - analyzed(p);
        self.dirty = true;
        let mut v = json!({"options": options_value(&p.options), "output_dir": p.output_dir});
        if discarded > 0 {
            v["analysis_discarded"] = json!(discarded);
            v["note"] = json!("the images will be analyzed again by analyze or process");
        }
        let unknown = p.pages_of_unknown_print();
        if p.options.output.threshold.is_auto() && unknown > 0 {
            v["threshold_auto_note"] = json!(format!(
                "{unknown} pages were analyzed by a version that did not measure how light they \
                 are, and get the adjustment of the options: analyze with from_stage \
                 select_content measures them"
            ));
        }
        Ok(v)
    }

    // ---- analysis ---------------------------------------------------------------------------

    /// Analyzes image `idx` if it is not; returns whether it did.
    fn ensure_analyzed(&mut self, idx: usize) -> Result<bool> {
        let p = project_mut(&mut self.project)?;
        let img = p.image(idx)?;
        if img.analysis.is_some() {
            return Ok(false);
        }
        let input = img.input();
        let src = self.cache.get(&input)?;
        let analysis = p
            .analyze_source(idx, &src, &self.accel)
            .with_context(|| format!("cannot analyze {input}"))?;
        p.images[idx].analysis = Some(analysis);
        self.dirty = true;
        Ok(true)
    }

    /// Analyzes the images `todo`, `jobs` at a time, with progress; returns the errors.
    fn analyze_images(&mut self, todo: &[usize], ctx: &Ctx) -> Result<Vec<BatchError>> {
        let jobs = self.jobs;
        let p = project_mut(&mut self.project)?;
        let mut errors = Vec::new();
        let mut done = 0;
        for chunk in todo.chunks(jobs) {
            ctx.check()?;
            errors.extend(p.analyze(&self.accel, Some(chunk), false, jobs));
            done += chunk.len();
            ctx.progress(
                done,
                todo.len(),
                &format!("analyzed {done} of {} images", todo.len()),
            );
        }
        if !todo.is_empty() {
            self.dirty = true;
        }
        Ok(errors)
    }

    fn analyze(&mut self, a: &Args, ctx: &Ctx) -> Result<Value> {
        let force = a.get::<bool>("force")?.unwrap_or(false);
        let from: Option<PipelineStage> = a.get("from_stage")?;
        ensure!(
            from.is_none_or(|s| s <= PipelineStage::SelectContent),
            "from_stage is one of the stages of the analysis: fix_orientation, split_pages, \
             deskew, select_content"
        );
        // From the orientation is the whole analysis.
        let (force, from) = match from {
            Some(PipelineStage::FixOrientation) => (true, None),
            other => (force || other.is_some(), other),
        };
        let images: Option<Vec<usize>> = a.get("images")?;
        let p = project(&self.project)?;
        let targets: Vec<usize> = match images {
            Some(list) => {
                for &i in &list {
                    p.image(i)?;
                }
                list
            }
            None => (0..p.images.len()).collect(),
        };
        let todo: Vec<usize> = targets
            .iter()
            .copied()
            .filter(|&i| force || p.images[i].analysis.is_none())
            .collect();
        let details = details(a, targets.len())?;
        self.run("analyze", a, ctx, move |mut p, accel, jobs, work| {
            let started = Instant::now();
            let how = Analyze {
                force,
                from,
                total: todo.len(),
            };
            let (done, errors) = analyze_in_job(&mut p, accel, jobs, &todo, how, work);
            let mut v = json!({
                "analyzed": done - errors.len(),
                "already_analyzed": targets.len() - todo.len(),
                "seconds": started.elapsed().as_secs_f64(),
                "errors": errors,
            });
            if done < todo.len() {
                v["stopped"] = json!(true);
                v["not_analyzed"] = json!(todo.len() - done);
            }
            if details {
                v["images"] = targets.iter().map(|&i| image_brief(&p, i)).collect();
            } else {
                v["summary"] = analysis_summary(&p, &targets);
                v["note"] = json!(
                    "many images: list_pages (brief true for one short line a page), get_page or \
                     details true give their pages one by one"
                );
            }
            let warnings: Vec<Value> = p
                .aspect_outliers()
                .iter()
                .map(|o| {
                    json!({
                        "image": o.image,
                        "file": p.images[o.image].file_name(),
                        "warning": o.message(),
                    })
                })
                .collect();
            if !warnings.is_empty() {
                v["warnings"] = json!(warnings);
            }
            let turned: Vec<Value> = targets
                .iter()
                .filter_map(|&i| {
                    let a = p.images[i].analysis.as_ref()?;
                    (a.orientation_source == OrientationSource::Detected
                        && a.orientation != p.options.orientation)
                        .then(|| {
                            json!({
                                "image": i,
                                "file": p.images[i].file_name(),
                                "orientation": a.orientation,
                            })
                        })
                })
                .collect();
            if let Some(light) = light_prints(&p, &targets) {
                v["light_prints"] = light;
            }
            if !turned.is_empty() {
                v["turned"] = json!(turned);
                v["turned_note"] = json!(
                    "the text of these images showed another orientation than that of the \
                     options; set_image with an orientation overrides it"
                );
            }
            let doubtful: Vec<Value> = targets
                .iter()
                .filter(|&&i| {
                    let a = p.images[i].analysis.as_ref();
                    a.is_some_and(|a| a.maybe_upside_down)
                })
                .map(|&i| json!({"image": i, "file": p.images[i].file_name()}))
                .collect();
            if !doubtful.is_empty() {
                v["maybe_upside_down"] = json!(doubtful);
                v["maybe_upside_down_note"] = json!(
                    "the text of these images looks upside down, but there is too little of it \
                     to turn them for it: look at them, and turn the ones that are with \
                     set_image orientation upside_down"
                );
            }
            Ok(v)
        })
    }

    // ---- pages ------------------------------------------------------------------------------

    fn page_arg(&self, a: &Args) -> Result<PageId> {
        let id: PageId = a.req::<String>("page")?.parse()?;
        project(&self.project)?.image(id.image)?;
        Ok(id)
    }

    fn list_pages(&self, a: &Args) -> Result<Value> {
        let (offset, limit) = paging(a)?;
        let p = project(&self.project)?;
        let plans = p.plan();
        let odd = p.aspect_outliers();
        let files = p.output_files();
        let brief = a.get::<bool>("brief")?.unwrap_or(false);
        let limit = if brief && !a.has("limit") {
            BRIEF_LIMIT
        } else {
            limit
        };
        let pages: Vec<Value> = plans
            .iter()
            .skip(offset)
            .take(limit)
            .map(|plan| match brief {
                true => page_line(p, &files, plan),
                false => page_entry(p, &files, plan, &odd),
            })
            .collect();
        let changed = plans
            .iter()
            .filter(|plan| files.status(plan).changed())
            .count();
        let mut v = json!({
            "output_dir": p.output_dir,
            "output_dpi": dpi_value(p.options.output.dpi),
            "total_pages": plans.len(),
            "changed_pages": changed,
            "offset": offset,
            "pages": pages,
            "unanalyzed_images": p.unanalyzed(),
        });
        if brief {
            v["columns"] = json!(PAGE_LINE);
        }
        next_offset(&mut v, offset, limit, plans.len());
        Ok(v)
    }

    fn page_details(&self, id: PageId) -> Result<Value> {
        let p = project(&self.project)?;
        let a = p.analysis(id.image)?;
        let pa = p.page_analysis(id)?;
        let plan = p.plan_for(id)?;
        let o = p.page_overrides(id);
        let img = &p.images[id.image];
        let oo = &p.options.output;
        let output = p.output_path(id);
        Ok(json!({
            "page": id,
            "input": img.path,
            "input_page": img.page,
            "image": {
                "size": [a.width, a.height],
                "dpi": dpi_value(a.dpi),
                "dpi_source": a.dpi_source,
                "color": a.color,
                "orientation": a.orientation,
                "orientation_source": a.orientation_source,
                "maybe_upside_down": a.maybe_upside_down,
                "work_dpi": a.work_dpi,
                "work_size": a.work_size,
                "split": a.split,
                "split_detected": a.split_detected,
                "overrides": img.overrides,
            },
            "analysis": analysis_value(pa),
            "layout": plan,
            "overrides": o,
            "effective": {
                "margins": o.margins.unwrap_or(p.options.page_layout.margins),
                "match_layout": o.match_layout.unwrap_or(p.options.page_layout.match_layout),
                "color_mode": o.color_mode.unwrap_or(oo.color_mode),
                "dewarping": o.dewarping.unwrap_or(oo.dewarping),
                "threshold": p.page_threshold(id),
                "despeckle": o.despeckle.unwrap_or(oo.despeckle.into()),
                "normalize_illumination": o
                    .normalize_illumination
                    .unwrap_or(oo.normalize_illumination),
                "output_dpi": dpi_value(oo.dpi),
            },
            "output": output,
            "output_exists": output.exists(),
            "output_status": p.output_status(&plan),
            "units": "image.work_size and analysis.outline: pixels of the oriented image at \
                work_dpi; analysis.page_size, analysis.content_box, layout.content and \
                layout.page_rect: pixels of the deskewed page at work_dpi; margins and size_mm: \
                millimeters; rotation: degrees clockwise; layout.output_size: pixels at the \
                output dpi.",
        }))
    }

    fn set_page(&mut self, a: &Args) -> Result<Value> {
        let id = self.page_arg(a)?;
        self.ensure_analyzed(id.image)?;
        let p = project_mut(&mut self.project)?;
        let current = p.page_overrides(id);
        let mut o = settings_of_page(a, p, id, current, &self.accel, &mut self.cache)?;
        p.set_page_overrides(id, o.clone())?;
        let reanalyzed = p.images[id.image].analysis.is_none();
        if a.get::<bool>("zones_from_pictures")?.unwrap_or(false) {
            self.ensure_analyzed(id.image)?;
            let p = project(&self.project)?;
            let plan = p.plan_for(id)?;
            let src = self.cache.get(&p.images[id.image].input())?;
            let zones = p.found_picture_zones(&self.accel, &plan, &src)?;
            o.picture_zones.extend(zones);
            o.picture_shape = Some(PictureShape::Off);
            project_mut(&mut self.project)?.set_page_overrides(id, o)?;
        }
        self.dirty = true;
        self.ensure_analyzed(id.image)?;
        let mut v = self.page_details(id)?;
        v["reanalyzed"] = json!(reanalyzed);
        Ok(v)
    }

    fn set_pages(&mut self, a: &Args, ctx: &Ctx) -> Result<Value> {
        let items = self.page_changes(a)?;
        let details = details(a, items.len())?;
        let tool = tools::find("set_page").context("no set_page tool")?;
        let where_ = |n: usize, id: Option<PageId>| match id {
            Some(id) => format!("pages[{n}] (page {id})"),
            None => format!("pages[{n}]"),
        };
        let mut ids = Vec::with_capacity(items.len());
        {
            let p = project(&self.project)?;
            for (n, item) in items.iter().enumerate() {
                let args = Args::new(item, tool).with_context(|| where_(n, None))?;
                let id: PageId = args
                    .req::<String>("page")
                    .and_then(|s| s.parse())
                    .with_context(|| where_(n, None))?;
                p.image(id.image).with_context(|| where_(n, Some(id)))?;
                ids.push(id);
            }
        }
        // The pages of an image are known once it is analyzed.
        let p = project(&self.project)?;
        let todo: Vec<usize> = ids
            .iter()
            .map(|id| id.image)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|&i| p.images[i].analysis.is_none())
            .collect();
        let errors = self.analyze_images(&todo, ctx)?;
        if let Some(e) = errors.first() {
            bail!(
                "nothing was changed: cannot analyze image {} ({}): {}",
                e.image,
                e.file_name(),
                e.error
            );
        }

        // Every change is checked before any is applied.
        let p = project_mut(&mut self.project)?;
        let mut changes: BTreeMap<PageId, PageOverrides> = BTreeMap::new();
        for (n, (item, &id)) in items.iter().zip(&ids).enumerate() {
            // Zones placed on the preview of a dewarped page take a moment: its curves are found.
            ctx.check()?;
            let args = Args::new(item, tool)?;
            let current = match changes.get(&id) {
                Some(o) => o.clone(),
                None => p.page_overrides(id),
            };
            let o = settings_of_page(&args, p, id, current, &self.accel, &mut self.cache)
                .with_context(|| format!("nothing was changed: {}", where_(n, Some(id))))?;
            changes.insert(id, o);
        }
        for (&id, o) in &changes {
            p.set_page_overrides(id, o.clone())?;
        }
        self.dirty = true;
        let dropped: Vec<usize> = changes
            .keys()
            .map(|id| id.image)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|&i| p.images[i].analysis.is_none())
            .collect();
        let again = dropped.clone();
        let changed: BTreeSet<PageId> = changes.into_keys().collect();
        let report = move |p: &Project, errors: &[BatchError], left: usize| {
            let mut v = json!({
                "changed": changed.len(),
                "reanalyzed_images": dropped,
                "errors": errors,
            });
            if left > 0 {
                v["stopped"] = json!(true);
                v["not_analyzed"] = json!(left);
            }
            if details {
                let odd = p.aspect_outliers();
                let files = p.output_files();
                v["pages"] = p
                    .plan()
                    .iter()
                    .filter(|plan| changed.contains(&plan.id))
                    .map(|plan| page_entry(p, &files, plan, &odd))
                    .collect();
            } else {
                v["note"] = json!("many pages: list_pages or details true give them one by one");
            }
            v
        };
        if again.is_empty() {
            return Ok(report(project(&self.project)?, &[], 0));
        }
        self.run("set_pages", a, ctx, move |mut p, accel, jobs, work| {
            let how = Analyze {
                force: false,
                from: None,
                total: again.len(),
            };
            let (done, errors) = analyze_in_job(&mut p, accel, jobs, &again, how, work);
            Ok(report(&p, &errors, again.len() - done))
        })
    }

    /// The changes of `set_pages`: its list, or that of its file.
    fn page_changes(&self, a: &Args) -> Result<Vec<Value>> {
        let items = match (a.get::<Vec<Value>>("pages")?, a.get::<String>("file")?) {
            (Some(list), None) => list,
            (None, Some(file)) => {
                let path = check_path(&self.allow, Path::new(&file))?;
                let text = std::fs::read_to_string(&path)
                    .with_context(|| format!("cannot read {}", path.display()))?;
                // Some editors write the mark of UTF-8 first.
                let v: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
                    .with_context(|| format!("{} is not JSON", path.display()))?;
                let list = match v {
                    Value::Array(list) => Some(list),
                    Value::Object(mut o) => match o.remove("pages") {
                        Some(Value::Array(list)) => Some(list),
                        _ => None,
                    },
                    _ => None,
                };
                list.with_context(|| {
                    format!(
                        "{} is not a list of changes, nor an object with one in pages",
                        path.display()
                    )
                })?
            }
            _ => bail!("give either pages, the list of changes, or file, a JSON file with it"),
        };
        ensure!(!items.is_empty(), "there are no changes in the list");
        Ok(items)
    }

    fn set_image(&mut self, a: &Args) -> Result<Value> {
        let idx: usize = a.req("image")?;
        let p = project_mut(&mut self.project)?;
        p.image(idx)?;
        let mut o = if a.get::<bool>("reset")?.unwrap_or(false) {
            ImageOverrides::default()
        } else {
            p.images[idx].overrides.clone()
        };
        if a.has("dpi") {
            o.dpi = a.get("dpi")?;
            if let Some(d) = o.dpi {
                ensure!(
                    d.is_plausible(),
                    "dpi {d} is not between {} and {} DPI",
                    Dpi::RANGE.start(),
                    Dpi::RANGE.end()
                );
            }
        }
        if a.has("orientation") {
            o.orientation = a.get("orientation")?;
        }
        if a.has("layout") {
            o.layout = a.get("layout")?;
        }
        if a.has("split") {
            o.split = a.get("split")?;
            if let Some(s) = &o.split {
                check_split(s)?;
            }
        }
        p.set_image_overrides(idx, o)?;
        let reanalyzed = p.images[idx].analysis.is_none();
        self.dirty = true;
        self.ensure_analyzed(idx)?;
        let p = project(&self.project)?;
        let mut v = image_brief(p, idx);
        v["overrides"] = json!(p.images[idx].overrides);
        v["reanalyzed"] = json!(reanalyzed);
        Ok(v)
    }

    // ---- previews ---------------------------------------------------------------------------

    fn preview_page(&mut self, a: &Args) -> Result<Vec<Value>> {
        let id = self.page_arg(a)?;
        let max_size = a.get::<u32>("max_size")?.unwrap_or(1000).clamp(64, 4096);
        let max_dpi = a.get::<u32>("max_dpi")?.unwrap_or(300).clamp(10, 1200);
        let region = a.get::<[f64; 4]>("region")?;
        let format = a.get::<String>("format")?;
        let png = match format.as_deref() {
            None | Some("auto") => None,
            Some("png") => Some(true),
            Some("jpeg" | "jpg") => Some(false),
            Some(f) => bail!("format must be auto, png or jpeg, not {f:?}"),
        };
        // The part of the page to show, as fractions.
        let (fx, fy, fw, fh) = match region {
            None => (0.0, 0.0, 1.0, 1.0),
            Some([x, y, w, h]) => {
                ensure!(
                    [x, y, w, h].iter().all(|v| (0.0..=1.0).contains(v)) && w > 0.0 && h > 0.0,
                    "region is [x, y, width, height] as fractions of the page (0..1)"
                );
                (x, y, w.min(1.0 - x), h.min(1.0 - y))
            }
        };
        ensure!(fw > 0.0 && fh > 0.0, "the region lies outside the page");
        self.ensure_analyzed(id.image)?;

        let p = project(&self.project)?;
        let plan = p.plan_for(id)?;
        let out = p.options.output.dpi;
        let longest = (plan.output_size[0] as f64 * fw)
            .max(plan.output_size[1] as f64 * fh)
            .max(1.0);
        let factor = (max_size as f64 / longest)
            .min(max_dpi as f64 / out.max() as f64)
            .min(1.0);
        let dpi = Dpi::new(
            ((out.x as f64 * factor).round() as u32).max(10),
            ((out.y as f64 * factor).round() as u32).max(10),
        );
        let src = self.cache.get(&p.images[id.image].input())?;
        let (rendered, kind) = preview::reduced_page(p, &self.accel, &plan, &src, dpi)?;
        let img = if region.is_some() {
            let (w, h) = rendered.size();
            let (w, h) = (w as f64, h as f64);
            rendered.crop(Rect::new(
                (fx * w).round() as i32,
                (fy * h).round() as i32,
                ((fw * w).round() as i32).max(1),
                ((fh * h).round() as i32).max(1),
            ))
        } else {
            rendered
        };
        let png = png.unwrap_or(kind == "bilevel");
        let mut info = json!({
            "page": id,
            "preview_size": img.size(),
            "preview_dpi": dpi_value(dpi),
            "region": region,
            "output_size": plan.output_size,
            "output_dpi": dpi_value(out),
            "kind": kind,
        });
        let image = image_block(&img, dpi, png, &mut info)?;
        Ok(vec![text_block(info), image])
    }

    fn preview_analysis(&mut self, a: &Args) -> Result<Vec<Value>> {
        let idx: usize = a.req("image")?;
        let max_size = a.get::<u32>("max_size")?.unwrap_or(1000).clamp(64, 4096);
        self.ensure_analyzed(idx)?;
        let p = project(&self.project)?;
        let src = self.cache.get(&p.images[idx].input())?;
        let img = OutputImage::Rgb(preview::analysis_overlay(
            p,
            &self.accel,
            idx,
            &src,
            max_size,
        )?);
        let mut info = image_brief(p, idx);
        info["legend"] = json!(
            "blue: page outlines from the split; red: content boxes; green: page rectangles with margins; magenta: the paper, where dark borders were found around it"
        );
        info["preview_size"] = json!(img.size());
        let image = image_block(&img, Dpi::square(72), false, &mut info)?;
        Ok(vec![text_block(info), image])
    }

    fn preview_sheet(&mut self, a: &Args, ctx: &Ctx) -> Result<Vec<Value>> {
        let view = match a.get::<String>("view")?.as_deref() {
            None | Some("boxes") => SheetView::Boxes,
            Some("output") => SheetView::Output,
            Some(v) => bail!("view must be boxes or output, not {v:?}"),
        };
        let png = match a.get::<String>("format")?.as_deref() {
            None | Some("auto" | "jpeg" | "jpg") => false,
            Some("png") => true,
            Some(f) => bail!("format must be auto, png or jpeg, not {f:?}"),
        };
        let cell = a.get::<u32>("cell_size")?.unwrap_or(240).clamp(64, 800);
        // The sheet fits 4096 x 4096 pixels.
        let max_columns = (4090 / (cell + 6)).max(1);
        let columns = a.get::<u32>("columns")?.unwrap_or(6).clamp(1, max_columns);
        let max_cells = (columns * (4090 / (cell + 28)).max(1)).min(100) as usize;
        let limit = a.get::<usize>("limit")?.unwrap_or(30).clamp(1, max_cells);
        let Chosen {
            pages: selected,
            offset,
            total,
        } = self.chosen_pages(a, limit, ctx)?;
        ensure!(
            selected.len() <= max_cells,
            "give 1 to {max_cells} pages for a cell_size of {cell} and {columns} columns"
        );
        let p = project(&self.project)?;
        let columns = columns.min(selected.len() as u32);
        let mut progress = |done: usize, of: usize| {
            ctx.check()?;
            ctx.progress(done, of, &format!("read {done} of {of} images"));
            Ok(())
        };
        let (sheet, pages) = preview::contact_sheet(
            p,
            &self.accel,
            &selected,
            view,
            columns,
            cell,
            self.jobs,
            &mut progress,
        )?;
        let mut v = json!({
            "columns": columns,
            "total_pages": total,
            "pages": pages,
        });
        if let Some(offset) = offset {
            v["offset"] = json!(offset);
            next_offset(&mut v, offset, selected.len(), total);
        }
        let unanalyzed = p.unanalyzed();
        if !unanalyzed.is_empty() {
            v["unanalyzed_images"] = json!(unanalyzed);
        }
        let size = (sheet.width(), sheet.height());
        let image = image_block(&OutputImage::Rgb(sheet), Dpi::square(72), png, &mut v)?;
        // The pictures are where the image returned has them.
        if let Some([w, h]) = v.get("image_size").and_then(size_of) {
            let (fx, fy) = (w / size.0 as f64, h / size.1 as f64);
            for page in v["pages"].as_array_mut().into_iter().flatten() {
                if let Some([x, y, w, h]) = page.get("picture").and_then(rect_of) {
                    page["picture"] = json!([x * fx, y * fy, w * fx, h * fy]);
                }
                if let Some(dpi) = page.get("dpi").and_then(Value::as_f64) {
                    page["dpi"] = json!(dpi * fx);
                }
            }
        }
        Ok(vec![text_block(v), image])
    }

    /// The pages that the arguments of a tool name, `pages` (analyzed if they are not) or, from
    /// `offset` on, `limit` of those analyzed.
    fn chosen_pages(&mut self, a: &Args, limit: usize, ctx: &Ctx) -> Result<Chosen> {
        let offset = a.get::<usize>("offset")?.unwrap_or(0);
        let ids: Option<Vec<PageId>> = a
            .get::<Vec<String>>("pages")?
            .map(|v| v.iter().map(|s| s.parse()).collect::<Result<_>>())
            .transpose()?;
        if let Some(ids) = &ids {
            ensure!(!ids.is_empty(), "pages is empty");
            let p = project(&self.project)?;
            for id in ids {
                p.image(id.image)?;
            }
            let todo: Vec<usize> = ids
                .iter()
                .map(|id| id.image)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .filter(|&i| p.images[i].analysis.is_none())
                .collect();
            let errors = self.analyze_images(&todo, ctx)?;
            if let Some(e) = errors.first() {
                bail!(
                    "cannot analyze image {} ({}): {}",
                    e.image,
                    e.file_name(),
                    e.error
                );
            }
        }
        let plans = project(&self.project)?.plan();
        let total = plans.len();
        let pages: Vec<PagePlan> = match &ids {
            Some(ids) => ids
                .iter()
                .map(|id| {
                    plans
                        .iter()
                        .find(|pl| pl.id == *id)
                        .cloned()
                        .with_context(|| format!("no page {id} (see list_pages)"))
                })
                .collect::<Result<_>>()?,
            None => plans.into_iter().skip(offset).take(limit).collect(),
        };
        ensure!(
            !pages.is_empty(),
            "no pages to show: {total} analyzed pages, offset {offset} (analyze first, or see \
             list_pages)"
        );
        Ok(Chosen {
            pages,
            offset: ids.is_none().then_some(offset),
            total,
        })
    }

    fn find_specks(&mut self, a: &Args, ctx: &Ctx) -> Result<Vec<Value>> {
        let wanted = specks::Wanted {
            min_mm: a.get::<f64>("min_size")?.unwrap_or(specks::DEFAULT_SIZE_MM),
            doubtful: a.get::<bool>("doubtful")?.unwrap_or(false),
            most: MAX_SPECKS,
        };
        ensure!(
            specks::SIZES_MM.contains(&wanted.min_mm),
            "min_size is {} to {} millimeters",
            specks::SIZES_MM.start(),
            specks::SIZES_MM.end()
        );
        let limit = a.get::<usize>("limit")?.unwrap_or(usize::MAX).max(1);
        let chosen = self.chosen_pages(a, limit, ctx)?;
        let p = project(&self.project)?;
        let started = Instant::now();
        let of = chosen.pages.len();
        // The pages looked at, until there are too many marks for an answer, or it takes long.
        let mut found: Vec<PageMarks> = Vec::new();
        let (mut in_color, mut errors) = (Vec::new(), Vec::new());
        let (mut done, mut marks, mut full) = (0, 0, false);
        for chunk in chosen.pages.chunks(self.jobs) {
            ctx.check()?;
            if full || (done > 0 && started.elapsed() >= LOOKING) {
                break;
            }
            let results = specks::find(p, &self.accel, chunk, wanted);
            for (plan, result) in chunk.iter().zip(results) {
                match result {
                    Ok(Some(page)) => {
                        full = !found.is_empty() && marks + page.marks.len() > MAX_SPECKS;
                        if full {
                            break;
                        }
                        marks += page.marks.len();
                        found.push(page);
                    }
                    Ok(None) => in_color.push(plan.id),
                    Err(e) => errors.push(json!({"page": plan.id, "error": format!("{e:#}")})),
                }
                done += 1;
            }
            ctx.progress(done, of, &format!("looked at {done} of {of} pages"));
        }

        let mut n = 0;
        let mut pages = Vec::new();
        for page in &found {
            if page.marks.is_empty() {
                continue;
            }
            let shown = ShownPage::new(p, page.page, &self.accel, &mut self.cache)?;
            let list: Vec<Value> = page
                .marks
                .iter()
                .map(|m| {
                    n += 1;
                    speck_value(n, &m.mark, page, &shown)
                })
                .collect::<Result<_>>()?;
            let mut v = json!({"page": page.page, "marks": list});
            if page.more > 0 {
                v["smaller_not_listed"] = json!(page.more);
            }
            pages.push(v);
        }
        let mut v = json!({
            "marks": marks,
            "pages": pages,
            "pages_looked_at": done,
        });
        let doubtful: usize = found.iter().map(|page| page.doubtful).sum();
        if doubtful > 0 {
            v["doubtful_not_listed"] = json!(doubtful);
        }
        if !in_color.is_empty() {
            v["not_black_and_white"] = json!(in_color);
        }
        if !errors.is_empty() {
            v["errors"] = json!(errors);
        }
        match chosen.offset {
            Some(offset) => next_offset(&mut v, offset, done, chosen.total),
            None if done < of => {
                let left: Vec<PageId> = chosen.pages[done..].iter().map(|pl| pl.id).collect();
                v["not_looked_at"] = json!(left);
            }
            None => {}
        }
        if marks == 0 {
            return Ok(text(v));
        }
        let sheet = OutputImage::Rgb(specks::sheet(&found));
        let image = image_block(&sheet, Dpi::square(72), true, &mut v)?;
        Ok(vec![text_block(v), image])
    }

    // ---- output -----------------------------------------------------------------------------

    fn process(&mut self, a: &Args, ctx: &Ctx) -> Result<Value> {
        let pages: Option<Vec<PageId>> = a
            .get::<Vec<String>>("pages")?
            .map(|v| v.iter().map(|s| s.parse()).collect::<Result<_>>())
            .transpose()?;
        let images: Option<Vec<usize>> = a.get("images")?;
        let only_changed = a.get::<bool>("only_changed")?.unwrap_or(false);
        let asked: Option<bool> = a.get("details")?;
        let p = project(&self.project)?;
        for &i in images.iter().flatten() {
            p.image(i)?;
        }
        for id in pages.iter().flatten() {
            p.image(id.image)?;
        }
        self.run("process", a, ctx, move |p, accel, jobs, work| {
            process_in_job(
                p,
                accel,
                jobs,
                &Process {
                    pages,
                    images,
                    only_changed,
                    details: asked,
                },
                work,
            )
        })
    }

    fn export_pdf(&mut self, a: &Args, ctx: &Ctx) -> Result<Value> {
        let path = check_path(&self.allow, Path::new(&a.req::<String>("path")?))?;
        let pages: Option<Vec<PageId>> = a
            .get::<Vec<String>>("pages")?
            .map(|v| v.iter().map(|s| s.parse()).collect::<Result<_>>())
            .transpose()?;
        let bilevel: Option<String> = a.get("bilevel_compression")?;
        let compression: Option<String> = a.get("image_compression")?;
        let quality: Option<u8> = a.get("jpeg_quality")?;
        let ocr: Option<bool> = a.get("ocr")?;
        let ocr_languages: Option<String> = a.get("ocr_languages")?;
        let min_confidence: Option<u8> = a.get("ocr_min_confidence")?;
        let skip_drawings: Option<bool> = a.get("ocr_skip_drawings")?;
        let asked: Option<bool> = a.get("details")?;
        let p = project_mut(&mut self.project)?;
        for id in pages.iter().flatten() {
            p.image(id.image)?;
        }
        let mut options = p.options.clone();
        if let Some(c) = bilevel {
            options.pdf.bilevel_compression = PdfBilevelCompression::parse(&c)
                .with_context(|| format!("unknown bilevel_compression {c:?}"))?;
        }
        if let Some(c) = compression {
            options.pdf.image_compression = PdfImageCompression::parse(&c)
                .with_context(|| format!("unknown image_compression {c:?}"))?;
        }
        if let Some(q) = quality {
            ensure!((1..=100).contains(&q), "jpeg_quality must be 1 to 100");
            options.pdf.jpeg_quality = q;
        }
        if let Some(o) = ocr {
            options.pdf.ocr = o;
        }
        if let Some(l) = ocr_languages {
            ensure!(!l.trim().is_empty(), "ocr_languages is empty");
            options.pdf.ocr_languages = l.trim().to_string();
        }
        if let Some(c) = min_confidence {
            options.pdf.ocr_min_confidence = c;
        }
        if let Some(s) = skip_drawings {
            options.pdf.ocr_skip_drawings = s;
        }
        for (name, option) in [
            ("title", &mut options.pdf.title),
            ("author", &mut options.pdf.author),
            ("language", &mut options.pdf.language),
        ] {
            if a.has(name) {
                let given = a.get::<String>(name)?.map(|v| v.trim().to_string());
                *option = given.filter(|v| !v.is_empty());
            }
        }
        options.pdf.check()?;
        if options != p.options {
            p.set_options(options);
            self.dirty = true;
        }
        self.run("export_pdf", a, ctx, move |p, _, jobs, work| {
            let started = Instant::now();
            let report =
                p.export_pdf(&path, pages.as_deref(), jobs, &mut |step, done, total| {
                    let message = match step {
                        PdfStep::Recognizing => format!("read the text of {done} of {total} pages"),
                        PdfStep::Writing => format!("put {done} of {total} pages in the PDF"),
                    };
                    work.progress(done, total, message);
                    !work.stopped()
                })?;
            let warnings: Vec<Value> = report
                .pages
                .iter()
                .filter_map(|r| {
                    let w = r.warning.as_ref()?;
                    Some(json!({"page": r.page, "warning": w}))
                })
                .collect();
            let skipped: Vec<Value> = report
                .skipped
                .iter()
                .map(|s| json!({"page": s.page, "file": file_name(&s.file), "reason": s.reason}))
                .collect();
            let pages: Vec<Value> = report
                .pages
                .iter()
                .map(|r| {
                    let mut v = json!({
                        "page": r.page,
                        "file": file_name(&r.file),
                        "encoding": r.encoding,
                        "size": [r.width, r.height],
                        "dpi": r.dpi,
                        "bytes": r.bytes,
                    });
                    if let Some(o) = &r.ocr {
                        v["words"] = json!(o.words);
                        if let Some(l) = &o.languages {
                            v["ocr_languages"] = json!(l);
                        }
                        for (key, n) in [
                            ("ocr_ignored_areas", o.ignored_areas),
                            ("ocr_rotation", o.rotation),
                            ("ocr_areas", o.areas),
                            ("ocr_drawings_left_out", o.drawings),
                            ("ocr_dropped_words", o.dropped_words),
                        ] {
                            if n > 0 {
                                v[key] = json!(n);
                            }
                        }
                        if let Some(e) = &o.error {
                            v["ocr_error"] = json!(e);
                        }
                    }
                    v
                })
                .collect();
            let mut out = json!({
                "pdf": report.path,
                "title": report.title,
                "author": report.author,
                "language": report.language,
                "page_count": pages.len(),
                "bytes": report.bytes,
                "seconds": started.elapsed().as_secs_f64(),
                "skipped": skipped,
                "warnings": warnings,
            });
            if asked.unwrap_or(pages.len() <= MAX_LISTED) {
                out["pages"] = json!(pages);
            } else {
                out["encodings"] = json!(count(report.pages.iter().map(|r| &r.encoding)));
                let unread: Vec<PageId> = report
                    .pages
                    .iter()
                    .filter(|r| r.ocr.as_ref().is_some_and(|o| o.error.is_some()))
                    .map(|r| r.page)
                    .collect();
                if !unread.is_empty() {
                    out["ocr_failed"] = json!(unread);
                }
            }
            if let Some(o) = &report.ocr {
                out["ocr"] = json!(o);
                let notes = ocr_notes(o, p.options.pdf.ocr_skip_drawings);
                if !notes.is_empty() {
                    out["note"] = json!(notes.join(". "));
                }
            }
            Ok(out)
        })
    }
}

/// What the caller of `export_pdf` may want to do about the text that was read, where the drawings
/// were left out or not.
fn ocr_notes(o: &OcrSummary, skips_drawings: bool) -> Vec<String> {
    let mut notes = Vec::new();
    if o.failed > 0 {
        notes.push("The pages with ocr_error have no text in the PDF".into());
    }
    if o.many_unsure() {
        let mut note = format!(
            "{} of the {} words are in lines that Tesseract read with a confidence under \
             {LIKELY_NOISE} %: mostly bits of drawings, screens and stains that are no words. \
             ocr_min_confidence {LIKELY_NOISE} leaves them out without reading the pages again",
            o.unsure_words, o.words
        );
        if !skips_drawings {
            note += "; ocr_skip_drawings true does not read the drawings it finds";
        }
        notes.push(note);
    }
    notes
}

/// The pages a call is about ([`Server::chosen_pages`]).
struct Chosen {
    pages: Vec<PagePlan>,
    /// Where they begin in those analyzed, when the call does not name them.
    offset: Option<usize>,
    /// How many are analyzed.
    total: usize,
}

/// The most marks in an answer of `find_specks`.
const MAX_SPECKS: usize = 100;
/// How long it looks at pages: the rest is for the next call.
const LOOKING: Duration = Duration::from_secs(30);
/// What a zone over a mark covers around it, millimeters: no other ink is that near.
const AROUND_SPECK_MM: f64 = 0.3;

/// The mark number `n` of `find_specks`, with the zone that erases it.
fn speck_value(n: usize, mark: &LoneMark, page: &PageMarks, shown: &ShownPage) -> Result<Value> {
    let (w, h) = (page.size.0 as f64, page.size.1 as f64);
    let r = &mark.rect;
    let (ex, ey) = (
        AROUND_SPECK_MM * page.px_per_mm.0,
        AROUND_SPECK_MM * page.px_per_mm.1,
    );
    let (x0, y0) = (
        (r.x as f64 - ex).max(0.0) / w,
        (r.y as f64 - ey).max(0.0) / h,
    );
    let (x1, y1) = (
        (r.right() as f64 + ex).min(w) / w,
        (r.bottom() as f64 + ey).min(h) / h,
    );
    let tenths = |[x, y]: [f64; 2]| [(x * 10.0).round() / 10.0, (y * 10.0).round() / 10.0];
    let [a, b, c, d] = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
    let (a, b) = (tenths(shown.to_page(a)?), tenths(shown.to_page(b)?));
    let (c, d) = (tenths(shown.to_page(c)?), tenths(shown.to_page(d)?));
    // A dewarped page bends it.
    let zone = if a[1] == b[1] && b[0] == c[0] && c[1] == d[1] && d[0] == a[0] {
        json!({"rect": [a[0], a[1], c[0] - a[0], c[1] - a[1]]})
    } else {
        json!({"polygon": [a, b, c, d]})
    };
    let round = |mm: f64| (mm * 10.0).round() / 10.0;
    let mut v = json!({"n": n, "size_mm": round(mark.size_mm), "zone": zone});
    if let Some(gap) = mark.gap_mm {
        v["gap_mm"] = json!(round(gap));
    }
    if let Some(doubt) = mark.doubt {
        v["may_be"] = json!(match doubt {
            Doubt::Text => "punctuation",
            Doubt::Character => "character",
            Doubt::Line => "dash",
            Doubt::Row => "row",
        });
    }
    Ok(v)
}

// ---- work -----------------------------------------------------------------------------------

/// How [`analyze_in_job`] analyzes, and how many steps the whole work has.
struct Analyze {
    force: bool,
    from: Option<PipelineStage>,
    total: usize,
}

/// Analyzes the images `todo` of `p`, `jobs` at a time, until `work` is told to stop; returns
/// how many were tried and the errors.
fn analyze_in_job(
    p: &mut Project,
    accel: &Accelerator,
    jobs: usize,
    todo: &[usize],
    how: Analyze,
    work: &Work,
) -> (usize, Vec<BatchError>) {
    let mut errors = Vec::new();
    let mut done = 0;
    for chunk in todo.chunks(jobs) {
        if work.stopped() {
            break;
        }
        let failed = match how.from {
            Some(s) => p.analyze_from(accel, Some(chunk), s, jobs),
            None => p.analyze(accel, Some(chunk), how.force, jobs),
        };
        let analyzed = chunk
            .iter()
            .filter(|&&i| !failed.iter().any(|e| e.image == i))
            .filter_map(|&i| Some((i, p.images[i].analysis.clone()?)))
            .collect();
        work.send(Event::Analyzed(analyzed));
        errors.extend(failed);
        done += chunk.len();
        work.progress(
            done,
            how.total,
            format!("analyzed {done} of {} images", todo.len()),
        );
    }
    (done, errors)
}

/// What `process` writes and answers.
struct Process {
    pages: Option<Vec<PageId>>,
    images: Option<Vec<usize>>,
    only_changed: bool,
    /// Every page in the result, or a summary; by their number when `None`.
    details: Option<bool>,
}

fn process_in_job(
    mut p: Project,
    accel: &Accelerator,
    jobs: usize,
    what: &Process,
    work: &Work,
) -> Result<Value> {
    let Process { pages, images, .. } = what;
    let wanted = |id: PageId| {
        pages.as_ref().is_none_or(|ps| ps.contains(&id))
            && images.as_ref().is_none_or(|is| is.contains(&id.image))
    };
    let started = Instant::now();

    // Every image is analyzed: with matched layouts the page sizes depend on all of them.
    let todo = p.unanalyzed();
    let to_render = (0..p.images.len())
        .filter(|&i| {
            images.as_ref().is_none_or(|is| is.contains(&i))
                && pages
                    .as_ref()
                    .is_none_or(|ps| ps.iter().any(|id| id.image == i))
        })
        .count();
    let how = Analyze {
        force: false,
        from: None,
        total: todo.len() + to_render,
    };
    let (mut done, mut errors) = analyze_in_job(&mut p, accel, jobs, &todo, how, work);
    let analyzed_all = done == todo.len();

    let plans: Vec<PagePlan> = p.plan().into_iter().filter(|pl| wanted(pl.id)).collect();
    if let Some(list) = pages {
        let missing: Vec<String> = list
            .iter()
            .filter(|id| !plans.iter().any(|pl| pl.id == **id))
            .map(|id| id.to_string())
            .collect();
        if !missing.is_empty() && errors.is_empty() && analyzed_all {
            bail!("no such page(s): {} (see list_pages)", missing.join(", "));
        }
    }
    let files = p.output_files();
    let (plans, up_to_date): (Vec<PagePlan>, Vec<PagePlan>) = plans
        .into_iter()
        .partition(|plan| !what.only_changed || files.status(plan).changed());
    let to_write = plans.len();
    let mut by_image: BTreeMap<usize, Vec<PagePlan>> = BTreeMap::new();
    for plan in plans {
        by_image.entry(plan.id.image).or_default().push(plan);
    }
    let groups: Vec<Vec<PagePlan>> = by_image.into_values().collect();
    let total = done + groups.len();
    let mut outputs: Vec<OutputRecord> = Vec::new();
    let mut written = 0;
    for chunk in groups.chunks(jobs) {
        // Pages laid out before all the images are analyzed could have another size.
        if work.stopped() || !analyzed_all {
            break;
        }
        let report = p.render_pages(accel, &chunk.concat(), jobs);
        work.send(Event::Written(report.outputs.clone()));
        outputs.extend(report.outputs);
        errors.extend(report.errors);
        written += chunk.len();
        done += chunk.len();
        work.progress(
            done,
            total,
            format!("wrote the pages of {written} of {} images", groups.len()),
        );
    }
    let up_to_date: Vec<PageId> = up_to_date.iter().map(|pl| pl.id).collect();
    let mut v = json!({
        "written": outputs.len(),
        "up_to_date": up_to_date,
        "output_dir": p.output_dir,
        "seconds": started.elapsed().as_secs_f64(),
        "errors": errors,
        "accel": accel.stats(),
    });
    if !analyzed_all || written < groups.len() {
        v["stopped"] = json!(true);
        v["note"] = json!("process with only_changed true writes the pages that are left");
        if analyzed_all {
            v["not_written"] = json!(to_write.saturating_sub(outputs.len()));
        }
    }
    if what.details.unwrap_or(outputs.len() <= MAX_LISTED) {
        v["warnings"] = outputs
            .iter()
            .filter(|o| !o.warnings.is_empty())
            .map(|o| json!({"page": o.page, "warnings": o.warnings}))
            .collect();
        v["outputs"] = outputs.iter().map(output_value).collect();
    } else {
        // The same warnings, short.
        let ink: Map<String, Value> = outputs
            .iter()
            .filter(|o| !o.warnings.is_empty())
            .map(|o| (o.page.to_string(), mm_by_side(o.ink_outside.sides())))
            .collect();
        v["warnings"] = json!({
            "pages": ink.len(),
            "ink_outside_the_content_box_mm": ink,
        });
        v["kinds"] = json!(count(outputs.iter().map(|o| o.kind)));
    }
    Ok(v)
}

/// A page in the result of `process`.
fn output_value(o: &OutputRecord) -> Value {
    let mut v = json!({
        "page": o.page,
        "file": file_name(&o.output),
        "kind": o.kind,
        "size": [o.width, o.height],
        "millis": o.millis,
    });
    if let Some(colors) = o.colors {
        v["colors"] = json!(colors);
    }
    if !o.warnings.is_empty() {
        v["warnings"] = json!(o.warnings);
    }
    v
}

fn mm_by_side(sides: Vec<(&'static str, f64)>) -> Value {
    sides
        .into_iter()
        .map(|(side, mm)| (side.to_string(), json!((mm * 10.0).round() / 10.0)))
        .collect::<Map<_, _>>()
        .into()
}

// ---- summaries ------------------------------------------------------------------------------

/// How many times each value comes.
fn count<T: serde::Serialize>(values: impl Iterator<Item = T>) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for v in values {
        let v = json!(v);
        let key = v.as_str().map_or_else(|| v.to_string(), str::to_string);
        *out.entry(key).or_default() += 1;
    }
    out
}

/// Whether a result shows each of `n` pages (or images): as the call says, or when they are few.
fn details(a: &Args, n: usize) -> Result<bool> {
    Ok(a.get::<bool>("details")?.unwrap_or(n <= MAX_LISTED))
}

/// Where the next part of a list begins, when this one is not the last.
fn next_offset(v: &mut Value, offset: usize, limit: usize, total: usize) {
    let next = offset.saturating_add(limit);
    if next < total {
        v["next_offset"] = json!(next);
    }
}

/// A page turned by at least this angle (degrees) is worth a look in the summary of an analysis.
const LARGE_ROTATION: f64 = 2.0;

/// What the analysis found in the images `targets`, all together: how many of each kind, and
/// the pages worth a look.
fn analysis_summary(p: &Project, targets: &[usize]) -> Value {
    let images: Vec<(usize, &ImageAnalysis)> = targets
        .iter()
        .filter_map(|&i| Some((i, p.images[i].analysis.as_ref()?)))
        .collect();
    let pages: Vec<(PageId, &PageAnalysis)> = images
        .iter()
        .flat_map(|(i, a)| {
            a.pages.iter().map(|pa| {
                let id = PageId {
                    image: *i,
                    sub: pa.sub,
                };
                (id, pa)
            })
        })
        .collect();
    let blank: Vec<PageId> = pages
        .iter()
        .filter(|(_, pa)| pa.content_box.is_none())
        .map(|(id, _)| *id)
        .collect();
    let rotated: Map<String, Value> = pages
        .iter()
        .filter(|(_, pa)| pa.rotation.abs() >= LARGE_ROTATION)
        .map(|(id, pa)| (id.to_string(), json!((pa.rotation * 100.0).round() / 100.0)))
        .collect();
    let split = |a: &ImageAnalysis| json!(a.split)["type"].clone();
    let splits = count(images.iter().map(|(_, a)| split(a)));
    // The images split otherwise than most of the book.
    let most = splits.iter().max_by_key(|(_, n)| **n).map(|(k, _)| k);
    let others: Vec<usize> = images
        .iter()
        .filter(|(_, a)| split(a).as_str() != most.map(String::as_str))
        .map(|(i, _)| *i)
        .collect();
    let mut v = json!({
        "images": images.len(),
        "pages": pages.len(),
        "sizes": count(images.iter().map(|(_, a)| format!("{}x{}", a.width, a.height))).len(),
        "dpi": count(images.iter().map(|(_, a)| dpi_value(a.dpi))),
        "dpi_sources": count(images.iter().map(|(_, a)| a.dpi_source)),
        "color_images": images.iter().filter(|(_, a)| a.color).count(),
        "orientations": count(images.iter().map(|(_, a)| a.orientation)),
        "splits": splits,
        "blank_pages": blank,
        "rotated_by_2_degrees_or_more": rotated,
    });
    // On a mixed book this says nothing.
    if others.len() <= images.len() / 4 {
        v["images_split_unlike_most"] = json!(others);
    }
    let framed = pages
        .iter()
        .filter(|(_, pa)| pa.frame_box.is_some())
        .count();
    if framed > 0 {
        v["boxes_by_a_printed_frame"] = json!(framed);
    }
    v
}

/// The pages of the images `targets` whose letters need another threshold than Otsu's not to
/// break: how many get each adjustment ([`PageAnalysis::light_print`]).
fn light_prints(p: &Project, targets: &[usize]) -> Option<Value> {
    let mut pages: BTreeMap<i32, usize> = BTreeMap::new();
    for analysis in targets
        .iter()
        .filter_map(|&i| p.images[i].analysis.as_ref())
    {
        for adjustment in analysis.pages.iter().filter_map(|pa| pa.light_print) {
            if adjustment != 0 {
                *pages.entry(adjustment).or_default() += 1;
            }
        }
    }
    if pages.is_empty() {
        return None;
    }
    let mut v = json!({
        "pages": pages.values().sum::<usize>(),
        "pages_by_adjustment": pages,
    });
    if !p.options.output.threshold.auto {
        v["note"] = json!(
            "the letters of these pages would break at the usual threshold: set_options \
             output.threshold.auto true gives each page its adjustment (light_print)"
        );
    }
    Some(v)
}

/// The pages of `list_pages` with `brief`: many fit in one answer.
const BRIEF_LIMIT: usize = 500;
/// What each page is in a brief list.
const PAGE_LINE: &[&str] = &[
    "page",
    "rotation",
    "content_box (null: blank)",
    "output_status",
    "own settings",
];

/// A page in a brief `list_pages`, as [`PAGE_LINE`] says.
fn page_line(p: &Project, files: &OutputFiles, plan: &PagePlan) -> Value {
    let pa = p.page_analysis(plan.id).ok();
    let content = pa
        .and_then(|x| x.content_box)
        .filter(|_| plan.has_content)
        .map(|r| rect4(r).map(|v| v.round() as i64));
    let own: Vec<String> = json!(p.page_overrides(plan.id))
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    json!([
        plan.id,
        pa.map(|x| (x.rotation * 100.0).round() / 100.0),
        content,
        files.status(plan),
        own,
    ])
}

/// Tesseract, for `server_info`: the program, its version and languages, or why there is none.
fn ocr_info() -> Value {
    match ocr::Tesseract::find() {
        Ok(t) => {
            let languages = t.languages().unwrap_or_default();
            json!({
                "tesseract": t.program,
                "version": t.version,
                "languages": languages.iter().filter(|l| *l != "osd").collect::<Vec<_>>(),
            })
        }
        Err(e) => json!({
            "unavailable": format!("{e:#}"),
            "install": ocr::tesseract::INSTALL_URL,
        }),
    }
}

/// [`page_settings`] for the page `id` of `p`, in which a new content box has to be; zones placed
/// on its preview are on that of `p`, which has none of the new settings yet.
fn settings_of_page(
    a: &Args,
    p: &Project,
    id: PageId,
    current: PageOverrides,
    accel: &Accelerator,
    cache: &mut SourceCache,
) -> Result<PageOverrides> {
    p.page_analysis(id)?;
    let mut shown: Option<ShownPage> = None;
    let mut area: Option<RectF> = None;
    let o = page_settings(a, current, &mut |seen, corner| {
        if seen == SeenIn::Sheet {
            let r = match area {
                Some(r) => r,
                None => preview::overlay_area(p.page_analysis(id)?, &p.plan_for(id)?),
            };
            area = Some(r);
            let [x, y] = corner;
            return Ok([r.x + x * r.w, r.y + y * r.h]);
        }
        let page = match shown.take() {
            Some(page) => page,
            None => ShownPage::new(p, id, accel, cache)?,
        };
        shown.insert(page).to_page(corner)
    })?;
    // The pixels of the page turn with it.
    ensure!(
        (shown.is_none() && area.is_none()) || o.rotation == p.page_overrides(id).rotation,
        "zones with coordinates preview or sheet are on the page as it is now, which a new \
         rotation turns: set the rotation first, then the zones from a new preview"
    );
    if a.has("content_box") {
        p.check_content_box(id, &o)?;
    }
    Ok(o)
}

/// A page as `preview_page` shows it and `process` writes it: where what is seen there is in
/// the pixels of the deskewed page, which its zones are kept in. The dewarping takes them along.
struct ShownPage {
    /// The output, pixels.
    size: (u32, u32),
    /// Output pixels of the page without its dewarping -> original image pixels.
    to_original: Affine2,
    dewarping: Option<Dewarping>,
    /// Original image pixels -> pixels of the deskewed page.
    to_page: Affine2,
}

impl ShownPage {
    /// The page `id` of `p` with its settings; its image is loaded only if it is dewarped.
    fn new(p: &Project, id: PageId, accel: &Accelerator, cache: &mut SourceCache) -> Result<Self> {
        let job = p.render_job(&p.plan_for(id)?, None)?;
        // As the page is rendered: a blank one has no dewarping.
        let content = job
            .content
            .map(|r| r.intersect(&Rect::of_size(job.size.0, job.size.1)))
            .filter(|r| !r.is_empty());
        let dewarping = match job.dewarp.as_ref().zip(content) {
            Some((d, content)) => {
                let src = cache.get(&p.images[id.image].input())?;
                p.analysis(id.image)?.check_source(&src)?;
                Dewarping::find(accel, &src, d, &job.orig_to_out, job.size, job.dpi, content)
            }
            None => None,
        };
        Ok(Self {
            size: job.size,
            to_original: job.orig_to_out.inverse().context("the page has no size")?,
            dewarping,
            to_page: p.page_transform(id)?.0,
        })
    }

    /// The point of the deskewed page (pixels) seen at `x`, `y`, fractions of the page shown.
    fn to_page(&self, [x, y]: [f64; 2]) -> Result<[f64; 2]> {
        let seen = PointF::new(x * self.size.0 as f64, y * self.size.1 as f64);
        let original = match &self.dewarping {
            Some(d) => d
                .output_to_original(seen)
                .with_context(|| format!("the dewarping of the page fails at [{x}, {y}]"))?,
            None => self.to_original.map(seen),
        };
        let q = self.to_page.map(original);
        Ok([q.x, q.y])
    }
}

/// Takes a corner of a zone on the page as `preview_page` shows it (fractions of its size) to
/// the pixels of the deskewed page: [`ShownPage::to_page`].
type FromPreview<'a> = &'a mut dyn FnMut(SeenIn, [f64; 2]) -> Result<[f64; 2]>;

/// The picture whose fractions the coordinates of a zone are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SeenIn {
    /// The page of `preview_page`.
    Preview,
    /// The picture of the page in the boxes view of `preview_sheet`.
    Sheet,
}

/// The overrides of a page after the arguments of `set_page` are applied to `current`.
fn page_settings(
    a: &Args,
    current: PageOverrides,
    from_preview: FromPreview,
) -> Result<PageOverrides> {
    let mut o = if a.get::<bool>("reset")?.unwrap_or(false) {
        PageOverrides::default()
    } else {
        current
    };
    if a.has("rotation") {
        o.rotation = a.get("rotation")?;
        if let Some(r) = o.rotation {
            ensure!(
                r.is_finite() && r.abs() <= 45.0,
                "rotation must be within -45..45 degrees"
            );
        }
    }
    // The content: a box, the whole page or none; giving one of them removes the others.
    let blank = a.get::<bool>("blank")?;
    let full_page = a.get::<bool>("full_page")?;
    let given = [
        a.raw("content_box").is_some(),
        full_page == Some(true),
        blank == Some(true),
    ];
    ensure!(
        given.iter().filter(|&&g| g).count() <= 1,
        "give one of content_box, full_page=true and blank=true: a page has one content"
    );
    if a.has("content_box") {
        o.content_box = a.get("content_box")?;
        if o.content_box.is_some() {
            // Its size is checked with the other settings, below.
            o.blank = false;
            o.full_page = false;
        }
    }
    if a.has("full_page") {
        o.full_page = full_page.unwrap_or(false);
        if o.full_page {
            o.blank = false;
            o.content_box = None;
        }
    }
    if a.has("blank") {
        o.blank = blank.unwrap_or(false);
        if o.blank {
            o.content_box = None;
            o.full_page = false;
        }
    }
    if a.has("margins") {
        o.margins = a.get("margins")?;
    }
    if a.has("match_layout") {
        o.match_layout = a.get("match_layout")?;
    }
    if a.has("color_mode") {
        o.color_mode = a.get("color_mode")?;
    }
    if a.has("dewarping") {
        o.dewarping = a.get("dewarping")?;
    }
    if a.has("normalize_illumination") {
        o.normalize_illumination = a.get("normalize_illumination")?;
    }
    if a.has("threshold_adjustment") {
        o.threshold_adjustment = a.get("threshold_adjustment")?;
    }
    if a.has("despeckle") {
        o.despeckle = a.get("despeckle")?;
    }
    if a.has("bw_zones") {
        let zones: Option<Vec<Value>> = a.get("bw_zones")?;
        o.bw_zones = zones
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(n, z)| bw_zone(z, from_preview).with_context(|| format!("bw_zones[{n}]")))
            .collect::<Result<_>>()?;
    }
    if a.has("add_bw_zones") {
        let zones: Vec<Value> = a.get("add_bw_zones")?.unwrap_or_default();
        for (n, z) in zones.iter().enumerate() {
            o.bw_zones
                .push(bw_zone(z, from_preview).with_context(|| format!("add_bw_zones[{n}]"))?);
        }
    }
    if a.has("fill_zones") {
        let zones: Option<Vec<Value>> = a.get("fill_zones")?;
        o.fill_zones = zones
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(n, z)| fill_zone(z, from_preview).with_context(|| format!("fill_zones[{n}]")))
            .collect::<Result<_>>()?;
    }
    if a.has("add_fill_zones") {
        let zones: Vec<Value> = a.get("add_fill_zones")?.unwrap_or_default();
        for (n, z) in zones.iter().enumerate() {
            o.fill_zones
                .push(fill_zone(z, from_preview).with_context(|| format!("add_fill_zones[{n}]"))?);
        }
    }
    if a.has("picture_zones") {
        let zones: Option<Vec<Value>> = a.get("picture_zones")?;
        o.picture_zones = zones
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(n, z)| {
                picture_zone(z, from_preview).with_context(|| format!("picture_zones[{n}]"))
            })
            .collect::<Result<_>>()?;
    }
    if a.has("picture_shape") {
        o.picture_shape = a.get("picture_shape")?;
    }
    if a.has("dewarp_curves") {
        let curves: Option<DewarpCurves> = a.get("dewarp_curves")?;
        if let Some(c) = &curves {
            ensure!(
                c.top.len() >= 2 && c.bottom.len() >= 2,
                "dewarp_curves: top and bottom need two points or more each"
            );
            ensure!(
                c.model().is_some(),
                "dewarp_curves: the curves cross or make no page"
            );
        }
        o.dewarp_curves = curves;
    }
    if a.has("add_picture_zones") {
        let zones: Vec<Value> = a.get("add_picture_zones")?.unwrap_or_default();
        for (n, z) in zones.iter().enumerate() {
            o.picture_zones.push(
                picture_zone(z, from_preview).with_context(|| format!("add_picture_zones[{n}]"))?,
            );
        }
    }
    if a.has("ocr_languages") {
        // Kept as Tesseract takes them; whether it has them is checked when the text is read.
        o.ocr_languages = a
            .get::<String>("ocr_languages")?
            .map(|l| split_languages(&l).join("+"));
    }
    if a.has("ocr_ignore_zones") {
        let zones: Option<Vec<Value>> = a.get("ocr_ignore_zones")?;
        o.ocr_ignore_zones = zones
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(n, z)| {
                ocr_ignore_zone(z, from_preview).with_context(|| format!("ocr_ignore_zones[{n}]"))
            })
            .collect::<Result<_>>()?;
    }
    if a.has("add_ocr_ignore_zones") {
        let zones: Vec<Value> = a.get("add_ocr_ignore_zones")?.unwrap_or_default();
        for (n, z) in zones.iter().enumerate() {
            o.ocr_ignore_zones.push(
                ocr_ignore_zone(z, from_preview)
                    .with_context(|| format!("add_ocr_ignore_zones[{n}]"))?,
            );
        }
    }
    if a.has("ocr_rotation") {
        o.ocr_rotation = a.raw("ocr_rotation").map(ocr_rotation).transpose()?;
    }
    if a.has("ocr_zones") {
        let zones: Option<Vec<Value>> = a.get("ocr_zones")?;
        o.ocr_zones = zones
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(n, z)| ocr_zone(z, from_preview).with_context(|| format!("ocr_zones[{n}]")))
            .collect::<Result<_>>()?;
    }
    if a.has("add_ocr_zones") {
        let zones: Vec<Value> = a.get("add_ocr_zones")?.unwrap_or_default();
        for (n, z) in zones.iter().enumerate() {
            o.ocr_zones
                .push(ocr_zone(z, from_preview).with_context(|| format!("add_ocr_zones[{n}]"))?);
        }
    }
    if a.has("ocr_skip_drawings") {
        o.ocr_skip_drawings = a.get("ocr_skip_drawings")?;
    }
    o.check()?;
    Ok(o)
}

/// An area of `set_page` whose black and white has a threshold, a despeckling or both of its own:
/// a rect or a polygon.
fn bw_zone(v: &Value, from_preview: FromPreview) -> Result<BwZone> {
    let given = |key: &str| v.get(key).filter(|v| !v.is_null()).cloned();
    let zone = BwZone {
        polygon: zone_polygon(v, from_preview)?,
        threshold_adjustment: given("threshold_adjustment")
            .map(serde_json::from_value)
            .transpose()
            .context("threshold_adjustment is a whole number")?,
        despeckle: given("despeckle")
            .map(serde_json::from_value)
            .transpose()
            .context("despeckle is off, cautious, normal or aggressive")?,
    };
    ensure!(
        zone.threshold_adjustment.is_some() || zone.despeckle.is_some(),
        "a zone of bw_zones has a threshold_adjustment, a despeckle or both"
    );
    Ok(zone)
}

/// An area of `set_page` that OCR does not read: a rect or a polygon.
fn ocr_ignore_zone(v: &Value, from_preview: FromPreview) -> Result<OcrIgnoreZone> {
    Ok(OcrIgnoreZone {
        polygon: zone_polygon(v, from_preview)?,
    })
}

/// An area of `set_page` whose text OCR reads apart: a rect or a polygon, with the turn that makes
/// its text upright.
fn ocr_zone(v: &Value, from_preview: FromPreview) -> Result<OcrZone> {
    Ok(OcrZone {
        polygon: zone_polygon(v, from_preview)?,
        rotation: match v.get("rotation").filter(|r| !r.is_null()) {
            Some(r) => ocr_rotation(r)?,
            None => Orientation::None,
        },
    })
}

/// A turn of text, by its name or in degrees clockwise.
fn ocr_rotation(v: &Value) -> Result<Orientation> {
    let name = v.as_str().map_or_else(|| v.to_string(), String::from);
    Orientation::parse(&name).with_context(|| {
        format!("{v} is no turn of text: none, right, upside_down or left, or 90, 180 or 270")
    })
}

/// The corners of a zone of `set_page`, in pixels of the deskewed page: `{"rect": [x, y, w, h]}`
/// or `{"polygon": [[x, y], ...]}`, in those pixels or, with `"coordinates": "preview"` or
/// `"sheet"`, in fractions of the page as `preview_page` shows it, or of its picture in
/// `preview_sheet`.
fn zone_polygon(v: &Value, from_preview: FromPreview) -> Result<Vec<[f64; 2]>> {
    let seen = match v.get("coordinates") {
        None | Some(Value::Null) => None,
        Some(c) => match c.as_str() {
            Some("page") => None,
            Some("preview") => Some(SeenIn::Preview),
            Some("sheet") => Some(SeenIn::Sheet),
            _ => bail!("coordinates is page, preview or sheet, not {c}"),
        },
    };
    let check_fractions = |values: &[f64]| {
        ensure!(
            seen.is_none() || values.iter().all(|v| (0.0..=1.0).contains(v)),
            "with coordinates preview or sheet, a zone is in fractions of the page (0..1)"
        );
        Ok(())
    };
    let polygon = match (v.get("rect"), v.get("polygon")) {
        (Some(r), None) => {
            let mut r: [f64; 4] =
                serde_json::from_value(r.clone()).context("rect is [x, y, width, height]")?;
            check_fractions(&r)?;
            if seen.is_some() {
                // Cut at the edges of the page, like the region of a preview.
                r[2] = r[2].min(1.0 - r[0]);
                r[3] = r[3].min(1.0 - r[1]);
            }
            ensure!(
                r.iter().all(|v| v.is_finite()) && r[2] > 0.0 && r[3] > 0.0,
                "rect is [x, y, width, height] with a positive width and height"
            );
            FillZone::rect(r, FillZone::WHITE).polygon
        }
        (None, Some(p)) => {
            let p: Vec<[f64; 2]> =
                serde_json::from_value(p.clone()).context("polygon is a list of [x, y] corners")?;
            check_fractions(p.as_flattened())?;
            p
        }
        _ => bail!("a zone has either rect or polygon"),
    };
    ensure!(
        polygon.len() >= 3 && polygon.iter().flatten().all(|v| v.is_finite()),
        "a polygon has at least three corners"
    );
    if let Some(seen) = seen {
        return polygon.into_iter().map(|p| from_preview(seen, p)).collect();
    }
    Ok(polygon)
}

/// A picture zone of `set_page`: a rect or a polygon, with an optional kind, "picture" (the
/// default) or "text".
fn picture_zone(v: &Value, from_preview: FromPreview) -> Result<PictureZone> {
    let kind = match v.get("kind") {
        None | Some(Value::Null) => PictureZoneKind::Picture,
        Some(k) => serde_json::from_value(k.clone()).context("kind is picture or text")?,
    };
    Ok(PictureZone {
        polygon: zone_polygon(v, from_preview)?,
        kind,
    })
}

/// A fill zone of `set_page`: `{"rect": [x, y, w, h]}` or `{"polygon": [[x, y], ...]}`, with an
/// optional color: "white", "black", "#rrggbb" or [r, g, b].
fn fill_zone(v: &Value, from_preview: FromPreview) -> Result<FillZone> {
    let color = match v.get("color") {
        None | Some(Value::Null) => FillZone::WHITE,
        Some(c) => parse_color(c)?,
    };
    Ok(FillZone {
        polygon: zone_polygon(v, from_preview)?,
        color,
    })
}

fn parse_color(c: &Value) -> Result<[u8; 3]> {
    if let Some(s) = c.as_str() {
        let s = s.trim().to_ascii_lowercase();
        return match s.as_str() {
            "white" => Ok([255; 3]),
            "black" => Ok([0; 3]),
            _ => {
                let hex = s.strip_prefix('#').unwrap_or(&s);
                ensure!(
                    hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()),
                    "color is white, black, #rrggbb or [r, g, b]"
                );
                let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(0);
                Ok([byte(0), byte(2), byte(4)])
            }
        };
    }
    serde_json::from_value(c.clone()).context("color is white, black, #rrggbb or [r, g, b]")
}

/// A page in `list_pages` and `set_pages`.
fn page_entry(p: &Project, files: &OutputFiles, plan: &PagePlan, odd: &[AspectOutlier]) -> Value {
    let pa = p.page_analysis(plan.id).ok();
    let mut v = json!({
        "page": plan.id,
        "file": p.images[plan.id.image].file_name(),
        "rotation": pa.map(|x| x.rotation),
        "content_box": pa.and_then(|x| x.content_box).map(rect4),
        "blank": !plan.has_content,
        "size_mm": plan.size_mm,
        "output_size": plan.output_size,
        "output": file_name(&files.path(plan.id)),
        "output_status": files.status(plan),
    });
    let o = p.page_overrides(plan.id);
    if o != PageOverrides::default() {
        v["overrides"] = json!(o);
    }
    let warnings: Vec<String> = odd
        .iter()
        .filter(|w| w.image == plan.id.image)
        .map(|w| w.message())
        .collect();
    if !warnings.is_empty() {
        v["warnings"] = json!(warnings);
    }
    v
}

/// The skew of a page, with whether it was applied.
fn skew_value(pa: &PageAnalysis) -> Value {
    match pa.skew {
        Some(s) => {
            let mut v = json!(s);
            v["applied"] = json!(pa.skew_applied());
            v
        }
        None => Value::Null,
    }
}

/// The analysis of a page, as in `get_page`.
fn analysis_value(pa: &PageAnalysis) -> Value {
    let mut v = json!(pa);
    v["skew"] = skew_value(pa);
    v
}

/// An image in `get_project`.
fn image_entry(p: &Project, i: usize) -> Value {
    let img = &p.images[i];
    let mut v = json!({"image": i, "path": img.path, "analyzed": img.analysis.is_some()});
    if let Some(n) = img.page {
        v["page"] = json!(n);
    }
    if let Some(label) = &img.label {
        v["label"] = json!(label);
    }
    if let Some(a) = &img.analysis {
        v["split"] = json!(a.split)["type"].clone();
        v["pages"] = json!(
            a.pages
                .iter()
                .map(|pa| PageId {
                    image: i,
                    sub: pa.sub
                }
                .to_string())
                .collect::<Vec<_>>()
        );
    }
    if img.overrides != ImageOverrides::default() {
        v["overrides"] = json!(img.overrides);
    }
    if !img.pages.is_empty() {
        let pages: BTreeMap<String, &PageOverrides> = img
            .pages
            .iter()
            .map(|(sub, o)| {
                (
                    PageId {
                        image: i,
                        sub: *sub,
                    }
                    .to_string(),
                    o,
                )
            })
            .collect();
        v["page_overrides"] = json!(pages);
    }
    v
}

/// An image and the analysis of its pages.
fn image_brief(p: &Project, i: usize) -> Value {
    let img = &p.images[i];
    let file = img.file_name();
    let Some(a) = &img.analysis else {
        return json!({"image": i, "file": file, "analyzed": false});
    };
    let mut v = json!({
        "image": i,
        "file": file,
        "size": [a.width, a.height],
        "dpi": dpi_value(a.dpi),
        "dpi_source": a.dpi_source,
        "color": a.color,
        "orientation": a.orientation,
        "orientation_source": a.orientation_source,
        "split": a.split,
        "split_detected": a.split_detected,
        "pages": a.pages.iter().map(|pa| page_brief(i, pa)).collect::<Vec<_>>(),
    });
    if a.maybe_upside_down {
        v["maybe_upside_down"] = json!(true);
    }
    v
}

fn page_brief(i: usize, pa: &PageAnalysis) -> Value {
    let mut v = json!({
        "page": PageId { image: i, sub: pa.sub },
        "rotation": pa.rotation,
        "skew": skew_value(pa),
        "content_box": pa.content_box.map(rect4),
        "content_detected": pa.content_detected,
        "paper_box": pa.paper_box.map(rect4),
    });
    if let Some(frame) = pa.frame_box {
        v["frame_box"] = json!(rect4(frame));
    }
    if let Some(adjustment) = pa.light_print {
        v["light_print"] = json!(adjustment);
    }
    v
}

fn rect_of(v: &Value) -> Option<[f64; 4]> {
    serde_json::from_value(v.clone()).ok()
}

fn size_of(v: &Value) -> Option<[f64; 2]> {
    serde_json::from_value(v.clone()).ok()
}

fn rect4(r: RectF) -> [f64; 4] {
    [r.x, r.y, r.w, r.h]
}

fn dpi_value(d: Dpi) -> Value {
    if d.x == d.y { json!(d.x) } else { json!(d) }
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

fn check_split(s: &SplitLayout) -> Result<()> {
    s.check().map_err(|e| anyhow!(e))
}

// ---- results --------------------------------------------------------------------------------

fn text(v: Value) -> Vec<Value> {
    vec![text_block(v)]
}

/// A text content block with `v` as compact JSON, numbers rounded to 3 decimals.
fn text_block(mut v: Value) -> Value {
    round_floats(&mut v);
    json!({"type": "text", "text": v.to_string()})
}

fn round_floats(v: &mut Value) {
    match v {
        Value::Number(n) if n.is_f64() => {
            if let Some(r) = n
                .as_f64()
                .and_then(|f| serde_json::Number::from_f64((f * 1000.0).round() / 1000.0))
            {
                *n = r;
            }
        }
        Value::Array(a) => a.iter_mut().for_each(round_floats),
        Value::Object(o) => o.values_mut().for_each(round_floats),
        _ => {}
    }
}

/// The largest image in a result, bytes: clients refuse results from some MiB on (4 in Claude's),
/// and in base64 an image takes a third more.
const MAX_IMAGE: usize = 2_500_000;

/// An image content block. One that would be too large for the clients is made a JPEG, then a
/// coarser one, then smaller, which `info` tells.
fn image_block(img: &OutputImage, dpi: Dpi, png: bool, info: &mut Value) -> Result<Value> {
    let (bytes, mime, size) = encode_within(img, dpi, png, MAX_IMAGE)?;
    if size != img.size() {
        info["image_size"] = json!(size);
        info["image_note"] = json!(format!(
            "the image was reduced from {}x{} pixels, too large for one answer: ask for fewer \
             pages, a smaller size or a region to see more of it",
            img.size().0,
            img.size().1
        ));
    }
    Ok(json!({
        "type": "image",
        "data": base64::engine::general_purpose::STANDARD.encode(bytes),
        "mimeType": mime,
    }))
}

/// `img` encoded in at most `limit` bytes, its MIME type and its size in pixels.
fn encode_within(
    img: &OutputImage,
    dpi: Dpi,
    png: bool,
    limit: usize,
) -> Result<(Vec<u8>, &'static str, (u32, u32))> {
    const JPEG: &str = "image/jpeg";
    if png {
        let bytes = io::encode_png(img, dpi)?;
        if bytes.len() <= limit {
            return Ok((bytes, "image/png", img.size()));
        }
    }
    let mut bytes = Vec::new();
    for quality in [88, 75] {
        bytes = io::encode_jpeg(img, quality)?;
        if bytes.len() <= limit {
            return Ok((bytes, JPEG, img.size()));
        }
    }
    let (w, h) = img.size();
    let mut factor = 1.0;
    loop {
        // The size of a JPEG goes with its area, or a little less.
        factor *= (limit as f64 / bytes.len() as f64).sqrt().min(1.0) * 0.95;
        let side = |n: u32| ((n as f64 * factor) as u32).max(1);
        let small = preview::shrink(img, side(w), side(h));
        bytes = io::encode_jpeg(&small, 75)?;
        if bytes.len() <= limit || small.size() == (1, 1) {
            return Ok((bytes, JPEG, small.size()));
        }
    }
}

// ---- arguments ------------------------------------------------------------------------------

/// The arguments of a tool call, checked against the tool's schema properties.
struct Args<'a> {
    map: &'a Map<String, Value>,
}

impl<'a> Args<'a> {
    fn new(v: &'a Value, tool: &Tool) -> Result<Self> {
        let map = v
            .as_object()
            .context("the arguments must be a JSON object")?;
        let known = tool.arguments();
        if let Some(k) = map.keys().find(|k| !known.contains(k)) {
            bail!(
                "unknown argument {k:?}; {} accepts {}",
                tool.name,
                if known.is_empty() {
                    "none".to_string()
                } else {
                    known.join(", ")
                }
            );
        }
        Ok(Self { map })
    }

    /// Whether the argument is present, even as null.
    fn has(&self, key: &str) -> bool {
        self.map.contains_key(key)
    }

    /// The argument, unless absent or null.
    fn raw(&self, key: &str) -> Option<&'a Value> {
        self.map.get(key).filter(|v| !v.is_null())
    }

    fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        self.raw(key)
            .map(|v| serde_json::from_value(v.clone()).map_err(|e| anyhow!("invalid {key}: {e}")))
            .transpose()
    }

    fn req<T: DeserializeOwned>(&self, key: &str) -> Result<T> {
        self.get(key)?
            .with_context(|| format!("missing argument {key}"))
    }
}

fn paging(a: &Args) -> Result<(usize, usize)> {
    Ok((
        a.get::<usize>("offset")?.unwrap_or(0),
        a.get::<usize>("limit")?
            .unwrap_or(PAGE_LIMIT)
            .clamp(1, 1000),
    ))
}

/// How long the call waits for the work it starts (`wait_seconds`).
fn wait_arg(a: &Args) -> Result<Duration> {
    let seconds = a.get::<u64>("wait_seconds")?.unwrap_or(DEFAULT_WAIT);
    Ok(Duration::from_secs(seconds.min(24 * 3600)))
}

/// The options as the tools show them: despeckling that is off is `"off"`, which an options
/// patch can give back (`null` there means the default).
fn options_value(o: &ProcessingOptions) -> Value {
    let mut v = json!(o);
    if o.output.despeckle.is_none() {
        v["output"]["despeckle"] = json!("off");
    }
    with_defaults(&mut v);
    v
}

/// Shows the options of the output that the project files leave out at their defaults: the
/// filters when there are none, the dewarping when it is off and its depth, the shape and the
/// sensitivity of the pictures.
fn with_defaults(v: &mut Value) {
    if v.get("split_detection").is_none() {
        v["split_detection"] = json!("whitespace");
    }
    if v["page_layout"].get("auto_margins").is_none() {
        v["page_layout"]["auto_margins"] = json!(false);
    }
    let out = &mut v["output"];
    if out["threshold"].get("auto").is_none() {
        out["threshold"]["auto"] = json!(false);
    }
    if out.get("filters").is_none() {
        out["filters"] = json!([]);
    }
    if out.get("dewarping").is_none() {
        out["dewarping"] = json!("off");
    }
    if out.get("depth_perception").is_none() {
        out["depth_perception"] = json!(DEFAULT_DEPTH_PERCEPTION);
    }
    if out.get("picture_shape").is_none() {
        out["picture_shape"] = json!("free");
    }
    if out.get("higher_picture_sensitivity").is_none() {
        out["higher_picture_sensitivity"] = json!(false);
    }
    if out.get("text_color").is_none() {
        out["text_color"] = json!("black");
    }
    if out.get("text_colors").is_none() {
        out["text_colors"] = json!(DEFAULT_TEXT_COLORS);
    }
    if out.get("posterize").is_none() {
        out["posterize"] = Value::Null;
    }
    if out.get("even_letter_widths").is_none() {
        out["even_letter_widths"] = json!(false);
    }
    if out.get("morphology").is_none() {
        out["morphology"] = Value::Null;
    }
    if out.get("picture_box_sensitivity").is_none() {
        out["picture_box_sensitivity"] = json!(FULL_BOX_SENSITIVITY);
    }
}

/// Applies a partial options object to `current`: objects merge, other values replace, null
/// resets a field to its default (JSON merge patch, RFC 7386). Unknown fields are errors.
fn patch_options(current: &ProcessingOptions, patch: &Value) -> Result<ProcessingOptions> {
    ensure!(patch.is_object(), "options must be an object");
    let mut v = serde_json::to_value(current)?;
    with_defaults(&mut v);
    merge_patch(&mut v, patch, "")?;
    let o: ProcessingOptions =
        serde_json::from_value(v).map_err(|e| anyhow!("invalid options: {e}"))?;
    o.check()?;
    Ok(o)
}

fn merge_patch(target: &mut Value, patch: &Value, path: &str) -> Result<()> {
    let (Some(t), Some(p)) = (target.as_object_mut(), patch.as_object()) else {
        *target = patch.clone();
        return Ok(());
    };
    for (k, v) in p {
        let key = if path.is_empty() {
            k.clone()
        } else {
            format!("{path}.{k}")
        };
        let Some(old) = t.get_mut(k) else {
            let known: Vec<&str> = t.keys().map(String::as_str).collect();
            bail!("unknown option {key} (known here: {})", known.join(", "));
        };
        if v.is_null() {
            t.remove(k);
        } else if v.is_object() && old.is_object() {
            merge_patch(old, v, &key)?;
        } else {
            *old = v.clone();
        }
    }
    Ok(())
}

// ---- files ----------------------------------------------------------------------------------

/// Absolute path with `.` and `..` resolved lexically.
fn normalize(p: &Path) -> PathBuf {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `p`, normalized, if the server may use it.
fn check_path(allow: &[PathBuf], p: &Path) -> Result<PathBuf> {
    let n = normalize(p);
    let within = |root: &PathBuf| {
        if cfg!(windows) {
            let lower = |x: &Path| PathBuf::from(x.to_string_lossy().to_lowercase());
            lower(&n).starts_with(lower(root))
        } else {
            n.starts_with(root)
        }
    };
    if allow.is_empty() || allow.iter().any(within) {
        Ok(n)
    } else {
        bail!(
            "{} is outside the directories this server may use ({})",
            n.display(),
            allow
                .iter()
                .map(|r| r.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

/// The last source image loaded, so that previews after a change do not load it again.
#[derive(Default)]
struct SourceCache {
    entry: Option<(InputImage, Option<SystemTime>, Arc<SourceImage>)>,
}

impl SourceCache {
    fn get(&mut self, input: &InputImage) -> Result<Arc<SourceImage>> {
        let modified = io::input_signature(&input.path).and_then(|(_, time)| time);
        if let Some((i, m, src)) = &self.entry
            && i == input
            && *m == modified
        {
            return Ok(src.clone());
        }
        self.entry = None;
        let src = Arc::new(input.load()?);
        self.entry = Some((input.clone(), modified, src.clone()));
        Ok(src)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scantailor_core::{Despeckling, DewarpMode, TextColor, sample};

    /// An idle server lets go of the last image, and loads it again when it is needed.
    /// An image too large for a client goes as a JPEG, smaller if it must be.
    #[test]
    fn images_fit_in_an_answer() {
        // Noise, which compresses badly.
        let mut seed = 1u32;
        let noise: Vec<u8> = (0..600 * 400)
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (seed >> 16) as u8
            })
            .collect();
        let gray = scantailor_core::imageproc::GrayImage::from_raw(600, 400, noise);
        let img = OutputImage::Gray(gray);
        let encode = |png, limit| encode_within(&img, Dpi::square(100), png, limit).unwrap();
        let (_, mime, size) = encode(true, 1_000_000);
        assert_eq!((mime, size), ("image/png", (600, 400)));
        let (bytes, mime, size) = encode(true, 220_000);
        assert!(bytes.len() <= 220_000);
        assert_eq!((mime, size), ("image/jpeg", (600, 400)));
        let (bytes, mime, (w, h)) = encode(false, 20_000);
        assert!(bytes.len() <= 20_000 && mime == "image/jpeg");
        assert!(w < 600 && h < 400 && w.abs_diff(h * 3 / 2) <= 2, "{w}x{h}");
    }

    /// The last steps of the work are told also when its end comes right after them.
    #[test]
    fn the_last_progress_is_told() {
        let (shared, id, token) = (crate::Shared::default(), json!(1), json!(7));
        let ctx = Ctx {
            shared: &shared,
            id: &id,
            progress_token: Some(&token),
            last_progress: Default::default(),
        };
        let mut s = Server::new(Accelerator::cpu(), 1, &[]);
        let job = Job::start("process", |work| {
            work.send(Event::Written(Vec::new()));
            // The server looks at the progress after that event, and waits for the next one.
            std::thread::sleep(POLL / 2);
            work.progress(1, 1, "wrote the pages".into());
            Ok(json!({}))
        });
        s.job = Some(job.unwrap());
        assert!(s.wait(Duration::from_secs(30), &ctx).unwrap());
        assert_eq!(ctx.last_progress.get(), Some(1));
    }

    #[test]
    fn release_drops_the_image() {
        let scan = std::env::temp_dir().join(format!("st-release-{}.png", std::process::id()));
        let page = OutputImage::Gray(sample::spread(50, 0.0, false).to_gray());
        let (format, dpi) = (io::OutputFormat::Png, Dpi::square(50));
        io::save_image(&page, &scan, format, dpi, io::TiffCompression::Lzw).unwrap();
        let input = InputImage::from(scan.as_path());

        let mut s = Server::new(Accelerator::cpu(), 1, &[]);
        let image = Arc::downgrade(&s.cache.get(&input).unwrap());
        assert!(image.upgrade().is_some());
        s.release();
        assert!(image.upgrade().is_none());
        assert!(s.cache.get(&input).is_ok());
        std::fs::remove_file(&scan).unwrap();
    }

    #[test]
    fn options_patch() {
        let o = ProcessingOptions::default();
        let p = patch_options(
            &o,
            &json!({"output": {"dpi": 300, "color_mode": "color_grayscale"}, "page_layout": {"margins": 5}}),
        )
        .unwrap();
        assert_eq!(p.output.dpi, Dpi::square(300));
        assert_eq!(p.page_layout.margins.top, 5.0);
        assert_eq!(p.output.format, o.output.format);
        // null resets to the default.
        let q = patch_options(&p, &json!({"output": {"dpi": null}})).unwrap();
        assert_eq!(q.output.dpi, Dpi::square(600));
        assert_eq!(q.output.color_mode, p.output.color_mode);
        let e = patch_options(&o, &json!({"output": {"colour_mode": "color"}})).unwrap_err();
        assert!(e.to_string().contains("output.colour_mode"), "{e}");
        assert!(patch_options(&o, &json!({"output": {"color_mode": "rainbow"}})).is_err());
        // Despeckling is turned off with "off"; null is its default, as for every option.
        let off = patch_options(&o, &json!({"output": {"despeckle": "off"}})).unwrap();
        assert_eq!(off.output.despeckle, None);
        assert_eq!(options_value(&off)["output"]["despeckle"], "off");
        let back = patch_options(&off, &options_value(&off)).unwrap();
        assert_eq!(back.output.despeckle, None);
        let again = patch_options(&off, &json!({"output": {"despeckle": null}})).unwrap();
        assert_eq!(
            again.output.despeckle,
            Some(scantailor_core::DespeckleLevel::Normal)
        );
        assert_eq!(options_value(&again)["output"]["despeckle"], "normal");
        assert!(patch_options(&o, &json!({"output": {"despeckle": "loud"}})).is_err());

        let filtered = patch_options(
            &o,
            &json!({"output": {"filters": [{"filter": "knn", "coef": 0.5}, {"filter": "blur", "coef": -0.4, "size": 2}]}}),
        )
        .unwrap();
        assert_eq!(filtered.output.filters.len(), 2);
        assert_eq!(filtered.output.filters[1].size, Some(2));
        assert_eq!(options_value(&o)["output"]["filters"], json!([]));
        let dewarped = patch_options(
            &o,
            &json!({"output": {"dewarping": "auto", "depth_perception": 2.5}}),
        )
        .unwrap();
        assert_eq!(dewarped.output.dewarping, DewarpMode::Auto);
        assert_eq!(options_value(&o)["output"]["dewarping"], "off");
        assert_eq!(options_value(&o)["output"]["depth_perception"], 2.0);
        let back = patch_options(
            &dewarped,
            &json!({"output": {"dewarping": null, "depth_perception": null}}),
        )
        .unwrap();
        assert_eq!(back.output, o.output);
        assert!(patch_options(&o, &json!({"output": {"depth_perception": 4.0}})).is_err());
        assert!(patch_options(&o, &json!({"output": {"dewarping": "sideways"}})).is_err());
        let manual = patch_options(&o, &json!({"output": {"dewarping": "manual"}})).unwrap();
        assert_eq!(manual.output.dewarping, DewarpMode::Manual);
        let boxed = patch_options(
            &o,
            &json!({"output": {"picture_shape": "rectangular", "higher_picture_sensitivity": true}}),
        )
        .unwrap();
        assert_eq!(boxed.output.picture_shape, PictureShape::Rectangular);
        assert!(boxed.output.higher_picture_sensitivity);
        assert_eq!(options_value(&o)["output"]["picture_shape"], "free");
        let back = patch_options(
            &boxed,
            &json!({"output": {"picture_shape": null, "higher_picture_sensitivity": null}}),
        )
        .unwrap();
        assert_eq!(back.output, o.output);
        assert!(patch_options(&o, &json!({"output": {"picture_shape": "round"}})).is_err());
        // The morphology and the sensitivity of the boxes of pictures.
        let tuned = patch_options(
            &o,
            &json!({"output": {"morphology": 0.5, "picture_box_sensitivity": 80}}),
        )
        .unwrap();
        assert_eq!(tuned.output.morphology, Some(0.5));
        assert_eq!(tuned.output.picture_box_sensitivity, 80);
        assert_eq!(options_value(&o)["output"]["picture_box_sensitivity"], 100);
        assert!(options_value(&o)["output"]["morphology"].is_null());
        let back = patch_options(
            &tuned,
            &json!({"output": {"morphology": null, "picture_box_sensitivity": null}}),
        )
        .unwrap();
        assert_eq!(back.output, o.output);
        assert!(patch_options(&o, &json!({"output": {"morphology": 1.5}})).is_err());
        // The automatic adjustment of the threshold, left out of a file when it is off.
        let auto = patch_options(&o, &json!({"output": {"threshold": {"auto": true}}})).unwrap();
        assert!(auto.output.threshold.auto && !o.output.threshold.auto);
        assert_eq!(options_value(&o)["output"]["threshold"]["auto"], false);
        let back = patch_options(&auto, &json!({"output": {"threshold": {"auto": null}}})).unwrap();
        assert_eq!(back.output.threshold, o.output.threshold);
        assert!(patch_options(&o, &json!({"output": {"picture_box_sensitivity": 101}})).is_err());
        // A resolution of 0 would make images of an impossible size: the server would abort.
        for bad in [
            json!({"force_input_dpi": 0}),
            json!({"default_input_dpi": {"x": 300, "y": 0}}),
            json!({"output": {"dpi": 15000}}),
            json!({"page_layout": {"margins": -1}}),
            json!({"page_layout": {"margins": {"left": -2}}}),
            json!({"deskew": {"max_angle": 90}}),
        ] {
            let e = patch_options(&o, &bad).unwrap_err().to_string();
            assert!(
                e.contains("not between") || e.contains("negative"),
                "{bad}: {e}"
            );
        }
        let dpi = patch_options(&o, &json!({"force_input_dpi": 300})).unwrap();
        assert_eq!(dpi.force_input_dpi, Some(Dpi::square(300)));
        // The split at vertical lines.
        assert_eq!(options_value(&o)["split_detection"], "whitespace");
        let lines = patch_options(&o, &json!({"split_detection": "lines"})).unwrap();
        assert_eq!(
            lines.split_detection,
            scantailor_core::SplitDetection::Lines
        );
        let back = patch_options(&lines, &json!({"split_detection": null})).unwrap();
        assert_eq!(back, o);
        assert!(patch_options(&o, &json!({"split_detection": "middle"})).is_err());
        // Colored text and posterizing; a partial posterize object takes the defaults.
        let colored = patch_options(
            &o,
            &json!({"output": {"text_color": "reduced", "text_colors": 4, "posterize": {"levels": 6}}}),
        )
        .unwrap();
        assert_eq!(colored.output.text_color, TextColor::Reduced);
        assert_eq!(colored.output.text_colors, 4);
        let p = colored.output.posterize.unwrap();
        assert_eq!((p.levels, p.normalize, p.black_and_white), (6, false, true));
        assert_eq!(options_value(&o)["output"]["text_color"], "black");
        assert!(options_value(&o)["output"]["posterize"].is_null());
        let back = patch_options(&colored, &json!({"output": {"posterize": null}})).unwrap();
        assert_eq!(back.output.posterize, None);
        let none = patch_options(&filtered, &json!({"output": {"filters": null}})).unwrap();
        assert!(none.output.filters.is_empty());
        for bad in [
            json!({"filter": "knn", "coef": 2.0}),
            json!({"filter": "knn", "coef": 0.5, "size": 0}),
            json!({"filter": "sharpness", "coef": 0.5}),
        ] {
            assert!(patch_options(&o, &json!({"output": {"filters": [bad]}})).is_err());
        }
    }

    #[test]
    fn page_settings_of_set_page() {
        let tool = tools::find("set_page").unwrap();
        let boxed = PageOverrides {
            content_box: Some([1.0, 2.0, 3.0, 4.0]),
            ..Default::default()
        };
        // A preview of 200 x 100 pixels, 10 pixels into the page, and a picture of the whole page,
        // of 300 x 200 pixels, in a sheet.
        let seen = &mut |seen_in: SeenIn, [x, y]: [f64; 2]| {
            Ok(match seen_in {
                SeenIn::Preview => [10.0 + x * 200.0, y * 100.0],
                SeenIn::Sheet => [x * 300.0, y * 200.0],
            })
        };
        let mut set =
            |v: Value| Args::new(&v, tool).and_then(|a| page_settings(&a, boxed.clone(), seen));
        // A page has one content: a box, the whole page or none.
        let o = set(json!({"page": "0", "full_page": true})).unwrap();
        assert!(o.full_page && o.content_box.is_none() && !o.blank);
        let o = set(json!({"page": "0", "blank": true})).unwrap();
        assert!(o.blank && !o.full_page && o.content_box.is_none());
        for both in [
            json!({"page": "0", "full_page": true, "blank": true}),
            json!({"page": "0", "full_page": true, "content_box": [1, 2, 3, 4]}),
        ] {
            assert!(set(both).is_err());
        }
        let o = set(json!({"page": "0", "full_page": null})).unwrap();
        assert_eq!(o, boxed);
        let o = set(json!({"page": "0", "match_layout": false, "normalize_illumination": false}))
            .unwrap();
        assert_eq!(
            (o.match_layout, o.normalize_illumination),
            (Some(false), Some(false))
        );
        let o = set(json!({"page": "0", "match_layout": null})).unwrap();
        assert_eq!(o.match_layout, None);
        // Picture zones: a picture by default, or text.
        let o = set(json!({"page": "0", "picture_zones": [
            {"rect": [10, 20, 30, 40]},
            {"polygon": [[0, 0], [5, 0], [0, 5]], "kind": "text"},
        ]}))
        .unwrap();
        assert_eq!(
            o.picture_zones,
            [
                PictureZone::rect([10.0, 20.0, 30.0, 40.0], PictureZoneKind::Picture),
                PictureZone {
                    polygon: vec![[0.0, 0.0], [5.0, 0.0], [0.0, 5.0]],
                    kind: PictureZoneKind::Text,
                },
            ]
        );
        let more = Args::new(
            &json!({"page": "0", "add_picture_zones": [{"rect": [1, 1, 1, 1], "kind": "picture"}]}),
            tool,
        )
        .and_then(|a| page_settings(&a, o.clone(), &mut |_, _| bail!("no preview")))
        .unwrap();
        assert_eq!(more.picture_zones.len(), 3);
        for bad in [
            json!({"rect": [1, 1, 1, 1], "kind": "photo"}),
            json!({"rect": [1, 1, 0, 1]}),
            json!({"polygon": [[0, 0], [1, 1]]}),
        ] {
            assert!(set(json!({"page": "0", "picture_zones": [bad]})).is_err());
        }
        assert!(
            set(json!({"page": "0", "picture_zones": null}))
                .unwrap()
                .picture_zones
                .is_empty()
        );
        // Zones in fractions of the page as its preview shows it, cut at its edges.
        let o = set(json!({"page": "0", "fill_zones": [
            {"rect": [0.5, 0.25, 0.75, 0.5], "coordinates": "preview"},
            {"polygon": [[0, 0], [1, 0], [0, 1]], "coordinates": "preview"},
            {"rect": [0.5, 0.25, 0.75, 0.5], "coordinates": "page"},
            {"rect": [0.5, 0.25, 0.75, 0.5], "coordinates": null},
            {"rect": [0.5, 0.25, 0.75, 0.5], "coordinates": "sheet"},
        ]}))
        .unwrap();
        let polygons: Vec<_> = o.fill_zones.iter().map(|z| z.polygon.clone()).collect();
        let seen_at = vec![[110.0, 25.0], [210.0, 25.0], [210.0, 75.0], [110.0, 75.0]];
        assert_eq!(polygons[0], seen_at);
        assert_eq!(polygons[1], [[10.0, 0.0], [210.0, 0.0], [10.0, 100.0]]);
        let pixels = FillZone::rect([0.5, 0.25, 0.75, 0.5], FillZone::WHITE).polygon;
        assert_eq!(polygons[2..4], [pixels.clone(), pixels]);
        let in_sheet = vec![[150.0, 50.0], [300.0, 50.0], [300.0, 150.0], [150.0, 150.0]];
        assert_eq!(polygons[4], in_sheet);
        for (bad, why) in [
            (
                json!({"rect": [300, 200, 40, 50], "coordinates": "preview"}),
                "fractions",
            ),
            (
                json!({"polygon": [[0, 0], [2, 0], [0, 1]], "coordinates": "preview"}),
                "fractions",
            ),
            (
                json!({"rect": [1, 0, 0.5, 0.5], "coordinates": "preview"}),
                "positive width",
            ),
            (
                json!({"rect": [0, 0, 1, 1], "coordinates": "scan"}),
                "page, preview or sheet",
            ),
        ] {
            let e = set(json!({"page": "0", "add_ocr_ignore_zones": [bad]})).unwrap_err();
            assert!(format!("{e:#}").contains(why), "{e:#}");
        }
        // Areas of the black and white: with a threshold, a despeckling or both.
        let o = set(
            json!({"page": "0", "despeckle": "off", "threshold_adjustment": 5, "bw_zones": [
                {"rect": [1, 2, 3, 4], "despeckle": "aggressive", "threshold_adjustment": null},
                {"rect": [0, 0, 1, 1], "coordinates": "sheet", "threshold_adjustment": -20},
            ]}),
        )
        .unwrap();
        assert_eq!(o.despeckle, Some(Despeckling::Off));
        let areas: Vec<_> = o
            .bw_zones
            .iter()
            .map(|z| (z.threshold_adjustment, z.despeckle))
            .collect();
        assert_eq!(
            areas,
            [(None, Some(Despeckling::Aggressive)), (Some(-20), None)]
        );
        assert_eq!(o.bw_zones[1].polygon[2], [300.0, 200.0]);
        for (bad, why) in [
            (
                json!({"rect": [1, 1, 1, 1]}),
                "a threshold_adjustment, a despeckle",
            ),
            (
                json!({"rect": [1, 1, 1, 1], "despeckle": null}),
                "a threshold_adjustment",
            ),
            (
                json!({"rect": [1, 1, 1, 1], "despeckle": "much"}),
                "despeckle is",
            ),
            (
                json!({"rect": [1, 1, 1, 1], "threshold_adjustment": 0.5}),
                "whole number",
            ),
            (
                json!({"rect": [1, 1, 0, 1], "despeckle": "off"}),
                "positive width",
            ),
        ] {
            let e = set(json!({"page": "0", "bw_zones": [bad]})).unwrap_err();
            assert!(format!("{e:#}").contains(why), "{e:#}");
        }
        let o = set(json!({"page": "0", "despeckle": null, "bw_zones": []})).unwrap();
        assert!(o.despeckle.is_none() && o.bw_zones.is_empty());
        assert!(set(json!({"page": "0", "despeckle": "much"})).is_err());
        // OCR: the languages of the page, and the areas it does not read.
        let o = set(
            json!({"page": "0", "ocr_languages": "por, eng", "ocr_ignore_zones": [
                {"rect": [10, 20, 30, 40]},
            ]}),
        )
        .unwrap();
        assert_eq!(o.ocr_languages.as_deref(), Some("por+eng"));
        assert_eq!(o.ocr_ignore_zones[0].polygon[2], [40.0, 60.0]);
        let more = Args::new(
            &json!({"page": "0", "ocr_languages": null, "add_ocr_ignore_zones": [
                {"polygon": [[0, 0], [5, 0], [0, 5]]},
            ]}),
            tool,
        )
        .and_then(|a| page_settings(&a, o, &mut |_, _| bail!("no preview")))
        .unwrap();
        assert_eq!(more.ocr_languages, None);
        assert_eq!(more.ocr_ignore_zones.len(), 2);
        assert!(set(json!({"page": "0", "ocr_languages": " + "})).is_err());
        assert!(set(json!({"page": "0", "ocr_ignore_zones": [{"rect": [1, 1, 0, 1]}]})).is_err());
        // Text on its side, of the page and of areas of it; the same area for two directions.
        let o = set(
            json!({"page": "0", "ocr_rotation": "left", "ocr_skip_drawings": false, "ocr_zones": [
                {"rect": [1, 2, 3, 4], "rotation": "right"},
                {"rect": [0, 0, 1, 1], "coordinates": "sheet"},
            ], "add_ocr_zones": [{"rect": [1, 2, 3, 4], "rotation": 180}]}),
        )
        .unwrap();
        assert_eq!(o.ocr_rotation, Some(Orientation::Left));
        assert_eq!(o.ocr_skip_drawings, Some(false));
        let turns: Vec<_> = o.ocr_zones.iter().map(|z| z.rotation).collect();
        assert_eq!(
            turns,
            [
                Orientation::Right,
                Orientation::None,
                Orientation::UpsideDown
            ]
        );
        assert_eq!(o.ocr_zones[1].polygon[2], [300.0, 200.0]);
        for (turn, want) in [
            (json!(90), Some(Orientation::Right)),
            (json!("270"), Some(Orientation::Left)),
            (json!("none"), Some(Orientation::None)),
            (json!(null), None),
        ] {
            let o = set(json!({"page": "0", "ocr_rotation": turn})).unwrap();
            assert_eq!(o.ocr_rotation, want, "{turn}");
        }
        for bad in [json!(45), json!("up"), json!([90])] {
            let zone = json!({"rect": [1, 1, 1, 1], "rotation": bad});
            let e = set(json!({"page": "0", "ocr_zones": [zone]})).unwrap_err();
            assert!(format!("{e:#}").contains("is no turn of text"), "{e:#}");
            assert!(set(json!({"page": "0", "ocr_rotation": bad})).is_err());
        }
        // The curves of the manual dewarping.
        let curves = json!({"top": [[10, 10], [50, 5], [90, 10]], "bottom": [[10, 90], [90, 90]]});
        let o = set(json!({"page": "0", "dewarp_curves": curves})).unwrap();
        assert_eq!(o.dewarp_curves.unwrap().top[1], [50.0, 5.0]);
        let crossed =
            json!({"top": [[10, 90], [90, 90]], "bottom": [[10, 10], [50, 120], [90, 10]]});
        assert!(set(json!({"page": "0", "dewarp_curves": crossed})).is_err());
        assert!(
            set(json!({"page": "0", "dewarp_curves": {"top": [[1, 1]], "bottom": []}})).is_err()
        );
        assert!(
            set(json!({"page": "0", "dewarp_curves": null}))
                .unwrap()
                .dewarp_curves
                .is_none()
        );
    }

    /// A hint about unsure words comes when they are many, and says what to do.
    #[test]
    fn notes_of_the_text_read() {
        let notes = |words, unsure_words, failed, skips_drawings| {
            let read = OcrSummary {
                engine: "Tesseract".into(),
                languages: "eng".into(),
                recognized: 3,
                cached: 0,
                failed,
                words,
                dropped_words: 0,
                unsure_words,
                drawings: 0,
            };
            ocr_notes(&read, skips_drawings)
        };
        assert!(notes(1000, 12, 0, false).is_empty());
        assert!(notes(10_000, 90, 0, false).is_empty());
        let n = notes(1000, 200, 1, false);
        assert_eq!(n.len(), 2);
        assert!(
            n[1].starts_with("200 of the 1000 words") && n[1].contains("ocr_min_confidence 50")
        );
        // What is done already is not proposed.
        assert!(n[1].contains("ocr_skip_drawings"));
        assert!(!notes(1000, 200, 0, true)[0].contains("ocr_skip_drawings"));
    }

    #[test]
    fn paths() {
        let root = normalize(Path::new("scans"));
        assert!(check_path(std::slice::from_ref(&root), &root.join("a/../b.tif")).is_ok());
        assert!(check_path(std::slice::from_ref(&root), &root.join("../other/b.tif")).is_err());
        assert!(check_path(&[], Path::new("anything")).is_ok());
    }
}
