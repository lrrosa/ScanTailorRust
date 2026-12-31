//! Background work, on worker threads: loading images into textures, the analysis stages,
//! output previews, batch processing and the export of a PDF.
//!
//! The UI thread owns the project. Requests carry what they need (paths, a snapshot of the
//! project, a render job), and replies come back through a channel; the UI drops replies that
//! no longer match its state (see [`Generations`] and the epochs).

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, ColorImage, TextureFilter, TextureOptions};
use rayon::prelude::*;
use scantailor_core::DewarpCurves;
use scantailor_core::imageproc::Affine2;
use scantailor_core::imageproc::scale::scale_to_gray;
use scantailor_core::io::{InputImage, OutputImage, SourceImage};
use scantailor_core::pdf::write::Cancelled;
use scantailor_core::project::PictureZone;
use scantailor_core::stages::color::PageColors;
use scantailor_core::stages::dewarp::Dewarping;
use scantailor_core::stages::output::{self, RenderJob};
use scantailor_core::{
    Accelerator, BatchError, BatchReport, Dpi, ImageAnalysis, PageId, PagePlan, PdfReport, PdfStep,
    Project,
};

use crate::i18n::tr;

/// Longest side of the thumbnails, pixels.
pub const THUMB_SIZE: u32 = 256;

/// Source images kept in memory (a 600 DPI color page takes about 140 MB).
const CACHED_SOURCES: usize = 3;

/// What the UI needs to know about an image file before its analysis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageInfo {
    pub size: (u32, u32),
    pub dpi_from_file: Option<Dpi>,
}

/// A texture with the whole image (or a rendered page) in it.
#[derive(Clone)]
pub struct Tex {
    pub handle: egui::TextureHandle,
}

impl Tex {
    pub fn id(&self) -> egui::TextureId {
        self.handle.id()
    }
}

pub fn texture_options() -> TextureOptions {
    TextureOptions {
        mipmap_mode: Some(TextureFilter::Linear),
        ..TextureOptions::LINEAR
    }
}

/// What an image request asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Needs {
    /// A large texture for the main view.
    pub view: bool,
    pub thumb: bool,
    pub analysis: bool,
}

impl Needs {
    pub fn is_empty(self) -> bool {
        !(self.view || self.thumb || self.analysis)
    }

    pub fn union(self, o: Needs) -> Needs {
        Needs {
            view: self.view || o.view,
            thumb: self.thumb || o.thumb,
            analysis: self.analysis || o.analysis,
        }
    }

    pub fn minus(self, o: Needs) -> Needs {
        Needs {
            view: self.view && !o.view,
            thumb: self.thumb && !o.thumb,
            analysis: self.analysis && !o.analysis,
        }
    }
}

/// Analysis generations of the images of a project. A change of settings that invalidates the
/// analysis of an image bumps its generation, so that analyses computed with older settings are
/// recognized, and not even started when still queued.
pub type Generations = Arc<Vec<AtomicU64>>;

pub struct ImageRequest {
    /// Identifies the open project; replies of other epochs are dropped.
    pub epoch: u64,
    pub idx: usize,
    /// The file and page of the image.
    pub input: InputImage,
    pub needs: Needs,
    /// Longest side of the view texture.
    pub view_size: u32,
    /// The project to analyze the image with, and the image's generation in it.
    pub analysis: Option<(Arc<Project>, u64)>,
    pub gens: Generations,
}

pub struct PreviewRequest {
    pub epoch: u64,
    pub id: PageId,
    pub input: InputImage,
    /// The analysis of the image, to know it from another one put in its place.
    pub analysis: ImageAnalysis,
    pub job: RenderJob,
    pub key: u64,
    /// The page without its dewarping, and the curves of the dewarping: to set them by hand.
    pub warped: bool,
}

enum Request {
    Image(ImageRequest),
    Preview(Box<PreviewRequest>),
    Pictures(Box<PicturesRequest>),
}

/// The pictures of a page to make zones of ([`Project::found_picture_zones`]).
pub struct PicturesRequest {
    pub epoch: u64,
    pub id: PageId,
    pub input: InputImage,
    pub project: Arc<Project>,
    pub plan: PagePlan,
}

pub enum Reply {
    Image {
        epoch: u64,
        idx: usize,
        /// What the request asked for (including an analysis it skipped as outdated).
        needs: Needs,
        info: Option<ImageInfo>,
        view: Option<Tex>,
        thumb: Option<Tex>,
        /// The generation the analysis was made for, and the analysis.
        analysis: Option<(u64, Result<ImageAnalysis, String>)>,
        error: Option<String>,
    },
    Preview {
        epoch: u64,
        id: PageId,
        key: u64,
        result: Result<RenderedPreview, String>,
    },
    Batch {
        epoch: u64,
        event: BatchEvent,
    },
    /// The pictures found on a page, as zones.
    Pictures {
        epoch: u64,
        id: PageId,
        result: Result<Vec<PictureZone>, String>,
    },
}

/// What a batch is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Starting,
    Analyzing,
    Writing,
    /// Reading the text of the pages for a PDF (OCR).
    ReadingText,
    MakingPdf,
    Cancelling,
}

impl Phase {
    pub fn title(self) -> &'static str {
        match self {
            Phase::Starting => tr!("Starting"),
            Phase::Analyzing => tr!("Analyzing"),
            Phase::Writing => tr!("Writing"),
            Phase::ReadingText => tr!("Reading the text"),
            Phase::MakingPdf => tr!("Making the PDF"),
            Phase::Cancelling => tr!("Cancelling"),
        }
    }
}

pub enum BatchEvent {
    Analyzed {
        idx: usize,
        generation: u64,
        result: Result<ImageAnalysis, String>,
    },
    Progress {
        done: usize,
        total: usize,
        phase: Phase,
    },
    Finished {
        report: BatchReport,
        cancelled: bool,
        elapsed: Duration,
    },
    /// The end of a PDF export ([`spawn_pdf`]); the error is in words.
    PdfFinished {
        path: PathBuf,
        result: Result<PdfReport, String>,
        cancelled: bool,
        elapsed: Duration,
    },
}

struct Queued {
    prio: u8,
    seq: u64,
    req: Request,
}

#[derive(Default)]
struct Queue {
    items: Vec<Queued>,
    seq: u64,
    shutdown: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    cv: Condvar,
    sources: Mutex<VecDeque<Arc<SourceImage>>>,
    accel: Arc<Accelerator>,
    ctx: egui::Context,
    running: AtomicUsize,
}

pub struct Workers {
    shared: Arc<Shared>,
    tx: Sender<Reply>,
    rx: Receiver<Reply>,
    count: usize,
}

impl Workers {
    pub fn new(ctx: egui::Context, accel: Arc<Accelerator>, count: usize) -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue::default()),
            cv: Condvar::new(),
            sources: Mutex::new(VecDeque::new()),
            accel,
            ctx,
            running: AtomicUsize::new(0),
        });
        let (tx, rx) = channel();
        let count = count.max(1);
        for i in 0..count {
            let shared = shared.clone();
            let tx = tx.clone();
            std::thread::Builder::new()
                .name(format!("worker {i}"))
                .stack_size(16 << 20)
                .spawn(move || worker_loop(&shared, &tx))
                .expect("cannot start a worker thread");
        }
        Self {
            shared,
            tx,
            rx,
            count,
        }
    }

    pub fn accel(&self) -> &Arc<Accelerator> {
        &self.shared.accel
    }

    pub fn count(&self) -> usize {
        self.count
    }

    pub fn sender(&self) -> Sender<Reply> {
        self.tx.clone()
    }

    /// Queues a request for an image; one still queued for the same image is merged into it.
    /// Lower `prio` runs first.
    pub fn submit_image(&self, req: ImageRequest, prio: u8) {
        let mut q = self.shared.queue.lock().unwrap();
        let existing = q.items.iter_mut().find(
            |it| matches!(&it.req, Request::Image(r) if r.idx == req.idx && r.epoch == req.epoch),
        );
        if let Some(it) = existing {
            if let Request::Image(r) = &mut it.req {
                r.needs = r.needs.union(req.needs);
                r.view_size = r.view_size.max(req.view_size);
                if req.analysis.is_some() {
                    r.analysis = req.analysis;
                }
            }
            it.prio = it.prio.min(prio);
        } else {
            q.seq += 1;
            let seq = q.seq;
            q.items.push(Queued {
                prio,
                seq,
                req: Request::Image(req),
            });
        }
        self.shared.cv.notify_one();
    }

    /// Queues an output preview, replacing any other one still queued.
    pub fn submit_pictures(&self, req: PicturesRequest) {
        let mut q = self.shared.queue.lock().unwrap();
        q.seq += 1;
        let seq = q.seq;
        q.items.push(Queued {
            prio: 0,
            seq,
            req: Request::Pictures(Box::new(req)),
        });
        self.shared.cv.notify_one();
    }

    pub fn submit_preview(&self, req: PreviewRequest) {
        let mut q = self.shared.queue.lock().unwrap();
        q.items.retain(|it| !matches!(it.req, Request::Preview(_)));
        q.seq += 1;
        let seq = q.seq;
        q.items.push(Queued {
            prio: 0,
            seq,
            req: Request::Preview(Box::new(req)),
        });
        self.shared.cv.notify_one();
    }

    /// Drops the queued requests and the cached images (another project is opened).
    pub fn clear(&self) {
        self.shared.queue.lock().unwrap().items.clear();
        self.shared.sources.lock().unwrap().clear();
    }

    /// Replies that arrived since the last call.
    pub fn poll(&self) -> Vec<Reply> {
        self.rx.try_iter().collect()
    }

    /// Nothing queued or running.
    pub fn idle(&self) -> bool {
        self.shared.queue.lock().unwrap().items.is_empty()
            && self.shared.running.load(Ordering::SeqCst) == 0
    }

    /// Requests queued or running.
    pub fn backlog(&self) -> usize {
        self.shared.queue.lock().unwrap().items.len() + self.shared.running.load(Ordering::SeqCst)
    }

    pub fn ctx(&self) -> &egui::Context {
        &self.shared.ctx
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        self.shared.queue.lock().unwrap().shutdown = true;
        self.shared.cv.notify_all();
    }
}

fn worker_loop(shared: &Shared, tx: &Sender<Reply>) {
    loop {
        let req = {
            let mut q = shared.queue.lock().unwrap();
            loop {
                if q.shutdown {
                    return;
                }
                let next = (0..q.items.len()).min_by_key(|&i| (q.items[i].prio, q.items[i].seq));
                if let Some(i) = next {
                    shared.running.fetch_add(1, Ordering::SeqCst);
                    break q.items.swap_remove(i).req;
                }
                q = shared.cv.wait(q).unwrap();
            }
        };
        let reply = match req {
            Request::Image(r) => {
                let fallback = Reply::Image {
                    epoch: r.epoch,
                    idx: r.idx,
                    needs: r.needs,
                    info: None,
                    view: None,
                    thumb: None,
                    analysis: None,
                    error: Some(tr!("internal error (see the log)").into()),
                };
                catch_unwind(AssertUnwindSafe(|| run_image(shared, r))).unwrap_or(fallback)
            }
            Request::Pictures(r) => {
                let (epoch, id) = (r.epoch, r.id);
                let result = catch_unwind(AssertUnwindSafe(|| {
                    source(shared, &r.input)
                        .and_then(|src| r.project.found_picture_zones(&shared.accel, &r.plan, &src))
                        .map_err(|e| format!("{e:#}"))
                }))
                .unwrap_or_else(|_| Err(tr!("internal error (see the log)").into()));
                Reply::Pictures { epoch, id, result }
            }
            Request::Preview(r) => {
                let (epoch, id, key) = (r.epoch, r.id, r.key);
                catch_unwind(AssertUnwindSafe(|| run_preview(shared, *r))).unwrap_or(
                    Reply::Preview {
                        epoch,
                        id,
                        key,
                        result: Err(tr!("internal error (see the log)").into()),
                    },
                )
            }
        };
        let _ = tx.send(reply);
        shared.running.fetch_sub(1, Ordering::SeqCst);
        shared.ctx.request_repaint();
    }
}

/// Loads an image, or takes it from the cache.
fn source(shared: &Shared, input: &InputImage) -> anyhow::Result<Arc<SourceImage>> {
    let is = |s: &SourceImage| s.path == input.path && s.page == input.page;
    {
        let mut cache = shared.sources.lock().unwrap();
        if let Some(pos) = cache.iter().position(|s| is(s)) {
            let s = cache.remove(pos).unwrap();
            cache.push_front(s.clone());
            return Ok(s);
        }
    }
    let s = Arc::new(input.load()?);
    let mut cache = shared.sources.lock().unwrap();
    if !cache.iter().any(|c| is(c)) {
        cache.push_front(s.clone());
        cache.truncate(CACHED_SOURCES);
    }
    Ok(s)
}

fn run_image(shared: &Shared, r: ImageRequest) -> Reply {
    let mut info = None;
    let mut view = None;
    let mut thumb = None;
    let mut analysis = None;
    let mut error = None;
    match source(shared, &r.input) {
        Err(e) => error = Some(format!("{e:#}")),
        Ok(src) => {
            info = Some(ImageInfo {
                size: (src.width(), src.height()),
                dpi_from_file: src.dpi_from_file,
            });
            if r.needs.thumb {
                thumb = Some(texture(
                    shared,
                    &src,
                    THUMB_SIZE,
                    format!("thumb {}", r.idx),
                ));
            }
            if r.needs.view {
                view = Some(texture(
                    shared,
                    &src,
                    r.view_size,
                    format!("view {}", r.idx),
                ));
            }
            if r.needs.analysis
                && let Some((project, generation)) = &r.analysis
            {
                let current = r.gens.get(r.idx).map(|g| g.load(Ordering::SeqCst));
                if current == Some(*generation) {
                    let result = project
                        .analyze_source(r.idx, &src, &shared.accel)
                        .map_err(|e| format!("{e:#}"));
                    analysis = Some((*generation, result));
                }
            }
        }
    }
    Reply::Image {
        epoch: r.epoch,
        idx: r.idx,
        needs: r.needs,
        info,
        view,
        thumb,
        analysis,
        error,
    }
}

/// The image shrunk to at most `max_side` pixels, as a texture.
fn texture(shared: &Shared, src: &SourceImage, max_side: u32, name: String) -> Tex {
    let (w, h) = (src.width(), src.height());
    let f = (max_side.max(1) as f64 / w.max(h).max(1) as f64).min(1.0);
    let tw = ((w as f64 * f).round() as u32).max(1);
    let th = ((h as f64 * f).round() as u32).max(1);
    let size = [tw as usize, th as usize];
    let image = match &src.color {
        Some(rgb) => {
            if (tw, th) == (w, h) {
                ColorImage::from_rgb(size, rgb.data())
            } else {
                let to_src = Affine2::scale(w as f64 / tw as f64, h as f64 / th as f64);
                let small = shared.accel.warp_rgb(rgb, &to_src, tw, th, [255; 3]);
                ColorImage::from_rgb(size, small.data())
            }
        }
        None => {
            if (tw, th) == (w, h) {
                ColorImage::from_gray(size, src.gray.data())
            } else {
                ColorImage::from_gray(size, scale_to_gray(&src.gray, tw, th).data())
            }
        }
    };
    Tex {
        handle: shared.ctx.load_texture(name, image, texture_options()),
    }
}

fn run_preview(shared: &Shared, r: PreviewRequest) -> Reply {
    let result = source(shared, &r.input)
        .and_then(|src| {
            r.analysis.check_source(&src)?;
            output::check_memory(&src, &r.job)?;
            let curves = r
                .warped
                .then(|| output::dewarp_curves(&shared.accel, &src, &r.job))
                .flatten();
            let job = if r.warped {
                RenderJob {
                    dewarp: None,
                    ..r.job.clone()
                }
            } else {
                r.job.clone()
            };
            let page = output::render_page(&shared.accel, &src, &job);
            let out = page.image;
            let (w, h) = out.size();
            // A texture larger than the driver takes would end the program.
            let max_side = shared.ctx.input(|i| i.max_texture_side);
            anyhow::ensure!(
                w.max(h) as usize <= max_side,
                "a page of {w}x{h} pixels is too large to be shown"
            );
            let size = [w as usize, h as usize];
            let image = match &out {
                OutputImage::Rgb(c) => ColorImage::from_rgb(size, c.data()),
                other => ColorImage::from_gray(size, other.to_gray().data()),
            };
            let tex = Tex {
                handle: shared.ctx.load_texture("preview", image, texture_options()),
            };
            Ok(RenderedPreview {
                tex,
                image: Arc::new(out),
                colors: page.colors.map(|d| d.colors),
                curves,
                dewarping: page.dewarping.map(Arc::new),
            })
        })
        .map_err(|e| format!("{e:#}"));
    Reply::Preview {
        epoch: r.epoch,
        id: r.id,
        key: r.key,
        result,
    }
}

/// A page rendered for the output stage.
pub struct RenderedPreview {
    pub tex: Tex,
    /// Its pixels, to pick colors from.
    pub image: Arc<OutputImage>,
    /// In the automatic color mode, the colors found on the page.
    pub colors: Option<PageColors>,
    /// The curves of the dewarping, for a page rendered without it.
    pub curves: Option<DewarpCurves>,
    /// The dewarping it was rendered with, to know where it takes the zones.
    pub dewarping: Option<Arc<Dewarping>>,
}

/// The pages a batch writes.
#[derive(Clone, Debug, PartialEq)]
pub enum BatchPages {
    All,
    Only(Vec<PageId>),
    /// The pages whose output files are not up to date ([`Project::output_status`]), found
    /// once the images are analyzed: those of the images not analyzed yet are not known before.
    Changed,
}

/// Processing of the `pages` in the background: the analysis of the images that need it, then
/// the output files, `jobs` images at a time, until done or `cancel` is set.
#[allow(clippy::too_many_arguments)]
pub fn spawn_batch(
    epoch: u64,
    mut project: Project,
    gens: Vec<u64>,
    pages: BatchPages,
    accel: Arc<Accelerator>,
    jobs: usize,
    tx: Sender<Reply>,
    ctx: egui::Context,
    cancel: Arc<AtomicBool>,
) {
    let run = move || {
        let started = Instant::now();
        let send = |event| {
            let _ = tx.send(Reply::Batch { epoch, event });
            ctx.request_repaint();
        };
        let jobs = jobs.max(1);
        let cancelled = || cancel.load(Ordering::SeqCst);
        let mut report = BatchReport::default();

        let todo = project.unanalyzed();
        for (n, chunk) in todo.chunks(jobs).enumerate() {
            if cancelled() {
                break;
            }
            send(BatchEvent::Progress {
                done: n * jobs,
                total: todo.len(),
                phase: Phase::Analyzing,
            });
            let results: Vec<(usize, anyhow::Result<ImageAnalysis>)> = chunk
                .par_iter()
                .map(|&i| {
                    let r = project.images[i]
                        .load()
                        .and_then(|src| project.analyze_source(i, &src, &accel));
                    (i, r)
                })
                .collect();
            for (i, r) in results {
                let generation = gens.get(i).copied().unwrap_or(0);
                match r {
                    Ok(a) => {
                        project.images[i].analysis = Some(a.clone());
                        send(BatchEvent::Analyzed {
                            idx: i,
                            generation,
                            result: Ok(a),
                        });
                    }
                    Err(e) => {
                        let error = format!("{e:#}");
                        report.errors.push(BatchError::new(
                            i,
                            &project.images[i],
                            "analyze",
                            error.clone(),
                        ));
                        send(BatchEvent::Analyzed {
                            idx: i,
                            generation,
                            result: Err(error),
                        });
                    }
                }
            }
        }

        if !cancelled() {
            let files = project.output_files();
            let plans = project.plan().into_iter().filter(|p| match &pages {
                BatchPages::All => true,
                BatchPages::Only(ps) => ps.contains(&p.id),
                BatchPages::Changed => files.status(p).changed(),
            });
            // Consecutive plans of the same image go together.
            let mut groups: Vec<Vec<PagePlan>> = Vec::new();
            for p in plans {
                match groups.last_mut() {
                    Some(g) if g[0].id.image == p.id.image => g.push(p),
                    _ => groups.push(vec![p]),
                }
            }
            let total: usize = groups.iter().map(Vec::len).sum();
            let mut done = 0;
            for chunk in groups.chunks(jobs) {
                if cancelled() {
                    break;
                }
                send(BatchEvent::Progress {
                    done,
                    total,
                    phase: Phase::Writing,
                });
                let plans = chunk.concat();
                let r = project.render_pages(&accel, &plans, jobs);
                report.outputs.extend(r.outputs);
                report.errors.extend(r.errors);
                done += plans.len();
            }
        }
        send(BatchEvent::Finished {
            report,
            cancelled: cancelled(),
            elapsed: started.elapsed(),
        });
    };
    std::thread::Builder::new()
        .name("batch".into())
        .stack_size(16 << 20)
        .spawn(run)
        .expect("cannot start the batch thread");
}

/// Export of the output files of `project` to the PDF file `path` in the background, `jobs`
/// pages at a time, until done or `cancel` is set.
pub fn spawn_pdf(
    epoch: u64,
    project: Project,
    path: PathBuf,
    jobs: usize,
    tx: Sender<Reply>,
    ctx: egui::Context,
    cancel: Arc<AtomicBool>,
) {
    let run = move || {
        let started = Instant::now();
        let send = |event| {
            let _ = tx.send(Reply::Batch { epoch, event });
            ctx.request_repaint();
        };
        let result = project.export_pdf(&path, None, jobs.max(1), &mut |step, done, total| {
            send(BatchEvent::Progress {
                done,
                total,
                phase: match step {
                    PdfStep::Recognizing => Phase::ReadingText,
                    PdfStep::Writing => Phase::MakingPdf,
                },
            });
            !cancel.load(Ordering::SeqCst)
        });
        let cancelled = matches!(&result, Err(e) if e.is::<Cancelled>());
        send(BatchEvent::PdfFinished {
            path,
            result: result.map_err(|e| format!("{e:#}")),
            cancelled,
            elapsed: started.elapsed(),
        });
    };
    std::thread::Builder::new()
        .name("pdf".into())
        .spawn(run)
        .expect("cannot start the PDF thread");
}
