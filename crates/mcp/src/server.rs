//! The server state (open project, accelerator, last loaded source image) and the tools.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::Engine;
use scantailor_core::imageproc::{Rect, RectF};
use scantailor_core::io::{self, Dpi, InputImage, OutputImage, SourceImage};
use scantailor_core::preview::SheetView;
use scantailor_core::project::{BatchError, FillZone, PictureZone};
use scantailor_core::{
    Accelerator, AspectOutlier, DEFAULT_DEPTH_PERCEPTION, DEFAULT_TEXT_COLORS, DewarpCurves,
    FULL_BOX_SENSITIVITY, ImageOverrides, OrientationSource, OutputFiles, PageAnalysis, PageId,
    PageOverrides, PagePlan, PdfBilevelCompression, PdfImageCompression, PdfStep, PictureShape,
    PictureZoneKind, PipelineStage, ProcessingOptions, Project, SplitLayout, ocr, preview,
};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::Ctx;
use crate::tools::{self, Tool};

const NO_PROJECT: &str = "no project is open: call new_project or open_project first";

pub struct Server {
    accel: Accelerator,
    jobs: usize,
    /// Directories the server may read and write in; empty = anywhere.
    allow: Vec<PathBuf>,
    project: Option<Project>,
    project_file: Option<PathBuf>,
    /// The project changed since it was opened or saved.
    dirty: bool,
    cache: SourceCache,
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
            accel,
            jobs: jobs.max(1),
            allow: allow.iter().map(|p| normalize(p)).collect(),
            project: None,
            project_file: None,
            dirty: false,
            cache: SourceCache::default(),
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
            "process" => self.process(&a, ctx).map(text),
            "export_pdf" => self.export_pdf(&a, ctx).map(text),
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
            "project": self.project.as_ref().map(|p| json!({
                "file": self.project_file,
                "images": p.images.len(),
                "analyzed_images": p.images.len() - p.unanalyzed().len(),
                "output_dir": p.output_dir,
                "unsaved_changes": self.dirty,
            })),
        })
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
        let mut v = self.project_summary(0, 200)?;
        if replaced_unsaved {
            v["note"] = json!("the previous project had unsaved changes");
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
        self.project_file = Some(path);
        self.dirty = false;
        self.project_summary(0, 200)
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
        Ok(json!({
            "project_file": self.project_file,
            "unsaved_changes": self.dirty,
            "output_dir": p.output_dir,
            "options": options_value(&p.options),
            "image_count": p.images.len(),
            "analyzed_images": p.images.len() - p.unanalyzed().len(),
            "offset": offset,
            "images": images,
        }))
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
    fn analyze_images(
        &mut self,
        todo: &[usize],
        force: bool,
        ctx: &Ctx,
    ) -> Result<Vec<BatchError>> {
        self.analyze_images_from(todo, force, None, ctx)
    }

    /// The analysis of the images `todo`, run again from the stage `from` when given.
    fn analyze_images_from(
        &mut self,
        todo: &[usize],
        force: bool,
        from: Option<PipelineStage>,
        ctx: &Ctx,
    ) -> Result<Vec<BatchError>> {
        let jobs = self.jobs;
        let p = project_mut(&mut self.project)?;
        let mut errors = Vec::new();
        let mut done = 0;
        for chunk in todo.chunks(jobs) {
            ctx.check()?;
            errors.extend(match from {
                Some(s) => p.analyze_from(&self.accel, Some(chunk), s, jobs),
                None => p.analyze(&self.accel, Some(chunk), force, jobs),
            });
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
        let started = Instant::now();
        let errors = self.analyze_images_from(&todo, force, from, ctx)?;
        let p = project(&self.project)?;
        let mut v = json!({
            "analyzed": todo.len() - errors.len(),
            "already_analyzed": targets.len() - todo.len(),
            "seconds": started.elapsed().as_secs_f64(),
            "errors": errors,
            "images": targets.iter().map(|&i| image_brief(p, i)).collect::<Vec<_>>(),
        });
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
        if !turned.is_empty() {
            v["turned"] = json!(turned);
            v["turned_note"] = json!(
                "the text of these images showed another orientation than that of the options; \
                 set_image with an orientation overrides it"
            );
        }
        Ok(v)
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
        let pages: Vec<Value> = plans
            .iter()
            .skip(offset)
            .take(limit)
            .map(|plan| page_entry(p, &files, plan, &odd))
            .collect();
        let changed = plans
            .iter()
            .filter(|plan| files.status(plan).changed())
            .count();
        Ok(json!({
            "output_dir": p.output_dir,
            "output_dpi": dpi_value(p.options.output.dpi),
            "total_pages": plans.len(),
            "changed_pages": changed,
            "offset": offset,
            "pages": pages,
            "unanalyzed_images": p.unanalyzed(),
        }))
    }

    fn page_details(&self, id: PageId) -> Result<Value> {
        let p = project(&self.project)?;
        let a = p.analysis(id.image)?;
        let pa = p.page_analysis(id)?;
        let plan = p.plan_for(id)?;
        let o = p.page_overrides(id);
        let img = &p.images[id.image];
        let oo = &p.options.output;
        let mut threshold = oo.threshold;
        if let Some(adj) = o.threshold_adjustment {
            threshold.adjustment = adj;
        }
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
                "threshold": threshold,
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
        let mut o = settings_of_page(a, p, id, p.page_overrides(id))?;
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
        let items: Vec<Value> = a.req("pages")?;
        ensure!(!items.is_empty(), "pages is empty");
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
        let errors = self.analyze_images(&todo, false, ctx)?;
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
            let args = Args::new(item, tool)?;
            let current = match changes.get(&id) {
                Some(o) => o.clone(),
                None => p.page_overrides(id),
            };
            let o = settings_of_page(&args, p, id, current)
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
        let errors = self.analyze_images(&dropped, false, ctx)?;

        let p = project(&self.project)?;
        let odd = p.aspect_outliers();
        let files = p.output_files();
        let pages: Vec<Value> = p
            .plan()
            .iter()
            .filter(|plan| changes.contains_key(&plan.id))
            .map(|plan| page_entry(p, &files, plan, &odd))
            .collect();
        Ok(json!({
            "changed": changes.len(),
            "reanalyzed_images": dropped,
            "errors": errors,
            "pages": pages,
        }))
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
        let rendered = p.render_page(&self.accel, &src, &plan, Some(dpi))?;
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
        let png = png.unwrap_or(matches!(img, OutputImage::Bilevel(_)));
        let info = json!({
            "page": id,
            "preview_size": img.size(),
            "preview_dpi": dpi_value(dpi),
            "region": region,
            "output_size": plan.output_size,
            "output_dpi": dpi_value(out),
            "kind": img.kind(),
        });
        Ok(vec![text_block(info), image_block(&img, dpi, png)?])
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
        Ok(vec![
            text_block(info),
            image_block(&img, Dpi::square(72), false)?,
        ])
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
        let offset = a.get::<usize>("offset")?.unwrap_or(0);
        let limit = a.get::<usize>("limit")?.unwrap_or(30).clamp(1, max_cells);
        let ids: Option<Vec<PageId>> = a
            .get::<Vec<String>>("pages")?
            .map(|v| v.iter().map(|s| s.parse()).collect::<Result<_>>())
            .transpose()?;
        if let Some(ids) = &ids {
            ensure!(
                !ids.is_empty() && ids.len() <= max_cells,
                "give 1 to {max_cells} pages for a cell_size of {cell} and {columns} columns"
            );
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
            let errors = self.analyze_images(&todo, false, ctx)?;
            if let Some(e) = errors.first() {
                bail!(
                    "cannot analyze image {} ({}): {}",
                    e.image,
                    e.file_name(),
                    e.error
                );
            }
        }
        let p = project(&self.project)?;
        let plans = p.plan();
        let total = plans.len();
        let selected: Vec<PagePlan> = match &ids {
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
            None => plans.iter().skip(offset).take(limit).cloned().collect(),
        };
        ensure!(
            !selected.is_empty(),
            "no pages to show: {total} analyzed pages, offset {offset} (analyze first, or see list_pages)"
        );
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
        if ids.is_none() {
            v["offset"] = json!(offset);
            if offset + selected.len() < total {
                v["next_offset"] = json!(offset + selected.len());
            }
        }
        let unanalyzed = p.unanalyzed();
        if !unanalyzed.is_empty() {
            v["unanalyzed_images"] = json!(unanalyzed);
        }
        Ok(vec![
            text_block(v),
            image_block(&OutputImage::Rgb(sheet), Dpi::square(72), png)?,
        ])
    }

    // ---- output -----------------------------------------------------------------------------

    fn process(&mut self, a: &Args, ctx: &Ctx) -> Result<Value> {
        let pages: Option<Vec<PageId>> = a
            .get::<Vec<String>>("pages")?
            .map(|v| v.iter().map(|s| s.parse()).collect::<Result<_>>())
            .transpose()?;
        let images: Option<Vec<usize>> = a.get("images")?;
        let only_changed = a.get::<bool>("only_changed")?.unwrap_or(false);
        let jobs = self.jobs;
        let p = project_mut(&mut self.project)?;
        for &i in images.iter().flatten() {
            p.image(i)?;
        }
        for id in pages.iter().flatten() {
            p.image(id.image)?;
        }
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
        let mut done = 0;
        let mut errors = Vec::new();
        for chunk in todo.chunks(jobs) {
            ctx.check()?;
            errors.extend(p.analyze(&self.accel, Some(chunk), false, jobs));
            done += chunk.len();
            ctx.progress(
                done,
                todo.len() + to_render,
                &format!("analyzed {done} of {} images", todo.len()),
            );
        }
        if !todo.is_empty() {
            self.dirty = true;
        }

        let plans: Vec<PagePlan> = p.plan().into_iter().filter(|pl| wanted(pl.id)).collect();
        if let Some(list) = &pages {
            let missing: Vec<String> = list
                .iter()
                .filter(|id| !plans.iter().any(|pl| pl.id == **id))
                .map(|id| id.to_string())
                .collect();
            if !missing.is_empty() && errors.is_empty() {
                bail!("no such page(s): {} (see list_pages)", missing.join(", "));
            }
        }
        let files = p.output_files();
        let (plans, up_to_date): (Vec<PagePlan>, Vec<PagePlan>) = plans
            .into_iter()
            .partition(|plan| !only_changed || files.status(plan).changed());
        let mut by_image: BTreeMap<usize, Vec<PagePlan>> = BTreeMap::new();
        for plan in plans {
            by_image.entry(plan.id.image).or_default().push(plan);
        }
        let groups: Vec<Vec<PagePlan>> = by_image.into_values().collect();
        let total = done + groups.len();
        let mut outputs = Vec::new();
        for (n, chunk) in groups.chunks(jobs).enumerate() {
            ctx.check()?;
            let report = p.render_pages(&self.accel, &chunk.concat(), jobs);
            p.record_outputs(&report.outputs);
            self.dirty |= !report.outputs.is_empty();
            outputs.extend(report.outputs);
            errors.extend(report.errors);
            done += chunk.len();
            let written = (n * jobs + chunk.len()).min(groups.len());
            ctx.progress(
                done,
                total,
                &format!("wrote the pages of {written} of {} images", groups.len()),
            );
        }
        let outputs: Vec<Value> = outputs
            .iter()
            .map(|o| {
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
            })
            .collect();
        let warnings: Vec<Value> = outputs
            .iter()
            .filter(|o| o.get("warnings").is_some())
            .map(|o| json!({"page": o["page"], "warnings": o["warnings"]}))
            .collect();
        let up_to_date: Vec<PageId> = up_to_date.iter().map(|pl| pl.id).collect();
        Ok(json!({
            "written": outputs.len(),
            "up_to_date": up_to_date,
            "output_dir": p.output_dir,
            "seconds": started.elapsed().as_secs_f64(),
            "errors": errors,
            "warnings": warnings,
            "accel": self.accel.stats(),
            "outputs": outputs,
        }))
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
        let jobs = self.jobs;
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
        if options != p.options {
            p.set_options(options);
            self.dirty = true;
        }
        let started = Instant::now();
        let report = p.export_pdf(&path, pages.as_deref(), jobs, &mut |step, done, total| {
            let message = match step {
                PdfStep::Recognizing => format!("read the text of {done} of {total} pages"),
                PdfStep::Writing => format!("put {done} of {total} pages in the PDF"),
            };
            ctx.progress(done, total, &message);
            ctx.check().is_ok()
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
                    if let Some(e) = &o.error {
                        v["ocr_error"] = json!(e);
                    }
                }
                v
            })
            .collect();
        let mut out = json!({
            "pdf": report.path,
            "page_count": pages.len(),
            "bytes": report.bytes,
            "seconds": started.elapsed().as_secs_f64(),
            "skipped": skipped,
            "warnings": warnings,
            "pages": pages,
        });
        if let Some(o) = &report.ocr {
            out["ocr"] = json!(o);
            if o.failed > 0 {
                out["note"] = json!("the pages with ocr_error have no text in the PDF");
            }
        }
        Ok(out)
    }
}

// ---- summaries ------------------------------------------------------------------------------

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

/// [`page_settings`] for the page `id` of `p`, in which a new content box has to be.
fn settings_of_page(
    a: &Args,
    p: &Project,
    id: PageId,
    current: PageOverrides,
) -> Result<PageOverrides> {
    p.page_analysis(id)?;
    let o = page_settings(a, current)?;
    if a.has("content_box") {
        p.check_content_box(id, &o)?;
    }
    Ok(o)
}

/// The overrides of a page after the arguments of `set_page` are applied to `current`.
fn page_settings(a: &Args, current: PageOverrides) -> Result<PageOverrides> {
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
    if a.has("fill_zones") {
        let zones: Option<Vec<Value>> = a.get("fill_zones")?;
        o.fill_zones = zones
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(n, z)| fill_zone(z).with_context(|| format!("fill_zones[{n}]")))
            .collect::<Result<_>>()?;
    }
    if a.has("add_fill_zones") {
        let zones: Vec<Value> = a.get("add_fill_zones")?.unwrap_or_default();
        for (n, z) in zones.iter().enumerate() {
            o.fill_zones
                .push(fill_zone(z).with_context(|| format!("add_fill_zones[{n}]"))?);
        }
    }
    if a.has("picture_zones") {
        let zones: Option<Vec<Value>> = a.get("picture_zones")?;
        o.picture_zones = zones
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(n, z)| picture_zone(z).with_context(|| format!("picture_zones[{n}]")))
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
            o.picture_zones
                .push(picture_zone(z).with_context(|| format!("add_picture_zones[{n}]"))?);
        }
    }
    o.check()?;
    Ok(o)
}

/// The corners of a zone of `set_page`: `{"rect": [x, y, w, h]}` or `{"polygon": [[x, y], ...]}`.
fn zone_polygon(v: &Value) -> Result<Vec<[f64; 2]>> {
    let polygon = match (v.get("rect"), v.get("polygon")) {
        (Some(r), None) => {
            let r: [f64; 4] =
                serde_json::from_value(r.clone()).context("rect is [x, y, width, height]")?;
            ensure!(
                r.iter().all(|v| v.is_finite()) && r[2] > 0.0 && r[3] > 0.0,
                "rect is [x, y, width, height] with a positive width and height"
            );
            FillZone::rect(r, FillZone::WHITE).polygon
        }
        (None, Some(p)) => {
            serde_json::from_value(p.clone()).context("polygon is a list of [x, y] corners")?
        }
        _ => bail!("a zone has either rect or polygon"),
    };
    ensure!(
        polygon.len() >= 3 && polygon.iter().flatten().all(|v| v.is_finite()),
        "a polygon has at least three corners"
    );
    Ok(polygon)
}

/// A picture zone of `set_page`: a rect or a polygon, with an optional kind, "picture" (the
/// default) or "text".
fn picture_zone(v: &Value) -> Result<PictureZone> {
    let kind = match v.get("kind") {
        None | Some(Value::Null) => PictureZoneKind::Picture,
        Some(k) => serde_json::from_value(k.clone()).context("kind is picture or text")?,
    };
    Ok(PictureZone {
        polygon: zone_polygon(v)?,
        kind,
    })
}

/// A fill zone of `set_page`: `{"rect": [x, y, w, h]}` or `{"polygon": [[x, y], ...]}`, with an
/// optional color: "white", "black", "#rrggbb" or [r, g, b].
fn fill_zone(v: &Value) -> Result<FillZone> {
    let color = match v.get("color") {
        None | Some(Value::Null) => FillZone::WHITE,
        Some(c) => parse_color(c)?,
    };
    Ok(FillZone {
        polygon: zone_polygon(v)?,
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
    json!({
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
    })
}

fn page_brief(i: usize, pa: &PageAnalysis) -> Value {
    json!({
        "page": PageId { image: i, sub: pa.sub },
        "rotation": pa.rotation,
        "skew": skew_value(pa),
        "content_box": pa.content_box.map(rect4),
        "content_detected": pa.content_detected,
        "paper_box": pa.paper_box.map(rect4),
    })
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

fn image_block(img: &OutputImage, dpi: Dpi, png: bool) -> Result<Value> {
    let (bytes, mime) = if png {
        (io::encode_png(img, dpi)?, "image/png")
    } else {
        (io::encode_jpeg(img, 88)?, "image/jpeg")
    };
    Ok(json!({
        "type": "image",
        "data": base64::engine::general_purpose::STANDARD.encode(bytes),
        "mimeType": mime,
    }))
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
        a.get::<usize>("limit")?.unwrap_or(200).clamp(1, 1000),
    ))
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
    use scantailor_core::{DewarpMode, TextColor, sample};

    /// An idle server lets go of the last image, and loads it again when it is needed.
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
        let set = |v: Value| Args::new(&v, tool).and_then(|a| page_settings(&a, boxed.clone()));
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
        .and_then(|a| page_settings(&a, o.clone()))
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

    #[test]
    fn paths() {
        let root = normalize(Path::new("scans"));
        assert!(check_path(std::slice::from_ref(&root), &root.join("a/../b.tif")).is_ok());
        assert!(check_path(std::slice::from_ref(&root), &root.join("../other/b.tif")).is_err());
        assert!(check_path(&[], Path::new("anything")).is_ok());
    }
}
