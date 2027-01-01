//! An open project and what the GUI keeps about it: textures, the analyses being computed,
//! the page list, the selection, the output preview and the batch in progress.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use scantailor_core::imageproc::RectF;
use scantailor_core::project::DpiSource;
use scantailor_core::stages::color::PageColors;
use scantailor_core::stages::dewarp::Dewarping;
use scantailor_core::stages::output::RenderJob;
use scantailor_core::{
    AspectOutlier, BatchReport, DewarpCurves, DewarpMode, Dpi, ImageAnalysis, ImageOverrides,
    InputImage, Mode, Orientation, OrientationSource, OutputImage, OutputStatus, PageAnalysis,
    PageId, PageOverrides, PagePlan, PdfReport, PictureShape, ProcessingOptions, Project,
    SplitLayout, SubPage,
};
use serde::{Deserialize, Serialize};

use crate::i18n::{tr, trn};
use crate::stage::Stage;
use crate::view::ViewState;
use crate::worker::{
    self, BatchEvent, BatchPages, Generations, ImageInfo, ImageRequest, Needs, Phase,
    PicturesRequest, PreviewRequest, Reply, Tex, Workers,
};

/// View textures kept at the same time.
const MAX_VIEWS: usize = 4;

#[derive(Default)]
pub struct ImageState {
    pub info: Option<ImageInfo>,
    pub thumb: Option<Tex>,
    pub view: Option<Tex>,
    view_used: u64,
    /// The last analysis of the image. It stays while a new one is computed after a change of
    /// settings, so that the views do not flicker.
    pub display: Option<ImageAnalysis>,
    pending: Needs,
    pending_gen: Option<u64>,
    pub error: Option<String>,
    /// The generation that failed; it is not retried until the settings change.
    failed_gen: Option<u64>,
}

/// Order of the page list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Order {
    #[default]
    File,
    /// Largest deskew angle first.
    Skew,
    /// Least reliable skew detection first.
    Confidence,
    /// Widest content first.
    ContentWidth,
    /// Tallest content first.
    ContentHeight,
}

impl Order {
    pub const ALL: [Order; 5] = [
        Order::File,
        Order::Skew,
        Order::Confidence,
        Order::ContentWidth,
        Order::ContentHeight,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Order::File => tr!("File order"),
            Order::Skew => tr!("Deskew angle"),
            Order::Confidence => tr!("Skew confidence"),
            Order::ContentWidth => tr!("Content width"),
            Order::ContentHeight => tr!("Content height"),
        }
    }
}

/// A way to select entries of the page list at once (`Doc::pick`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    All,
    /// The current entry and those after it in the list.
    Following,
    /// The current entry, the one two rows down, and so on to the end: the odd or the even
    /// pages, depending on where it starts.
    EveryOther,
    /// The entries not selected.
    Invert,
}

pub struct Preview {
    pub id: PageId,
    /// Key of the shown texture (render job and source).
    key: u64,
    pub tex: Option<Tex>,
    /// The pixels of the shown texture.
    pub image: Option<Arc<OutputImage>>,
    /// Resolution of the shown texture.
    pub dpi: u32,
    /// Highest resolution asked for this page so far; zooming out does not lower it.
    dpi_floor: u32,
    pending: Option<u64>,
    pub error: Option<String>,
    /// In the automatic color mode, the colors found on the page shown.
    pub colors: Option<PageColors>,
    /// Shown without its dewarping: the curves it found, to set them by hand.
    pub curves: Option<DewarpCurves>,
    /// The dewarping of the page shown, if it has one.
    pub dewarping: Option<Arc<Dewarping>>,
}

impl Preview {
    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }
}

pub struct Batch {
    pub cancel: Arc<AtomicBool>,
    pub done: usize,
    pub total: usize,
    pub phase: Phase,
    pub started: Instant,
}

/// What a drag with Ctrl held draws on the output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ZoneTool {
    /// An area filled with white (a fill zone).
    #[default]
    Fill,
    /// A picture zone of a mixed page.
    Picture,
    /// An area of a mixed page written in black and white (a picture zone of text).
    Text,
    /// An area whose text OCR does not read (an OCR ignore zone).
    OcrIgnore,
    /// An area whose text OCR reads on its side, its lines going up (an OCR zone).
    OcrUp,
    /// An area whose text OCR reads on its side, its lines going down.
    OcrDown,
}

/// The list of a page that a zone is in ([`PageOverrides`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ZoneList {
    Fill,
    Picture,
    OcrIgnore,
    Ocr,
    BlackWhite,
}

/// The settings of a project that undo and redo bring back: the options, and those of every
/// image and page (not the analyses, which follow them).
#[derive(Clone, PartialEq)]
struct Settings {
    options: ProcessingOptions,
    images: Vec<(ImageOverrides, BTreeMap<SubPage, PageOverrides>)>,
}

/// The most edits undo goes back.
const UNDO_LIMIT: usize = 200;

/// A corner of a zone being dragged: the page, the list of the zone, the zone in it, its corners
/// as moved, and the corner.
pub type ZoneDrag = (PageId, ZoneList, usize, Vec<[f64; 2]>, usize);

/// Values being dragged in the main view, not committed yet.
#[derive(Default)]
pub struct Live {
    pub split: Option<(usize, SplitLayout)>,
    /// The split when the drag of one of its lines started.
    pub split_base: Option<SplitLayout>,
    pub rotation: Option<(PageId, f64)>,
    /// Angle of the page and of the pointer when the rotation drag started.
    pub rotation_origin: Option<(f64, f64)>,
    pub content: Option<(PageId, scantailor_core::imageproc::RectF)>,
    /// The content box when its drag started.
    pub content_base: Option<scantailor_core::imageproc::RectF>,
    /// The curves of the manual dewarping are being set: the page is shown without it.
    pub edit_curves: bool,
    /// A point of a curve being dragged: the page, its curves, the curve (0 top, 1 bottom)
    /// and the point.
    pub curve_drag: Option<(PageId, DewarpCurves, usize, usize)>,
    /// A corner of a zone being dragged.
    pub zone_drag: Option<ZoneDrag>,
    /// A polygon being drawn with clicks: its page and its corners in deskewed page pixels.
    pub polygon: Option<(PageId, Vec<scantailor_core::imageproc::PointF>)>,
    /// The fill zone of a page whose color the next click on the page picks.
    pub eyedropper: Option<(PageId, usize)>,
    /// A zone being drawn: its corners in deskewed page pixels.
    pub fill: Option<(
        PageId,
        scantailor_core::imageproc::PointF,
        scantailor_core::imageproc::PointF,
    )>,
}

pub struct Doc {
    pub epoch: u64,
    pub project: Project,
    /// The project file, once saved or opened.
    pub path: Option<PathBuf>,
    pub dirty: bool,
    pub images: Vec<ImageState>,
    gens: Generations,
    /// The pages, in file order, from the latest analyses (one entry per image not analyzed).
    pub entries: Vec<PageId>,
    pub current: PageId,
    /// Selected pages (in page stages) or images (in image stages, by their first page).
    pub selection: BTreeSet<PageId>,
    pub order: Order,
    /// Bumped by every change of the project.
    changes: u64,
    /// Bumped by changes of the settings (not by new analyses).
    settings_changes: u64,
    snapshot: Option<(u64, Arc<Project>)>,
    plans: Option<(u64, HashMap<PageId, PagePlan>)>,
    pub preview: Option<Preview>,
    pub batch: Option<Batch>,
    pub live: Live,
    /// What a drag with Ctrl held draws on the output: kept from page to page, to mark areas of
    /// the same kind on many.
    pub zone_tool: ZoneTool,
    /// The settings before each edit, the latest last.
    undo: Vec<Settings>,
    /// The settings undone, the latest last.
    redo: Vec<Settings>,
    /// The frame of the latest edit: edits in consecutive frames (a value dragged) are one.
    edited: Option<u64>,
    /// Settings being brought back by undo or redo, which are not edits to remember.
    restoring: bool,
    /// Pages whose pictures are being found, to make zones of them.
    pub finding_pictures: HashSet<PageId>,
    pub view: ViewState,
    /// The status of the output file of each page, and when it was found: the value of
    /// `changes` and of `writes`.
    statuses: Option<(u64, u64, HashMap<PageId, OutputStatus>)>,
    /// Batches finished, to refresh `statuses`.
    writes: u64,
    /// Pages written with ink just outside their content box, the last time.
    pub ink_outside: HashSet<PageId>,
    /// Rows of the page list on screen.
    pub visible: std::ops::Range<usize>,
    pub scroll_to_current: bool,
    /// Analyze every image, even with background analysis turned off.
    pub analyze_all: bool,
    pub last_report: Option<(BatchReport, bool, Duration)>,
    /// The end of the last PDF export, not shown yet.
    pub last_pdf: Option<PdfDone>,
    frame: u64,
}

/// How a PDF export ended.
pub struct PdfDone {
    pub path: PathBuf,
    pub result: Result<PdfReport, String>,
    pub cancelled: bool,
    pub elapsed: Duration,
}

pub fn hash_of(v: &impl Hash) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

impl Doc {
    pub fn new(project: Project, path: Option<PathBuf>, epoch: u64) -> Self {
        let images = project
            .images
            .iter()
            .map(|img| ImageState {
                info: img.analysis.as_ref().map(|a| ImageInfo {
                    size: (a.width, a.height),
                    dpi_from_file: (a.dpi_source == DpiSource::File).then_some(a.dpi),
                }),
                display: img.analysis.clone(),
                ..Default::default()
            })
            .collect();
        let gens = Arc::new(
            (0..project.images.len())
                .map(|_| AtomicU64::new(0))
                .collect(),
        );
        let mut doc = Self {
            epoch,
            project,
            path,
            dirty: false,
            images,
            gens,
            entries: Vec::new(),
            current: PageId {
                image: 0,
                sub: SubPage::Single,
            },
            selection: BTreeSet::new(),
            order: Order::File,
            changes: 0,
            settings_changes: 0,
            snapshot: None,
            plans: None,
            preview: None,
            batch: None,
            live: Live::default(),
            zone_tool: ZoneTool::default(),
            undo: Vec::new(),
            redo: Vec::new(),
            edited: None,
            restoring: false,
            finding_pictures: HashSet::new(),
            view: ViewState::default(),
            statuses: None,
            writes: 0,
            ink_outside: HashSet::new(),
            visible: 0..0,
            scroll_to_current: true,
            analyze_all: false,
            last_report: None,
            last_pdf: None,
            frame: 0,
        };
        doc.rebuild_entries();
        doc
    }

    pub fn name(&self) -> String {
        match &self.path {
            Some(p) => p
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.display().to_string()),
            None => tr!("Untitled").into(),
        }
    }

    pub fn save(&mut self, path: &Path) -> anyhow::Result<()> {
        self.project.save(path)?;
        self.path = Some(path.to_path_buf());
        self.dirty = false;
        Ok(())
    }

    fn generation(&self, idx: usize) -> u64 {
        self.gens[idx].load(Ordering::SeqCst)
    }

    /// The analysis of image `idx` will be different: drop the one being computed.
    fn bump(&mut self, idx: usize) {
        self.gens[idx].fetch_add(1, Ordering::SeqCst);
        let st = &mut self.images[idx];
        st.failed_gen = None;
        st.error = None;
    }

    /// Adds the images of `inputs` after the others, leaving out those the project has already
    /// ([`Project::add_images`]); they are analyzed as the others are. Returns how many it added,
    /// and makes the first of them the current page.
    pub fn add_images(&mut self, inputs: &[InputImage]) -> usize {
        let before = self.project.images.len();
        let added = self.project.add_images(inputs);
        if added == 0 {
            return 0;
        }
        // The workers keep the generations they were given: the old ones still count for them.
        self.gens = Arc::new(
            self.gens
                .iter()
                .map(|g| AtomicU64::new(g.load(Ordering::SeqCst)))
                .chain((0..added).map(|_| AtomicU64::new(0)))
                .collect(),
        );
        self.images
            .extend((0..added).map(|_| ImageState::default()));
        self.rebuild_entries();
        self.current = PageId {
            image: before,
            sub: SubPage::Single,
        };
        self.selection.clear();
        self.scroll_to_current = true;
        self.changed();
        added
    }

    fn changed(&mut self) {
        self.changes += 1;
        self.settings_changes += 1;
        self.dirty = true;
    }

    // ---- edits ------------------------------------------------------------------------------

    fn settings(&self) -> Settings {
        Settings {
            options: self.project.options.clone(),
            images: self
                .project
                .images
                .iter()
                .map(|i| (i.overrides.clone(), i.pages.clone()))
                .collect(),
        }
    }

    /// Keeps the settings before an edit, for undo. The edits of one frame, or of frames in a
    /// row (a value dragged, a drag of the view), are undone together.
    fn remember(&mut self) {
        if self.restoring {
            return;
        }
        let together = self
            .edited
            .is_some_and(|f| f == self.frame || f + 1 == self.frame);
        self.edited = Some(self.frame);
        if together {
            return;
        }
        let s = self.settings();
        self.undo.push(s);
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Skips frames, as the window would between two clicks.
    #[cfg(test)]
    pub fn skip_frames(&mut self, n: u64) {
        self.frame += n;
    }

    /// The next edit goes in the step of undo of the last one, as long after it as it is: what is
    /// typed in a field is undone together.
    pub fn keep_editing(&mut self) {
        if self.edited.is_some() {
            self.edited = Some(self.frame);
        }
    }

    /// Later edits are a step of undo of their own, even in the next frame.
    fn end_edit(&mut self) {
        self.edited = None;
    }

    /// Finds the pictures of page `id`, to make zones of them (when the reply comes).
    pub fn find_pictures(&mut self, workers: &Workers, id: PageId) {
        let Some(plan) = self.plan(id) else {
            return;
        };
        if !self.finding_pictures.insert(id) {
            return;
        }
        let project = self.snapshot();
        workers.submit_pictures(PicturesRequest {
            epoch: self.epoch,
            id,
            input: self.project.images[id.image].input(),
            project,
            plan,
        });
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Takes the settings back to before the latest edit.
    pub fn undo(&mut self) {
        if let Some(s) = self.undo.pop() {
            let now = self.settings();
            self.redo.push(now);
            self.restore(s);
        }
    }

    /// Makes again the latest edit undone.
    pub fn redo(&mut self) {
        if let Some(s) = self.redo.pop() {
            let now = self.settings();
            self.undo.push(now);
            self.restore(s);
        }
    }

    /// Brings back the settings `s`. The images added since keep theirs: undo does not take
    /// them away.
    fn restore(&mut self, s: Settings) {
        if s.images.len() > self.project.images.len() {
            return;
        }
        self.restoring = true;
        self.edited = None;
        self.live.split = None;
        self.live.rotation = None;
        self.live.content = None;
        self.live.fill = None;
        self.live.zone_drag = None;
        self.live.polygon = None;
        self.live.eyedropper = None;
        self.live.curve_drag = None;
        let options = s.options;
        self.set_options(|o| *o = options);
        for (i, (overrides, pages)) in s.images.into_iter().enumerate() {
            self.update_image(i, |o| *o = overrides);
            let subs: BTreeSet<SubPage> = self.project.images[i]
                .pages
                .keys()
                .chain(pages.keys())
                .copied()
                .collect();
            for sub in subs {
                let po = pages.get(&sub).cloned().unwrap_or_default();
                self.update_page(PageId { image: i, sub }, |o| *o = po);
            }
            // As it was: no entry for a page that had none.
            self.project.images[i]
                .pages
                .retain(|sub, o| pages.contains_key(sub) || *o != PageOverrides::default());
        }
        self.restoring = false;
    }

    pub fn set_options(&mut self, f: impl FnOnce(&mut ProcessingOptions)) {
        let mut o = self.project.options.clone();
        f(&mut o);
        if o == self.project.options {
            return;
        }
        self.remember();
        let analysis = self.project.options.analysis_differs(&o);
        self.project.set_options(o);
        if analysis {
            for i in 0..self.images.len() {
                self.bump(i);
            }
        }
        self.changed();
    }

    pub fn update_image(&mut self, idx: usize, f: impl FnOnce(&mut ImageOverrides)) {
        let Some(img) = self.project.images.get(idx) else {
            return;
        };
        let mut o = img.overrides.clone();
        f(&mut o);
        if o == img.overrides {
            return;
        }
        self.remember();
        let _ = self.project.set_image_overrides(idx, o);
        self.bump(idx);
        self.changed();
    }

    pub fn update_page(&mut self, id: PageId, f: impl FnOnce(&mut PageOverrides)) {
        if id.image >= self.images.len() {
            return;
        }
        let old = self.project.page_overrides(id);
        let mut o = old.clone();
        f(&mut o);
        if o == old {
            return;
        }
        self.remember();
        let _ = self.project.set_page_overrides(id, o.clone());
        if old.rotation != o.rotation
            || old.content_box != o.content_box
            || old.blank != o.blank
            || old.full_page != o.full_page
        {
            self.bump(id.image);
            // A manual content box is applied in place: show it at once.
            if let Some(a) = &self.project.images[id.image].analysis {
                self.images[id.image].display = Some(a.clone());
            }
        }
        self.changed();
    }

    /// [`Doc::update_page`] for every page: those of the list, and those that have settings of
    /// their own while their image is not analyzed yet, or is split in another way.
    pub fn update_all_pages(&mut self, f: impl Fn(&mut PageOverrides)) {
        let mut pages: BTreeSet<PageId> = self.entries.iter().copied().collect();
        for (image, img) in self.project.images.iter().enumerate() {
            pages.extend(img.pages.keys().map(|&sub| PageId { image, sub }));
        }
        for p in pages {
            self.update_page(p, &f);
        }
    }

    /// Deskews page `id` by its text again. An angle set for all pages leaves none automatic, so
    /// the others keep it as one of their own.
    pub fn deskew_by_text(&mut self, id: PageId) {
        let deskew = self.project.options.deskew;
        if deskew.mode == Mode::Manual {
            self.set_options(|o| o.deskew.mode = Mode::Auto);
            // Whatever the pages of an image are, now or once it is split in another way.
            for image in 0..self.images.len() {
                for sub in [SubPage::Single, SubPage::Left, SubPage::Right] {
                    self.update_page(PageId { image, sub }, |o| {
                        o.rotation.get_or_insert(deskew.angle);
                    });
                }
            }
        }
        self.update_page(id, |o| o.rotation = None);
    }

    // ---- what to show -------------------------------------------------------------------------

    pub fn rebuild_entries(&mut self) {
        let mut entries = Vec::new();
        for (i, st) in self.images.iter().enumerate() {
            match &st.display {
                Some(a) if !a.pages.is_empty() => entries.extend(a.pages.iter().map(|p| PageId {
                    image: i,
                    sub: p.sub,
                })),
                _ => entries.push(PageId {
                    image: i,
                    sub: SubPage::Single,
                }),
            }
        }
        self.entries = entries;
        if !self.entries.contains(&self.current) {
            let image = self.current.image;
            self.current = self
                .entries
                .iter()
                .copied()
                .find(|e| e.image == image)
                .or_else(|| self.entries.first().copied())
                .unwrap_or(PageId {
                    image: 0,
                    sub: SubPage::Single,
                });
        }
        let entries = &self.entries;
        self.selection.retain(|p| entries.contains(p));
    }

    /// The list shown for `stage`: images or pages, in the chosen order.
    pub fn list(&self, stage: Stage) -> Vec<PageId> {
        if stage.per_image() {
            let mut seen = HashSet::new();
            return self
                .entries
                .iter()
                .copied()
                .filter(|e| seen.insert(e.image))
                .collect();
        }
        let mut v = self.entries.clone();
        let page = |id: &PageId| self.display_page(*id);
        let key = |id: &PageId| -> f64 {
            let Some(p) = page(id) else {
                return f64::NEG_INFINITY;
            };
            match self.order {
                Order::File => 0.0,
                Order::Skew => p.rotation.abs(),
                Order::Confidence => -p.skew.map_or(f64::INFINITY, |s| s.confidence),
                Order::ContentWidth => p.content_box.map_or(0.0, |r| r.w),
                Order::ContentHeight => p.content_box.map_or(0.0, |r| r.h),
            }
        };
        if self.order != Order::File {
            v.sort_by(|a, b| key(b).total_cmp(&key(a)));
        }
        v
    }

    /// The entry of `list` that stands for the current page.
    pub fn current_in(&self, list: &[PageId], stage: Stage) -> Option<usize> {
        if stage.per_image() {
            list.iter().position(|e| e.image == self.current.image)
        } else {
            list.iter().position(|e| *e == self.current)
        }
    }

    /// Makes `entry` (of the list of `stage`) the current page.
    pub fn select(&mut self, entry: PageId, stage: Stage) {
        let target = if stage.per_image() && entry.image == self.current.image {
            self.current
        } else {
            entry
        };
        if target != self.current {
            self.current = target;
            self.live = Live::default();
        }
        self.scroll_to_current = true;
    }

    /// Moves `delta` entries in the list of `stage`.
    pub fn step(&mut self, delta: isize, stage: Stage) {
        let list = self.list(stage);
        if list.is_empty() {
            return;
        }
        let i = self.current_in(&list, stage).unwrap_or(0) as isize;
        let j = (i + delta).clamp(0, list.len() as isize - 1) as usize;
        self.select(list[j], stage);
        self.selection.clear();
    }

    /// Selects entries of the list of `stage` at once, from the current one, to apply its
    /// settings to them with "Apply to N selected".
    pub fn pick(&mut self, pick: Pick, stage: Stage) {
        let list = self.list(stage);
        if list.is_empty() {
            return;
        }
        let c = self.current_in(&list, stage).unwrap_or(0);
        self.selection = match pick {
            Pick::All => list.iter().copied().collect(),
            Pick::Following => list[c..].iter().copied().collect(),
            Pick::EveryOther => list[c..].iter().step_by(2).copied().collect(),
            Pick::Invert => {
                // Nothing selected stands for the current entry alone.
                let mut selected = self.selection.clone();
                if selected.is_empty() {
                    selected.insert(list[c]);
                }
                list.iter()
                    .copied()
                    .filter(|e| !selected.contains(e))
                    .collect()
            }
        };
    }

    /// The images whose proportions differ from those of most images, among those whose size
    /// is known, with their current orientation.
    pub fn aspect_outliers(&self) -> Vec<AspectOutlier> {
        scantailor_core::aspect_outliers(self.images.iter().enumerate().filter_map(|(i, st)| {
            let info = st.info.as_ref()?;
            let g = self
                .project
                .image_geometry(i, info.size, info.dpi_from_file)
                .ok()?;
            let known = self.project.orientation_of(i).1 != OrientationSource::Settings;
            Some((i, g.aspect(), known))
        }))
    }

    /// Whether the text of image `idx` looks upside down with too little of it to turn the image
    /// for it, by its last analysis. Not once its orientation is set, which settles it.
    pub fn maybe_upside_down(&self, idx: usize) -> bool {
        let analysis = self.images.get(idx).and_then(|s| s.display.as_ref());
        analysis.is_some_and(|a| a.maybe_upside_down)
            && self.project.options.detect_orientation
            && self.project.orientation_of(idx) == (Orientation::None, OrientationSource::Settings)
    }

    pub fn display_page(&self, id: PageId) -> Option<&PageAnalysis> {
        self.images.get(id.image)?.display.as_ref()?.page(id.sub)
    }

    /// The content box of a whole page, as with the content detection off: only the paper when
    /// a dark border (the background of the scanner) surrounds it, as the border is not part of
    /// the page, and the deskewed page otherwise.
    pub fn whole_page(&self, id: PageId) -> Option<RectF> {
        let p = self.display_page(id)?;
        Some(
            p.paper_box
                .unwrap_or(RectF::new(0.0, 0.0, p.page_size[0], p.page_size[1])),
        )
    }

    /// The rotation of a page as shown: being dragged, set by hand, or from the analysis.
    pub fn rotation_of(&self, id: PageId) -> Option<f64> {
        if let Some((p, a)) = self.live.rotation
            && p == id
        {
            return Some(a);
        }
        self.committed_rotation(id)
    }

    pub fn committed_rotation(&self, id: PageId) -> Option<f64> {
        let deskew = &self.project.options.deskew;
        self.project
            .page_overrides(id)
            .rotation
            .or((deskew.mode == Mode::Manual).then_some(deskew.angle))
            .or_else(|| self.display_page(id).map(|p| p.rotation))
    }

    pub fn split_of(&self, idx: usize) -> Option<SplitLayout> {
        if let Some((i, s)) = self.live.split
            && i == idx
        {
            return Some(s);
        }
        let img = self.project.images.get(idx)?;
        if let Some(s) = img.overrides.split {
            return Some(s);
        }
        let a = self.images[idx].display.as_ref()?;
        // After a change of orientation the old split means nothing.
        (a.orientation == self.project.orientation_of(idx).0).then_some(a.split)
    }

    pub fn is_analyzed(&self, idx: usize) -> bool {
        self.project
            .images
            .get(idx)
            .is_some_and(|i| i.analysis.is_some())
    }

    pub fn analyzed_count(&self) -> usize {
        self.project
            .images
            .iter()
            .filter(|i| i.analysis.is_some())
            .count()
    }

    /// Whether image `idx` waits for something from the workers.
    pub fn is_busy(&self, idx: usize) -> bool {
        self.images.get(idx).is_some_and(|s| !s.pending.is_empty())
    }

    pub fn plans(&mut self) -> &HashMap<PageId, PagePlan> {
        if self.plans.as_ref().is_none_or(|(c, _)| *c != self.changes) {
            let plans = self.project.plan().into_iter().map(|p| (p.id, p)).collect();
            self.plans = Some((self.changes, plans));
        }
        &self.plans.as_ref().unwrap().1
    }

    pub fn plan(&mut self, id: PageId) -> Option<PagePlan> {
        self.plans().get(&id).cloned()
    }

    /// Whether the output file of page `id` is the one its current settings give.
    pub fn output_status(&mut self, id: PageId) -> OutputStatus {
        let key = (self.changes, self.writes);
        if self
            .statuses
            .as_ref()
            .is_none_or(|(c, w, _)| (*c, *w) != key)
        {
            let plans: Vec<PagePlan> = self.plans().values().cloned().collect();
            let files = self.project.output_files();
            let map = plans
                .iter()
                .map(|plan| (plan.id, files.status(plan)))
                .collect();
            self.statuses = Some((key.0, key.1, map));
        }
        let map = &self.statuses.as_ref().unwrap().2;
        map.get(&id).copied().unwrap_or(OutputStatus::NotWritten)
    }

    /// Looks at the output files again when their statuses are next asked for: they may have
    /// been deleted or changed outside the program.
    pub fn refresh_statuses(&mut self) {
        self.statuses = None;
    }

    /// Sets the folder the output files are written to.
    pub fn set_output_dir(&mut self, dir: PathBuf) {
        if dir == self.project.output_dir {
            return;
        }
        self.project.output_dir = dir;
        // The statuses are those of the files of the old folder.
        self.refresh_statuses();
        self.dirty = true;
    }

    /// The pages whose output files are not up to date, in the order of the list. The pages of
    /// the images not analyzed yet are not known.
    pub fn changed_pages(&mut self) -> Vec<PageId> {
        let entries = self.entries.clone();
        entries
            .into_iter()
            .filter(|&id| self.plans().contains_key(&id) && self.output_status(id).changed())
            .collect()
    }

    // ---- background work -------------------------------------------------------------------

    fn snapshot(&mut self) -> Arc<Project> {
        match &self.snapshot {
            Some((c, p)) if *c == self.settings_changes => p.clone(),
            _ => {
                let p = Arc::new(self.project.clone());
                self.snapshot = Some((self.settings_changes, p.clone()));
                p
            }
        }
    }

    /// Asks the workers for what image `idx` lacks of `wanted`. Returns whether it asked.
    fn want(
        &mut self,
        workers: &Workers,
        idx: usize,
        wanted: Needs,
        prio: u8,
        view_size: u32,
    ) -> bool {
        if idx >= self.images.len() {
            return false;
        }
        let generation = self.generation(idx);
        let analyzed = self.is_analyzed(idx);
        let st = &self.images[idx];
        if st.failed_gen == Some(generation) {
            return false;
        }
        let w = Needs {
            view: wanted.view && st.view.is_none(),
            thumb: wanted.thumb && st.thumb.is_none(),
            analysis: wanted.analysis && !analyzed,
        };
        let mut missing = w.minus(st.pending);
        if w.analysis && st.pending.analysis && st.pending_gen != Some(generation) {
            missing.analysis = true;
        }
        if missing.is_empty() {
            return false;
        }
        let analysis = missing.analysis.then(|| (self.snapshot(), generation));
        workers.submit_image(
            ImageRequest {
                epoch: self.epoch,
                idx,
                input: self.project.images[idx].input(),
                needs: missing,
                view_size,
                analysis,
                gens: self.gens.clone(),
            },
            prio,
        );
        let st = &mut self.images[idx];
        st.pending = st.pending.union(missing);
        if missing.analysis {
            st.pending_gen = Some(generation);
        }
        true
    }

    /// Asks for the textures and analyses needed now: the current image first, then the
    /// images in the visible part of the page list, then (with `background`) all the others.
    pub fn schedule(&mut self, workers: &Workers, stage: Stage, background: bool, view_size: u32) {
        self.frame += 1;
        let analysis = !stage.per_image() || stage == Stage::Split;
        let cur = self.current.image;
        if let Some(st) = self.images.get_mut(cur) {
            st.view_used = self.frame;
        }
        self.want(
            workers,
            cur,
            Needs {
                view: true,
                thumb: true,
                analysis,
            },
            0,
            view_size,
        );
        let list = self.list(stage);
        let visible: Vec<usize> = list
            .get(self.visible.start.min(list.len())..self.visible.end.min(list.len()))
            .unwrap_or(&[])
            .iter()
            .map(|e| e.image)
            .collect();
        for idx in visible {
            self.want(
                workers,
                idx,
                Needs {
                    view: false,
                    thumb: true,
                    analysis,
                },
                1,
                view_size,
            );
        }
        if background || self.analyze_all {
            let budget = workers.count() * 2;
            for idx in 0..self.images.len() {
                if workers.backlog() >= budget {
                    break;
                }
                self.want(
                    workers,
                    idx,
                    Needs {
                        view: false,
                        thumb: true,
                        analysis: true,
                    },
                    2,
                    view_size,
                );
            }
        }
        if self.analyze_all && self.analyzed_count() == self.images.len() {
            self.analyze_all = false;
        }
    }

    /// Whether the current page and the visible part of the list have everything they need.
    pub fn settled(&self, stage: Stage) -> bool {
        let cur = self.current.image;
        let list = self.list(stage);
        let visible = list
            .get(self.visible.start.min(list.len())..self.visible.end.min(list.len()))
            .unwrap_or(&[]);
        let ok = |idx: usize| {
            self.images.get(idx).is_none_or(|s| {
                s.pending.is_empty()
                    && (s.failed_gen.is_some()
                        || (s.thumb.is_some()
                            && (stage == Stage::Orientation || self.is_analyzed(idx))))
            })
        };
        ok(cur)
            && self
                .images
                .get(cur)
                .is_none_or(|s| s.view.is_some() || s.failed_gen.is_some())
            && visible.iter().all(|e| ok(e.image))
            && (stage != Stage::Output
                || self
                    .preview
                    .as_ref()
                    .is_some_and(|p| p.pending.is_none() && (p.tex.is_some() || p.error.is_some())))
    }

    /// Asks for an output preview of the current page at `dpi` or more, or at the highest
    /// resolution at which its sides have no more than `max_side` pixels, as many as a texture
    /// may have.
    pub fn schedule_preview(&mut self, workers: &Workers, dpi: u32, max_side: u32) {
        let id = self.current;
        let Some(plan) = self.plan(id) else {
            return;
        };
        if self.preview.as_ref().is_none_or(|p| p.id != id) {
            self.preview = Some(Preview {
                id,
                key: 0,
                tex: None,
                image: None,
                dpi: 0,
                dpi_floor: 0,
                pending: None,
                error: None,
                colors: None,
                curves: None,
                dewarping: None,
            });
        }
        const LOWEST: u32 = 10;
        let out = self.project.options.output.dpi;
        let floor = self.preview.as_ref().map_or(0, |p| p.dpi_floor);
        let mut floor = floor.max(dpi).min(out.max());
        let job = loop {
            let f = floor as f64 / out.max() as f64;
            let dpi = Dpi::new(
                ((out.x as f64 * f).round() as u32).max(LOWEST),
                ((out.y as f64 * f).round() as u32).max(LOWEST),
            );
            let Ok(job) = self.project.render_job(&plan, Some(dpi)) else {
                return;
            };
            let side = job.size.0.max(job.size.1);
            if side <= max_side || floor <= LOWEST {
                break job;
            }
            let fits = floor as f64 * max_side as f64 / side as f64;
            floor = (fits as u32).clamp(LOWEST, floor - 1);
        };
        self.preview.as_mut().unwrap().dpi_floor = floor;
        let image = &self.project.images[id.image];
        let Some(analysis) = image.analysis.clone() else {
            return;
        };
        let input = image.input();
        // Setting the curves by hand: the page without its dewarping, which they do not change.
        let warped = self.live.edit_curves
            && job
                .dewarp
                .as_ref()
                .is_some_and(|d| d.mode == DewarpMode::Manual);
        let key = if warped {
            let plain = RenderJob {
                dewarp: None,
                ..job.clone()
            };
            hash_of(&format!("{input:?}{plain:?}warped"))
        } else {
            hash_of(&format!("{input:?}{job:?}"))
        };
        let p = self.preview.as_mut().unwrap();
        if p.key == key || p.pending.is_some() {
            return;
        }
        p.pending = Some(key);
        workers.submit_preview(PreviewRequest {
            epoch: self.epoch,
            id,
            input,
            analysis,
            job,
            key,
            warped,
        });
    }

    fn evict_views(&mut self) {
        let cur = self.current.image;
        loop {
            let with_view: Vec<usize> = (0..self.images.len())
                .filter(|&i| self.images[i].view.is_some())
                .collect();
            if with_view.len() <= MAX_VIEWS {
                break;
            }
            let Some(&oldest) = with_view
                .iter()
                .filter(|&&i| i != cur)
                .min_by_key(|&&i| self.images[i].view_used)
            else {
                break;
            };
            self.images[oldest].view = None;
        }
    }

    /// Drops the analysis of image `idx` when it is that of an image of another size than
    /// `size`, that of the file now: it is analyzed again.
    fn drop_analysis_of_another(&mut self, idx: usize, size: (u32, u32)) {
        let image = &mut self.project.images[idx];
        if let Some(a) = &image.analysis
            && (a.width, a.height) != size
        {
            log::warn!(
                "{}: the image has another size than when it was analyzed: it is analyzed again",
                image.name()
            );
            image.drop_analysis();
            self.bump(idx);
            self.changes += 1;
        }
    }

    fn accept_analysis(
        &mut self,
        idx: usize,
        generation: u64,
        result: Result<ImageAnalysis, String>,
    ) -> Option<String> {
        if idx >= self.images.len() || generation != self.generation(idx) || self.is_analyzed(idx) {
            return None;
        }
        match result {
            Ok(a) => {
                self.project.images[idx].analysis = Some(a.clone());
                let st = &mut self.images[idx];
                if st.info.is_none() {
                    st.info = Some(ImageInfo {
                        size: (a.width, a.height),
                        dpi_from_file: (a.dpi_source == DpiSource::File).then_some(a.dpi),
                    });
                }
                st.display = Some(a);
                st.error = None;
                self.changes += 1;
                self.rebuild_entries();
                None
            }
            Err(e) => {
                let st = &mut self.images[idx];
                st.error = Some(e.clone());
                st.failed_gen = Some(generation);
                Some(format!("{}: {e}", self.project.images[idx].name()))
            }
        }
    }

    /// Takes a reply of the workers; returns an error message for the log, if any.
    pub fn on_reply(&mut self, reply: Reply) -> Option<String> {
        match reply {
            Reply::Image {
                epoch,
                idx,
                needs,
                info,
                view,
                thumb,
                analysis,
                error,
            } => {
                if epoch != self.epoch || idx >= self.images.len() {
                    return None;
                }
                let generation = self.generation(idx);
                let st = &mut self.images[idx];
                st.pending = st.pending.minus(needs);
                if needs.analysis {
                    st.pending_gen = None;
                }
                if let Some(info) = info {
                    if st.info.is_some_and(|i| i.size != info.size) {
                        // They show another image.
                        st.thumb = None;
                        st.view = None;
                    }
                    st.info = Some(info);
                    self.drop_analysis_of_another(idx, info.size);
                }
                let st = &mut self.images[idx];
                if thumb.is_some() {
                    st.thumb = thumb;
                }
                if view.is_some() {
                    st.view = view;
                    st.view_used = self.frame;
                    self.evict_views();
                }
                if let Some(e) = error {
                    let st = &mut self.images[idx];
                    st.error = Some(e.clone());
                    st.failed_gen = Some(generation);
                    return Some(e);
                }
                let (generation, result) = analysis?;
                self.accept_analysis(idx, generation, result)
            }
            Reply::Preview {
                epoch,
                id,
                key,
                result,
            } => {
                if epoch != self.epoch {
                    return None;
                }
                let p = self.preview.as_mut()?;
                if p.pending == Some(key) {
                    p.pending = None;
                }
                if p.id != id {
                    return None;
                }
                match result {
                    Ok(rendered) => {
                        p.key = key;
                        p.dpi = p.dpi_floor;
                        p.tex = Some(rendered.tex);
                        p.image = Some(rendered.image);
                        p.error = None;
                        p.colors = rendered.colors;
                        p.curves = rendered.curves;
                        p.dewarping = rendered.dewarping;
                        None
                    }
                    Err(e) => {
                        p.key = key;
                        p.error = Some(e.clone());
                        Some(e)
                    }
                }
            }
            Reply::Pictures { epoch, id, result } => {
                if epoch != self.epoch {
                    return None;
                }
                self.finding_pictures.remove(&id);
                match result {
                    Ok(zones) => {
                        self.end_edit();
                        // The pictures found become zones, and are not looked for any more.
                        self.update_page(id, |o| {
                            o.picture_zones.extend(zones);
                            o.picture_shape = Some(PictureShape::Off);
                        });
                        None
                    }
                    Err(e) => Some(e),
                }
            }
            Reply::Batch { epoch, event } => {
                if epoch != self.epoch {
                    return None;
                }
                match event {
                    BatchEvent::Analyzed {
                        idx,
                        generation,
                        result,
                    } => self.accept_analysis(idx, generation, result),
                    BatchEvent::Progress { done, total, phase } => {
                        if let Some(b) = &mut self.batch {
                            b.done = done;
                            b.total = total;
                            if !b.cancel.load(Ordering::SeqCst) {
                                b.phase = phase;
                            }
                        }
                        None
                    }
                    BatchEvent::Finished {
                        report,
                        cancelled,
                        elapsed,
                    } => {
                        self.batch = None;
                        self.writes += 1;
                        if !report.outputs.is_empty() {
                            self.project.record_outputs(&report.outputs);
                            self.dirty = true;
                        }
                        for o in &report.outputs {
                            if o.ink_outside.sides().is_empty() {
                                self.ink_outside.remove(&o.page);
                            } else {
                                self.ink_outside.insert(o.page);
                            }
                        }
                        let msg = (!report.errors.is_empty()).then(|| {
                            trn!(
                                "{n} page or image failed",
                                "{n} pages or images failed",
                                report.errors.len()
                            )
                        });
                        self.last_report = Some((report, cancelled, elapsed));
                        msg
                    }
                    BatchEvent::PdfFinished {
                        path,
                        result,
                        cancelled,
                        elapsed,
                    } => {
                        self.batch = None;
                        self.last_pdf = Some(PdfDone {
                            path,
                            result,
                            cancelled,
                            elapsed,
                        });
                        None
                    }
                }
            }
        }
    }

    /// The workers were replaced: what was asked of the old ones will not come.
    pub fn reset_pending(&mut self) {
        for st in &mut self.images {
            st.pending = Needs::default();
            st.pending_gen = None;
        }
        if let Some(p) = &mut self.preview {
            p.pending = None;
            p.key = 0;
        }
    }

    /// Writes the output of `pages` in the background.
    pub fn start_batch(&mut self, workers: &Workers, pages: BatchPages, jobs: usize) {
        if self.batch.is_some() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let gens = self.gens.iter().map(|g| g.load(Ordering::SeqCst)).collect();
        worker::spawn_batch(
            self.epoch,
            self.project.clone(),
            gens,
            pages,
            workers.accel().clone(),
            jobs,
            workers.sender(),
            workers.ctx().clone(),
            cancel.clone(),
        );
        self.batch = Some(Batch {
            cancel,
            done: 0,
            total: 0,
            phase: Phase::Starting,
            started: Instant::now(),
        });
    }

    /// Puts the output files of the pages in the PDF file `path`, in the background.
    pub fn start_pdf(&mut self, workers: &Workers, path: PathBuf, jobs: usize) {
        if self.batch.is_some() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        worker::spawn_pdf(
            self.epoch,
            self.project.clone(),
            path,
            jobs,
            workers.sender(),
            workers.ctx().clone(),
            cancel.clone(),
        );
        self.batch = Some(Batch {
            cancel,
            done: 0,
            total: 0,
            phase: Phase::MakingPdf,
            started: Instant::now(),
        });
    }

    pub fn cancel_batch(&mut self) {
        if let Some(b) = &mut self.batch {
            b.cancel.store(true, Ordering::SeqCst);
            b.phase = Phase::Cancelling;
        }
    }
}
