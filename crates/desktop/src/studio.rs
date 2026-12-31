use crate::{
    i18n::{Language, Message, Text},
    icons::Glyph,
    studio_worker::{self, Preview},
    ui::{self, ScrollPageDown, ScrollPageUp, ACCENT, BORDER, MUTED, SURFACE, TEXT, TINT},
};
use anyhow::{ensure, Context as _, Result};
use gpui::{prelude::*, *};
use gpui_component::{
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState, RopeExt},
    scroll::{ScrollableElement, ScrollbarAxis},
    ActiveTheme, Disableable, IconName, Selectable, Sizable,
};
use labelize_printer::{
    preview_images::{self, PreviewCache, PreviewImages, PreviewKey},
    preview_queue::{PreviewError, PreviewQueue, PreviewState},
    session::{self, Draft},
};
use labelize_printer_core::{
    approval::Consent,
    design::{
        Alignment, Background, DesignDocument, DesignObject, HorizontalAlign, ImageFit, LayerOrder,
        LineDirection, MatrixShape, ObjectKind, QrEcc, TemplateEncoding, TemplateLanguage,
        TextFont, VerticalAlign,
    },
    document::{self, DocumentKind},
    engine::protocol::{MediaSource, PaperMode},
    paths::atomic_write,
    AppPaths, OutputFormat, RenderMode, Settings,
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

#[path = "studio_properties.rs"]
mod properties;
#[path = "studio_record.rs"]
mod record;
#[path = "studio_template.rs"]
mod template;
use record::RecordEditor;

#[derive(Clone, Copy)]
struct ObjectDrag {
    origin: Point<Pixels>,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    resize: bool,
}

/// One document session. All editor state and undo history belongs to this entity.
pub struct Studio {
    pub id: String,
    pub language: Language,
    pub file: Option<PathBuf>,
    pub dirty: bool,
    pub persist_version: u64,
    pub close_ready: bool,
    fingerprint: Option<String>,
    paths: AppPaths,
    options: Settings,
    source: Vec<u8>,
    kind: DocumentKind,
    template_language: TemplateLanguage,
    hints: template::DeviceHints,
    parameter_mode: bool,
    record_editor: Option<RecordEditor>,
    design: Option<DesignDocument>,
    unsupported_bartender: bool,
    selected: Option<usize>,
    fields: Vec<Entity<InputState>>,
    sample_inputs: BTreeMap<String, Entity<InputState>>,
    editor: Entity<InputState>,
    editable: bool,
    stale: bool,
    revision: u64,
    source_revision: u64,
    loading: bool,
    saving: bool,
    submitting: bool,
    rendering: PreviewState,
    close_after_save: bool,
    close_prompt: bool,
    notice: Option<Result<Message, Message>>,
    preview_error: Option<Message>,
    preview: Option<Preview>,
    page: usize,
    display: Option<Arc<PreviewImages>>,
    images: Arc<Mutex<PreviewCache>>,
    image_loading: bool,
    image_request: u64,
    image_cancel: Arc<AtomicBool>,
    outputs: Vec<PathBuf>,
    undo: Vec<DesignDocument>,
    redo: Vec<DesignDocument>,
    drag: Option<ObjectDrag>,
    queue: Arc<PreviewQueue<Preview>>,
    due: Option<Instant>,
    active: bool,
    zoom: Option<f32>,
    source_mode: bool,
    inspector_open: bool,
    layers_open: bool,
    barcodes_open: bool,
    canvas_scroll: ScrollHandle,
    inspector_scroll: ScrollHandle,
    layers_scroll: ScrollHandle,
    canvas_size: Size<Pixels>,
    window_handle: AnyWindowHandle,
    focus: FocusHandle,
}

impl Studio {
    pub fn new(
        paths: AppPaths,
        language: Language,
        mut draft: Draft,
        queue: Arc<PreviewQueue<Preview>>,
        images: Arc<Mutex<PreviewCache>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release(|this, cx| {
            this.forget_preview();
            this.release_images(cx);
        })
        .detach();
        let fields: Vec<_> = (0..session::DESIGN_FIELD_COUNT)
            .map(|index| {
                cx.new(|cx| {
                    let input = InputState::new(window, cx);
                    if index == 8 {
                        input.multi_line(true).rows(3)
                    } else {
                        input
                    }
                })
            })
            .collect();
        let editor = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .rows(20)
                .soft_wrap(false)
        });
        for (index, input) in fields.iter().chain(std::iter::once(&editor)).enumerate() {
            cx.subscribe(input, move |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) && this.form_changed(cx) {
                    if (this.parameter_mode || index < 2) && this.design.is_none() {
                        this.render_options_changed(cx);
                    } else {
                        this.changed(cx);
                    }
                }
            })
            .detach();
        }
        let raw_fields = draft.fields.clone();
        let unsupported_bartender = document::check_input_format(&draft.source).is_err();
        let file_language = draft
            .file
            .as_deref()
            .and_then(TemplateLanguage::from_template_path)
            .filter(|_| draft.design.is_none() && !unsupported_bartender);
        let parameter_mode = file_language.is_some();
        if let Some(language) = file_language {
            draft.kind = language.document_kind();
            if draft.options.format == OutputFormat::Zpl {
                draft.options.format = OutputFormat::Png;
            }
        }
        let editable = !parameter_mode
            && !unsupported_bartender
            && draft.design.is_none()
            && editable_source(&draft.source);
        let mut this = Self {
            id: draft.id,
            language,
            file: draft.file,
            dirty: draft.dirty,
            persist_version: 0,
            close_ready: false,
            fingerprint: draft.fingerprint,
            paths,
            options: draft.options,
            source: draft.source,
            kind: draft.kind,
            template_language: file_language.unwrap_or(draft.template_language),
            hints: Default::default(),
            parameter_mode,
            record_editor: parameter_mode.then(|| RecordEditor::new(BTreeMap::new(), window, cx)),
            design: draft.design,
            unsupported_bartender,
            selected: draft.selected,
            fields,
            sample_inputs: BTreeMap::new(),
            editor,
            editable,
            stale: !unsupported_bartender,
            revision: draft.revision,
            source_revision: 0,
            loading: false,
            saving: false,
            submitting: false,
            rendering: PreviewState::default(),
            close_after_save: false,
            close_prompt: false,
            notice: None,
            preview_error: None,
            preview: None,
            page: draft.page,
            display: None,
            images,
            image_loading: false,
            image_request: 0,
            image_cancel: Arc::new(AtomicBool::new(false)),
            outputs: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            drag: None,
            queue,
            due: (!unsupported_bartender).then(Instant::now),
            active: false,
            zoom: draft.zoom,
            source_mode: !parameter_mode && draft.source_mode,
            inspector_open: parameter_mode && window.viewport_size().width < px(700.),
            layers_open: false,
            barcodes_open: false,
            canvas_scroll: ScrollHandle::default(),
            inspector_scroll: ScrollHandle::default(),
            layers_scroll: ScrollHandle::default(),
            canvas_size: Size::default(),
            window_handle: window.window_handle(),
            focus: cx.focus_handle(),
        };
        this.sync_form(window, cx);
        // Restore raw fields after the validated model: even incomplete numbers survive a crash.
        if !raw_fields.is_empty() {
            for (field, value) in this.fields.iter().zip(raw_fields) {
                field.update(cx, |i, cx| i.set_value(value, window, cx));
            }
        }
        this
    }
    pub fn t(&self, key: Text) -> &'static str {
        self.language.text(key)
    }
    pub fn title(&self) -> String {
        self.file
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.t(Text::UntitledDesign).into())
    }
    pub fn focus_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.source_mode && self.editable {
            self.editor.update(cx, |e, cx| e.focus(window, cx));
        }
    }
    pub fn kind(&self) -> DocumentKind {
        self.kind
    }
    pub fn is_saving(&self) -> bool {
        self.saving
    }
    pub fn is_submitting(&self) -> bool {
        self.submitting
    }
    fn fresh_preview(&self) -> Option<&Preview> {
        self.preview
            .as_ref()
            .filter(|preview| !self.stale && !preview.pages.is_empty())
    }
    pub fn saved_preview_summary(&self) -> Option<session::PreviewSummary> {
        if self.dirty || self.parameter_mode || self.loading || self.preview_error.is_some() {
            return None;
        }
        let preview = self.fresh_preview().filter(|p| p.problem.is_none())?;
        let first = preview.pages.first()?;
        Some(session::PreviewSummary {
            width_mm: first.width_mm,
            height_mm: first.height_mm,
            pages: preview.pages.len(),
            dpmm: self.options.dpmm,
        })
    }
    pub fn can_export(&self) -> bool {
        (self.stale || self.preview.as_ref().is_none_or(|p| p.problem.is_none()))
            && !self.submitting
            && !self.loading
            && !self.unsupported_bartender
            && (!self.parameter_mode || self.fresh_preview().is_some())
    }
    pub fn snapshot(&self, cx: &App) -> Draft {
        let mut d = Draft::new(self.options.clone());
        // New documents reset the paper policy, saved tabs retain the user's choice.
        d.options.job_policy = self.options.job_policy;
        d.id = self.id.clone();
        d.file = self.file.clone();
        d.fingerprint = self.fingerprint.clone();
        d.kind = self.kind;
        d.template_language = self.template_language;
        d.design = self.design.clone();
        if let Some(design) = &mut d.design {
            self.read_samples(design, cx);
        }
        d.source = if self.editable {
            self.editor.read(cx).value().as_bytes().to_vec()
        } else {
            self.source.clone()
        };
        d.fields = if self.drag.is_some() {
            self.values()
        } else {
            self.fields
                .iter()
                .map(|f| f.read(cx).value().to_string())
                .collect()
        };
        d.dirty = self.dirty;
        d.revision = self.revision;
        d.selected = self.selected;
        d.page = self.page;
        d.zoom = self.zoom;
        d.source_mode = self.source_mode;
        d
    }
    pub fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.active == active {
            // Update cancellation can re-arm the visible stale document.
            if active && self.stale && self.due.is_none() {
                self.due = Some(Instant::now());
            }
            return;
        }
        if !active && self.drag.take().is_some() {
            self.sync_form(window, cx);
        }
        self.active = active;
        if active {
            if self.display.is_none() {
                self.show_page(cx);
            }
            if self.stale {
                self.due = Some(Instant::now());
            }
        } else {
            self.queue.cancel(&self.id);
            self.rendering.cancel();
            self.image_request += 1;
            self.image_loading = false;
            self.release_images(cx);
        }
        cx.notify();
    }
    pub fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active && !self.loading {
            self.refresh_device_hints(cx);
        }
        if self.active
            && !self.loading
            && self.drag.is_none()
            && self.due.is_some_and(|due| Instant::now() >= due)
        {
            self.render_preview(window, cx);
        }
    }
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.source_revision += 1;
        self.dirty = true;
        self.render_options_changed(cx);
    }
    // Output preferences live in the session, not in the source file. Changing
    // them invalidates the preview without creating a false unsaved-file prompt.
    fn render_options_changed(&mut self, cx: &mut Context<Self>) {
        self.persist_version += 1;
        self.invalidate_preview(cx);
    }
    fn invalidate_preview(&mut self, cx: &mut Context<Self>) {
        if self.parameter_mode || self.preview.as_ref().is_some_and(|p| p.template.is_some()) {
            self.forget_preview();
            self.preview = None;
            self.release_images(cx);
            self.image_cancel.store(true, Ordering::Release);
            self.image_request += 1;
            self.image_loading = false;
            self.preview_error = None;
        }
        self.stale = true;
        self.revision += 1;
        self.outputs.clear();
        self.queue.cancel(&self.id);
        self.rendering.cancel();
        self.due = Some(Instant::now() + Duration::from_millis(500));
        cx.notify();
    }
    pub fn engine_changed(&mut self, cx: &mut Context<Self>) {
        self.hints = Default::default();
        self.invalidate_preview(cx);
        self.forget_preview();
        self.preview = None;
        self.release_images(cx);
        self.image_request += 1;
        self.image_loading = false;
    }
    fn values(&self) -> Vec<String> {
        let o = self
            .design
            .as_ref()
            .and_then(|d| self.selected.and_then(|i| d.objects.get(i)));
        let (w, h) = self
            .design
            .as_ref()
            .map(|d| (d.width_mm, d.height_mm))
            .unwrap_or((self.options.width_mm, self.options.height_mm));
        vec![
            number(w),
            number(h),
            number(o.map_or(0., |o| o.x)),
            number(o.map_or(0., |o| o.y)),
            number(o.map_or(50., |o| o.width)),
            number(o.map_or(25., |o| o.height)),
            number(o.map_or(4., |o| o.font_mm)),
            number(o.map_or(0.5, |o| o.stroke_mm)),
            o.map_or(String::new(), |o| o.text.clone()),
            o.map_or(String::new(), |o| o.style.name.clone()),
            number(o.map_or(1., |o| o.style.line_spacing)),
            number(o.map_or(0., |o| o.style.corner_radius_mm)),
            number(o.map_or(0., |o| o.style.module_mm)),
            o.map_or(0, |o| o.style.quiet_modules).to_string(),
            o.map_or(0, |o| o.style.pdf417_columns).to_string(),
            o.map_or(2, |o| o.style.pdf417_security).to_string(),
            o.map_or(128, |o| o.style.image_threshold).to_string(),
            self.design
                .as_ref()
                .map(|d| d.printer_profile(self.template_language).font)
                .unwrap_or_default(),
            self.design
                .as_ref()
                .map(|d| d.printer_profile(TemplateLanguage::Epl).epl_gap_dots)
                .unwrap_or_default()
                .to_string(),
        ]
    }
    fn form_changed(&self, cx: &App) -> bool {
        self.fields
            .iter()
            .zip(self.values())
            .any(|(f, v)| f.read(cx).value().as_str() != v)
            || self.design.as_ref().is_some_and(|d| {
                self.sample_inputs.iter().any(|(name, field)| {
                    field.read(cx).value().as_str()
                        != d.samples.get(name).map_or("", String::as_str)
                })
            })
            || (self.design.is_none()
                && self.editable
                && self.editor.read(cx).value().as_bytes() != self.source)
    }
    fn sync_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_sample_inputs(window, cx);
        for (field, value) in self.fields.iter().zip(self.values()) {
            field.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        let source = if self.editable {
            String::from_utf8(self.source.clone()).unwrap_or_default()
        } else {
            String::new()
        };
        self.editor
            .update(cx, |input, cx| input.set_value(source, window, cx));
        cx.notify();
    }
    fn remember(&mut self) {
        if let Some(design) = &self.design {
            self.undo.push(design.clone());
        }
        // Font/image payloads are bounded together across the undo stack.
        while self.undo.len() > 20
            || self
                .undo
                .iter()
                .map(|d| {
                    d.font.len()
                        + d.samples
                            .iter()
                            .map(|(k, v)| k.len() + v.len())
                            .sum::<usize>()
                        + d.objects
                            .iter()
                            .map(|o| o.image.len() + o.text.len())
                            .sum::<usize>()
                })
                .sum::<usize>()
                > 64 * 1024 * 1024
        {
            self.undo.remove(0);
        }
        self.redo.clear();
    }
    fn apply_fields(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let n = |i: usize| -> Result<f64> {
            self.fields[i]
                .read(cx)
                .value()
                .parse::<f64>()
                .context("Enter a valid number in millimetres")
        };
        let (w, h) = (n(0)?, n(1)?);
        let mut settings = self.options.clone();
        settings.width_mm = w;
        settings.height_mm = h;
        settings.validate()?;
        if let Some(design) = &self.design {
            let mut next = design.clone();
            next.width_mm = w;
            next.height_mm = h;
            if let Some(o) = self
                .selected
                .and_then(|i| next.objects.get_mut(i))
                .filter(|o| !o.style.locked)
            {
                o.x = n(2)?;
                o.y = n(3)?;
                o.width = n(4)?;
                o.height = n(5)?;
                o.font_mm = n(6)?;
                o.stroke_mm = n(7)?;
                o.text = self.fields[8].read(cx).value().to_string();
                o.style.name = self.fields[9].read(cx).value().to_string();
                o.style.line_spacing = n(10)?;
                o.style.corner_radius_mm = n(11)?;
                o.style.module_mm = n(12)?;
                o.style.quiet_modules = self.fields[13]
                    .read(cx)
                    .value()
                    .parse()
                    .context("Quiet zone must be a whole number")?;
                o.style.pdf417_columns = self.fields[14]
                    .read(cx)
                    .value()
                    .parse()
                    .context("Columns must be a whole number")?;
                o.style.pdf417_security = self.fields[15]
                    .read(cx)
                    .value()
                    .parse()
                    .context("Error correction must be a whole number")?;
                o.style.image_threshold = self.fields[16]
                    .read(cx)
                    .value()
                    .parse()
                    .context("Image threshold must be 0–255")?;
            }
            let mut profile = next.printer_profile(self.template_language);
            let previous = profile.clone();
            profile.font = self.fields[17].read(cx).value().to_string();
            if self.template_language == TemplateLanguage::Epl {
                profile.epl_gap_dots = self.fields[18]
                    .read(cx)
                    .value()
                    .trim()
                    .parse()
                    .context(self.t(Text::InvalidGap))?;
            }
            if profile != previous {
                next.set_printer_profile(self.template_language, profile)?;
            }
            self.read_samples(&mut next, cx);
            if &next != design {
                next.sync_variables()?;
                next.validate(settings.dpmm)?;
                self.remember();
                self.design = Some(next);
            } else {
                next.validate(settings.dpmm)?;
            }
        } else if self.editable {
            self.source = self.editor.read(cx).value().as_bytes().to_vec();
        }
        self.options = settings;
        Ok(())
    }
    fn payload(&mut self, cx: &mut Context<Self>) -> Result<Vec<u8>> {
        self.apply_fields(cx)?;
        let bytes = if let Some(d) = &self.design {
            let mut portable = d.clone();
            portable.version = portable.portable_version();
            serde_json::to_vec_pretty(&portable)?
        } else {
            self.source.clone()
        };
        ensure!(
            !bytes.is_empty() && bytes.len() as u64 <= labelize_printer_core::MAX_INPUT_BYTES,
            "Input must be 1 byte to 64 MiB"
        );
        document::check_input_format(&bytes)
            .map_err(|_| anyhow::anyhow!(document::UnsupportedBarTender::GUIDANCE))?;
        Ok(bytes)
    }
    fn fail(&mut self, error: impl std::fmt::Display, cx: &mut Context<Self>) {
        self.notice = Some(Err(format!("{error:#}").into()));
        cx.notify();
    }

    pub fn render_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.due = None;
        let template = if self.parameter_mode {
            let editor = self.record_editor.as_ref().expect("active record editor");
            if let Some(error) = &editor.json_error {
                self.preview_error = Some(error.clone());
                cx.notify();
                return;
            }
            Some(document::TemplateRecord {
                language: self.template_language,
                values: editor.values.clone(),
            })
        } else {
            None
        };
        let bytes = match self.payload(cx) {
            Ok(b) => b,
            Err(e) => {
                self.preview_error = Some(format!("{e:#}").into());
                cx.notify();
                return;
            }
        };
        let revision = self.revision;
        self.sync_sample_inputs(window, cx);
        let paths = self.paths.clone();
        let kind = self.kind;
        let settings = self.options.clone();
        let request = self.rendering.begin(revision);
        self.preview_error = None;
        let result = self.queue.submit(self.id.clone(), move |cancel| {
            studio_worker::preview(&paths, bytes, kind, settings, template, cancel)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = result.recv().await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.revision != revision || !this.rendering.finish(request, this.revision) {
                    return;
                }
                match result {
                    Ok(Ok(preview)) => {
                        if let (Some(report), Some(editor)) =
                            (&preview.template, &mut this.record_editor)
                        {
                            editor.sync_fields(&report.fields, window, cx);
                        }
                        let invalid = preview.pages.is_empty();
                        this.page = this.page.min(preview.pages.len().saturating_sub(1));
                        this.forget_preview();
                        this.preview_error = if let Some(problem) = preview.problem.clone() {
                            Some(Message::PrintJob(problem, preview.template.is_some()))
                        } else {
                            invalid.then_some(Text::CheckFields.into())
                        };
                        this.preview = Some(preview);
                        this.stale = false;
                        if invalid {
                            // A completed image decode for an earlier revision
                            // may already be queued, even after cancellation.
                            this.image_request += 1;
                            this.image_loading = false;
                            this.release_images(cx);
                        }
                        if this.active && !invalid {
                            this.show_page(cx);
                        }
                    }
                    Ok(Err(PreviewError::Render(e))) => {
                        this.preview_error = Some(Message::from_error(&e))
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn inspect_source(
        &mut self,
        offset: usize,
        digest: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(preview) = &self.preview else {
            return;
        };
        let filled = preview.template.is_some();
        if !self.stale && !filled && self.editable {
            let source = self.editor.read(cx).value();
            if can_navigate(&source, digest, offset) {
                self.source_mode = true;
                self.editor.update(cx, |editor, cx| {
                    let position = editor.text().offset_to_position(offset);
                    editor.set_cursor_position(position, window, cx);
                });
                self.persist_version += 1;
                cx.notify();
                return;
            }
        }
        let snapshot = preview.directory.clone();
        crate::ui::show_input_snapshot(
            move || {
                let name = if filled {
                    document::FILLED_JOB
                } else {
                    "input"
                };
                document::read_input(&snapshot.path().join(name))
            },
            digest.to_owned(),
            offset,
            self.language,
            window,
            cx,
        );
    }

    fn release_images(&mut self, cx: &mut App) {
        self.image_cancel.store(true, Ordering::Release);
        let Some(display) = self.display.take() else {
            return;
        };
        retire_images(display, self.window_handle, cx);
    }

    fn forget_preview(&self) {
        if let Some(preview) = &self.preview {
            self.images
                .lock()
                .unwrap()
                .remove_directory(preview.directory.path());
        }
    }
    fn show_page(&mut self, cx: &mut Context<Self>) {
        self.image_request += 1;
        let ticket = self.image_request;
        self.image_cancel.store(true, Ordering::Release);
        self.image_loading = false;
        let Some(preview) = &self.preview else {
            return;
        };
        if preview.pages.is_empty() {
            return;
        }
        let key = PreviewKey {
            directory: preview.directory.path().into(),
            page: self.page,
        };
        let cached = self.images.lock().unwrap().get(&key);
        if let Some(images) = cached {
            // No task, disk IO, PNG decode or placeholder frame on a warm tab switch.
            self.release_images(cx);
            self.display = Some(images);
            log::debug!("preview cache hit: {} page {}", self.id, self.page + 1);
            cx.notify();
            return;
        }
        let directory = key.directory.clone();
        let pages = preview.pages.clone();
        self.image_cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.image_cancel.clone();
        self.image_loading = true;
        let page = self.page;
        let work = cx
            .background_executor()
            .spawn(async move { preview_images::load(directory, pages, page, cancel) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |s, cx| {
                if !s.active || s.image_request != ticket {
                    return;
                }
                s.image_loading = false;
                match result {
                    Ok(images) => {
                        s.images.lock().unwrap().insert(key, images.clone());
                        // Keep the last successful frame until the replacement is ready.
                        s.release_images(cx);
                        s.display = Some(images);
                    }
                    Err(e) => {
                        s.stale = true;
                        s.preview_error = Some(e.to_string().into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    pub fn export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_export() {
            return;
        }
        let (input, kind) = if self.parameter_mode {
            let Some(preview) = self.fresh_preview() else {
                return;
            };
            let Some(binding) = preview.binding.clone() else {
                self.notice = Some(Err(Text::PreviewOutdated.into()));
                self.invalidate_preview(cx);
                self.render_preview(window, cx);
                return;
            };
            (
                studio_worker::ExportInput::Filled(
                    preview.directory.clone(),
                    preview.engine.clone(),
                    binding,
                    self.kind,
                ),
                self.template_language.document_kind(),
            )
        } else {
            match self.payload(cx) {
                Ok(bytes) => (
                    studio_worker::ExportInput::Source {
                        bytes,
                        preview_engine: self.fresh_preview().map(|p| p.engine.clone()),
                    },
                    self.kind,
                ),
                Err(e) => {
                    self.fail(e, cx);
                    return;
                }
            }
        };
        let paths = self.paths.clone();
        let mut settings = self.options.clone();
        let current_report = self
            .fresh_preview()
            .and_then(|p| p.analysis.as_ref())
            .map(|r| r.report_id.clone());
        let previous_view = self.preview.is_some();
        if self.kind == DocumentKind::Design
            && self.fresh_preview().is_some_and(|p| {
                if self.parameter_mode {
                    !p.engine.supports_bound_output()
                } else {
                    !p.engine.supports_design_output()
                }
            })
        {
            self.notice = Some(Err(Text::DesignEngineRequired.into()));
            cx.notify();
            return;
        }
        if kind != DocumentKind::Design
            && self
                .fresh_preview()
                .is_some_and(|p| !p.engine.supports_diagnostics_v4())
        {
            self.notice = Some(Err(Text::ReportLegacy.into()));
            cx.notify();
            return;
        }
        if let Some(report) = self.fresh_preview().and_then(|p| p.report.as_ref()) {
            settings.job_policy.clock_unix_ms = report.policy.clock_unix_ms;
        }
        let title = self.title();
        let revision = self.revision;
        self.submitting = true;
        self.notice = None;
        let work = cx
            .background_executor()
            .spawn(async move { studio_worker::preflight(&paths, input, kind, settings, title) });
        cx.spawn_in(window, async move |this, cx| {
            let prepared = match work.await {
                Ok(request) => request,
                Err(error) => {
                    let _ = this.update(cx, |s, cx| {
                        s.submitting = false;
                        if let Some(problem) = error.downcast_ref::<document::JobProblem>() {
                            if s.revision == revision {
                                s.preview_error = Some(Message::PrintJob(
                                    Box::new(problem.clone()),
                                    s.parameter_mode,
                                ));
                            } else {
                                s.notice = Some(Err(Text::PreviewOutdated.into()));
                            }
                            cx.notify();
                        } else {
                            s.notice = Some(Err(Message::from_error(&error)));
                            cx.notify();
                        }
                    });
                    return;
                }
            };
            if let Some(report) = &prepared.report {
                if previous_view && current_report.as_ref() != Some(&report.report_id) {
                    let _ = this.update_in(cx, |s, w, cx| {
                        s.submitting = false;
                        s.notice = Some(Err(Text::PreviewOutdated.into()));
                        if s.revision == revision {
                            s.invalidate_preview(cx);
                            s.render_preview(w, cx);
                        }
                        cx.notify();
                    });
                    return;
                }
            }
            let consent = prepared
                .report
                .as_ref()
                .map_or(Consent::NoWarnings, |r| r.required_consent());
            let mut approved = consent == Consent::NoWarnings;
            if let Some(report) = prepared.report.as_ref().filter(|_| !approved) {
                let Ok(Some(choice)) = this.update_in(cx, |s, w, cx| {
                    if s.revision != revision {
                        s.submitting = false;
                        s.notice = Some(Err(Text::JobReviewChanged.into()));
                        cx.notify();
                        return None;
                    }
                    let (heading, accept) = crate::ui::review_labels(consent);
                    Some(crate::ui::confirm_output(
                        w,
                        cx,
                        s.language,
                        heading,
                        accept,
                        format!(
                            "{}\n{}\n\n{}",
                            s.title(),
                            s.options.output_dir.display(),
                            s.language.job_report(report)
                        ),
                    ))
                }) else {
                    return;
                };
                approved = choice.recv().await == Ok(true);
            }
            let Ok(Some(paths)) = this.update(cx, |s, cx| {
                if s.revision != revision || !approved {
                    s.submitting = false;
                    if s.revision != revision {
                        s.notice = Some(Err(Text::JobReviewChanged.into()));
                    }
                    cx.notify();
                    return None;
                }
                Some(s.paths.clone())
            }) else {
                return;
            };
            let result = cx
                .background_executor()
                .spawn(async move { prepared.submit(&paths, consent) })
                .await;
            let accepted = this.update_in(cx, |this, _, cx| {
                this.submitting = false;
                match result {
                    Ok(job) => {
                        this.notice = Some(Ok(Text::QueuedInBackground.into()));
                        cx.notify();
                        Some((this.paths.clone(), job.id))
                    }
                    Err(e) => {
                        this.fail(e, cx);
                        None
                    }
                }
            });
            if let Ok(Some((paths, id))) = accepted {
                let result = cx
                    .background_executor()
                    .spawn(async move { studio_worker::wait_for_output(&paths, id) })
                    .await;
                let _ = this.update_in(cx, |this, _, cx| {
                    if this.revision != revision {
                        return;
                    }
                    match result {
                        Ok(files) => {
                            this.outputs = files;
                            this.notice = Some(Ok(Text::FilesSaved.into()));
                        }
                        Err(e) => this.fail(e, cx),
                    }
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_as(false, window, cx);
    }
    pub fn save_as(&mut self, choose: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving || self.loading {
            return;
        }
        let bytes = if self.design.is_some() {
            self.payload(cx)
        } else {
            let b = if self.editable {
                self.editor.read(cx).value().as_bytes().to_vec()
            } else {
                self.source.clone()
            };
            if b.len() as u64 > labelize_printer_core::MAX_INPUT_BYTES {
                Err(anyhow::anyhow!("Input exceeds 64 MiB"))
            } else {
                Ok(b)
            }
        };
        let bytes = match bytes {
            Ok(b) => b,
            Err(e) => {
                self.close_after_save = false;
                self.fail(e, cx);
                return;
            }
        };
        let revision = self.source_revision;
        let known = self.file.clone();
        let expected = self.fingerprint.clone();
        let picker = if choose || known.is_none() {
            Some(
                cx.prompt_for_new_path(
                    known
                        .as_ref()
                        .and_then(|p| p.parent())
                        .unwrap_or(&self.options.output_dir),
                    Some(
                        &known
                            .as_ref()
                            .and_then(|p| p.file_name())
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "label.labelize.json".into()),
                    ),
                ),
            )
        } else {
            None
        };
        self.saving = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let selected = if let Some(picker) = picker {
                match picker.await {
                    Ok(Ok(path)) => Ok(path),
                    Ok(Err(e)) => Err(e.to_string()),
                    Err(e) => Err(e.to_string()),
                }
            } else {
                Ok(known.clone())
            };
            let path = match selected {
                Ok(Some(p)) => p,
                other => {
                    let _ = this.update_in(cx, |this, _, cx| {
                        this.saving = false;
                        this.close_after_save = false;
                        if let Err(e) = other {
                            this.fail(e, cx);
                        }
                        cx.notify();
                    });
                    return;
                }
            };
            let check_path = path.clone();
            let is_original = known
                .as_ref()
                .is_some_and(|p| session::canonical_path(p) == session::canonical_path(&path));
            let fingerprint = expected.clone();
            let conflict = cx
                .background_executor()
                .spawn(async move {
                    is_original && !session::source_matches(&check_path, fingerprint.as_deref())
                })
                .await;
            if conflict {
                let prompt = this.update_in(cx, |this, w, cx| {
                    w.prompt(
                        PromptLevel::Warning,
                        this.t(Text::SourceChanged),
                        Some(this.t(Text::SourceChangedHelp)),
                        &[
                            PromptButton::cancel(this.t(Text::Cancel)),
                            PromptButton::new(this.t(Text::SaveAs)),
                            PromptButton::new(this.t(Text::Overwrite)),
                        ],
                        cx,
                    )
                });
                let answer = match prompt {
                    Ok(p) => p.await.ok(),
                    Err(_) => None,
                };
                if answer != Some(2) {
                    let _ = this.update_in(cx, |this, w, cx| {
                        this.saving = false;
                        if answer == Some(1) {
                            this.save_as(true, w, cx);
                        } else {
                            this.close_after_save = false;
                        }
                        cx.notify();
                    });
                    return;
                }
            }
            let target = path.clone();
            let saved_hash = session::digest(&bytes);
            let result = cx
                .background_executor()
                .spawn(async move { atomic_write(&target, &bytes) })
                .await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.saving = false;
                match result {
                    Ok(()) => {
                        this.file = Some(session::canonical_path(&path));
                        this.fingerprint = Some(saved_hash);
                        if this.source_revision == revision {
                            this.dirty = false;
                            this.close_ready = this.close_after_save;
                        }
                        this.persist_version += 1;
                        this.notice = Some(Ok(Text::LabelSaved.into()));
                    }
                    Err(e) => this.fail(e, cx),
                }
                this.close_after_save = false;
                cx.notify();
            });
        })
        .detach();
    }
    pub fn request_tab_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_prompt || self.saving || self.loading || self.submitting {
            return;
        }
        if !self.dirty {
            self.close_ready = true;
            cx.notify();
            return;
        }
        self.close_prompt = true;
        let prompt = window.prompt(
            PromptLevel::Warning,
            self.t(Text::ConfirmSaveLabel),
            Some(&self.title()),
            &[
                PromptButton::new(self.t(Text::Save)),
                PromptButton::new(self.t(Text::Discard)),
                PromptButton::cancel(self.t(Text::Cancel)),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let answer = prompt.await;
            let _ = this.update_in(cx, |this, w, cx| {
                this.close_prompt = false;
                match answer {
                    Ok(0) => {
                        this.close_after_save = true;
                        this.save(w, cx);
                    }
                    Ok(1) => this.close_ready = true,
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub fn folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let choice = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(self.t(Text::DocumentOutputFolder).into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let selected = choice.await;
            let _ = this.update_in(cx, |this, _, cx| {
                match selected {
                    Ok(Ok(Some(paths))) if !paths.is_empty() => {
                        this.options.output_dir = paths[0].clone();
                        this.persist_version += 1;
                    }
                    Ok(Err(e)) => this.fail(e, cx),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn pick_file(&mut self, purpose: u8, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        let choice = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(self.t(Text::ChooseFile).into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let path = match choice.await {
                Ok(Ok(Some(p))) => p.into_iter().next(),
                _ => None,
            };
            let Some(path) = path else {
                let _ = this.update_in(cx, |s, _, cx| {
                    s.loading = false;
                    cx.notify();
                });
                return;
            };
            let read = cx
                .background_executor()
                .spawn(async move { document::read_input(&path) })
                .await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.loading = false;
                let result = (|| -> Result<()> {
                    let bytes = read?;
                    s.apply_fields(cx)?;
                    if purpose == 1 || purpose == 3 {
                        let image = labelize_printer_core::design::normalize_image(&bytes)?;
                        if purpose == 3 {
                            return s.edit_design(w, cx, move |d, i| {
                                let o = d.objects.get_mut(i).context("Select an image")?;
                                ensure!(
                                    o.kind == ObjectKind::Image && !o.style.locked,
                                    "Select an unlocked image"
                                );
                                o.image = image;
                                Ok(i)
                            });
                        }
                        ensure!(
                            s.design.as_ref().is_some_and(|d| d.objects.len() < 100),
                            "At most 100 objects"
                        );
                        s.remember();
                        if let Some(d) = &mut s.design {
                            let mut o = DesignObject::new(ObjectKind::Image);
                            o.image = image;
                            fit(&mut o, d);
                            d.objects.push(o);
                            s.selected = Some(d.objects.len() - 1);
                        }
                    } else {
                        ensure!(bytes.len() <= 32 * 1024 * 1024, "Font exceeds 32 MiB");
                        s.remember();
                        if let Some(d) = &mut s.design {
                            d.font = bytes;
                        }
                    }
                    s.changed(cx);
                    s.sync_form(w, cx);
                    Ok(())
                })();
                if let Err(e) = result {
                    s.fail(e, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    pub fn relink(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let choice = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(self.t(Text::LocateSource).into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = choice.await;
            let _ = this.update_in(cx, |s, _, cx| {
                if let Ok(Ok(Some(paths))) = answer {
                    if let Some(path) = paths.first() {
                        s.file = Some(session::canonical_path(path));
                        s.persist_version += 1;
                        s.notice = Some(Ok(Text::PathUpdated.into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn duplicate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = self.apply_fields(cx) {
            self.fail(e, cx);
            return;
        }
        if self.design.as_ref().is_none_or(|d| d.objects.len() >= 100) {
            return;
        }
        self.remember();
        if let (Some(d), Some(i)) = (&mut self.design, self.selected) {
            let mut o = d.objects[i].clone();
            let (width, height) = o.bounds_size();
            o.x = (o.x + 2.).min(d.width_mm - width);
            o.y = (o.y + 2.).min(d.height_mm - height);
            o.style.locked = false;
            d.objects.push(o);
            self.selected = Some(d.objects.len() - 1);
        }
        self.changed(cx);
        self.sync_form(window, cx);
    }
    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_object().is_some_and(|o| o.style.locked) {
            return;
        }
        if let Err(e) = self.apply_fields(cx) {
            self.fail(e, cx);
            return;
        }
        self.remember();
        if let (Some(d), Some(i)) = (&mut self.design, self.selected) {
            if i < d.objects.len() {
                d.objects.remove(i);
                // Removing an object cannot introduce an invalid expression.
                let _ = d.sync_variables();
            }
            self.selected =
                (!d.objects.is_empty()).then_some(i.min(d.objects.len().saturating_sub(1)));
        }
        self.changed(cx);
        self.sync_form(window, cx);
    }
    fn add(&mut self, kind: ObjectKind, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = self.apply_fields(cx) {
            self.fail(e, cx);
            return;
        }
        self.remember();
        if let Some(d) = &mut self.design {
            if d.objects.len() >= 100 {
                self.fail("At most 100 objects", cx);
                return;
            }
            let mut object = DesignObject::new(kind);
            object.x += (d.objects.len() % 5) as f64 * 2.;
            object.y += (d.objects.len() % 5) as f64 * 2.;
            fit(&mut object, d);
            d.objects.push(object);
            self.selected = Some(d.objects.len() - 1);
        }
        self.changed(cx);
        self.sync_form(window, cx);
        self.focus.focus(window);
        self.render_preview(window, cx);
    }
    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = self.apply_fields(cx) {
            self.fail(e, cx);
            return;
        }
        self.selected = Some(index);
        self.persist_version += 1;
        self.sync_form(window, cx);
        self.focus.focus(window);
    }
    pub fn history(&mut self, redo: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.parameter_mode {
            return;
        }
        if let Err(e) = self.apply_fields(cx) {
            // Undo must also recover from an unfinished numeric entry.
            if !redo {
                self.sync_form(window, cx);
                self.preview_error = None;
                self.changed(cx);
            } else {
                self.fail(e, cx);
            }
            return;
        }
        let next = if redo {
            self.redo.pop()
        } else {
            self.undo.pop()
        };
        if let Some(next) = next {
            if let Some(old) = self.design.replace(next) {
                if redo {
                    self.undo.push(old);
                } else {
                    self.redo.push(old);
                }
            }
            self.selected = self.design.as_ref().and_then(|d| {
                (!d.objects.is_empty()).then_some(
                    self.selected
                        .unwrap_or(0)
                        .min(d.objects.len().saturating_sub(1)),
                )
            });
            self.changed(cx);
            self.sync_form(window, cx);
            self.render_preview(window, cx);
        }
    }
    fn object_glyph(kind: ObjectKind) -> Glyph {
        match kind {
            ObjectKind::Text => Glyph::Text,
            ObjectKind::Rectangle => Glyph::Rectangle,
            ObjectKind::Ellipse => Glyph::Ellipse,
            ObjectKind::Line => Glyph::Line,
            ObjectKind::Image => Glyph::Image,
            ObjectKind::Qr | ObjectKind::DataMatrix | ObjectKind::Aztec => Glyph::Qr,
            _ => Glyph::Barcode,
        }
    }

    fn object_name(&self, kind: ObjectKind) -> &'static str {
        match kind {
            ObjectKind::Text => self.t(Text::ObjectText),
            ObjectKind::Code128 => "Code 128",
            ObjectKind::Code39 => "Code 39",
            ObjectKind::Ean13 => "EAN-13",
            ObjectKind::Ean8 => "EAN-8",
            ObjectKind::Upca => "UPC-A",
            ObjectKind::Itf => "ITF",
            ObjectKind::Qr => self.t(Text::ObjectQr),
            ObjectKind::DataMatrix => "Data Matrix",
            ObjectKind::Pdf417 => "PDF417",
            ObjectKind::Aztec => "Aztec",
            ObjectKind::Rectangle => self.t(Text::ObjectRectangle),
            ObjectKind::Ellipse => self.t(Text::ObjectEllipse),
            ObjectKind::Line => self.t(Text::ObjectLine),
            ObjectKind::Image => self.t(Text::ObjectImage),
        }
    }
    fn input(&self, index: usize) -> impl IntoElement {
        let locked =
            (2..17).contains(&index) && self.selected_object().is_some_and(|o| o.style.locked);
        Input::new(&self.fields[index])
            .small()
            .h(px(28.))
            .when(!matches!(index, 8 | 9), |d| {
                d.font_family(crate::branding::MONO).text_size(px(13.))
            })
            .disabled(self.loading || locked)
    }

    fn field(&self, index: usize, label: &'static str) -> Div {
        div()
            .debug_selector(move || format!("document-field-{index}"))
            .flex()
            .flex_col()
            .gap_1()
            .w_full()
            .min_w_0()
            .child(
                div()
                    .w_full()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(label),
            )
            .child(self.input(index))
    }
    fn selected_object(&self) -> Option<&DesignObject> {
        self.design
            .as_ref()
            .and_then(|d| self.selected.and_then(|i| d.objects.get(i)))
    }
    fn edit_design(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut DesignDocument, usize) -> Result<usize>,
    ) -> Result<()> {
        self.apply_fields(cx)?;
        let mut next = self.design.clone().context("Open a design")?;
        let selected = edit(&mut next, self.selected.context("Select an object")?)?;
        next.sync_variables()?;
        next.validate(self.options.dpmm)?;
        if self.design.as_ref() != Some(&next) {
            self.remember();
            self.design = Some(next);
            self.selected = Some(selected);
            self.changed(cx);
            self.sync_form(window, cx);
        }
        Ok(())
    }
    fn change_style(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut labelize_printer_core::design::ObjectStyle),
    ) {
        let result = self.edit_design(window, cx, |d, i| {
            ensure!(
                !d.objects[i].style.locked,
                "Unlock this object before editing properties"
            );
            edit(&mut d.objects[i].style);
            Ok(i)
        });
        if let Err(e) = result {
            self.fail(e, cx);
        }
    }
    fn layer_flag(
        &mut self,
        index: usize,
        lock: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = self.edit_design(window, cx, |d, _| {
            let style = &mut d.objects.get_mut(index).context("Select an object")?.style;
            if lock {
                style.locked = !style.locked;
            } else {
                style.visible = !style.visible;
            }
            Ok(index)
        });
        if let Err(e) = result {
            self.fail(e, cx);
        }
    }
    fn reorder_layer(&mut self, order: LayerOrder, window: &mut Window, cx: &mut Context<Self>) {
        let result = self.edit_design(window, cx, |d, i| d.reorder(i, order));
        if let Err(e) = result {
            self.fail(e, cx);
        }
    }
    fn align_object(&mut self, alignment: Alignment, window: &mut Window, cx: &mut Context<Self>) {
        let result = self.edit_design(window, cx, |d, i| {
            d.align(i, alignment)?;
            Ok(i)
        });
        if let Err(e) = result {
            self.fail(e, cx);
        }
    }
    pub(crate) fn drawer_open(&self, window: &Window) -> bool {
        let width = window.viewport_size().width;
        (width < px(700.) && self.inspector_open) || (width < px(1000.) && self.layers_open)
    }

    fn scroll_drawer(&self, direction: f32, window: &Window, cx: &mut Context<Self>) {
        if !self.drawer_open(window) {
            cx.propagate();
            return;
        }
        let scroll = if self.inspector_open {
            &self.inspector_scroll
        } else {
            &self.layers_scroll
        };
        let mut offset = scroll.offset();
        offset.y = (offset.y + direction * scroll.bounds().size.height * 0.8)
            .clamp(-scroll.max_offset().height, px(0.));
        scroll.set_offset(offset);
        cx.notify();
    }
    fn finish_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            self.sync_form(window, cx);
            self.render_preview(window, cx);
        }
    }
    fn begin_drag(
        &mut self,
        index: usize,
        origin: Point<Pixels>,
        resize: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(e) = self.apply_fields(cx) {
            self.fail(e, cx);
            return;
        }
        self.select(index, window, cx);
        self.focus.focus(window);
        if self.selected != Some(index) || self.selected_object().is_none_or(|o| o.style.locked) {
            return;
        }
        self.remember();
        if let Some(o) = self.selected_object() {
            let (width, height) = o.bounds_size();
            self.drag = Some(ObjectDrag {
                origin,
                x: o.x,
                y: o.y,
                width,
                height,
                resize,
            });
        }
    }
    fn nudge(&mut self, dx: f64, dy: f64, window: &mut Window, cx: &mut Context<Self>) {
        let result = self.edit_design(window, cx, |d, i| {
            let o = &mut d.objects[i];
            ensure!(!o.style.locked, "Unlock this object before moving it");
            let (w, h) = o.bounds_size();
            o.x = (o.x + dx).clamp(0., (d.width_mm - w).max(0.));
            o.y = (o.y + dy).clamp(0., (d.height_mm - h).max(0.));
            Ok(i)
        });
        if let Err(e) = result {
            self.fail(e, cx);
        }
    }
}

pub(crate) fn retire_images(display: Arc<PreviewImages>, window: AnyWindowHandle, cx: &mut App) {
    // A window may present its previous scene again before drawing a new
    // one. Evicting immediately leaves those sprites pointing at freed GPU
    // textures (MetalAtlas::texture panic). Evict at the next frame boundary
    // and force that same frame to rebuild, including any reactivated image.
    cx.defer(move |cx| {
        let _ = window.update(cx, |_, window, _| {
            window.on_next_frame(move |window, _| {
                for image in display.images() {
                    let _ = window.drop_image(image.clone());
                }
                window.refresh();
            });
        });
    });
}
const PIXELS_PER_MM: f32 = 96. / 25.4;

fn fit_zoom(viewport: Size<Pixels>, width_mm: f32, height_mm: f32, padding: f32) -> f32 {
    let width = (f32::from(viewport.width) - padding).max(1.);
    let height = (f32::from(viewport.height) - padding).max(1.);
    (width / width_mm).min(height / height_mm) / PIXELS_PER_MM
}

// A fitted page can lie outside the manual 10–400% range. Only enable a
// step when it actually moves in the requested direction.
fn zoom_step(current: f32, delta: f32) -> Option<f32> {
    let next = (current + delta).clamp(0.1, 4.);
    ((next - current) * delta > 0.).then_some(next)
}

pub(crate) fn number(value: f64) -> String {
    let s = format!("{value:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}
fn fit(o: &mut DesignObject, d: &DesignDocument) {
    o.x = o.x.min(d.width_mm / 4.);
    o.y = o.y.min(d.height_mm / 4.);
    o.width = o.width.min(d.width_mm - o.x);
    o.height = o.height.min(d.height_mm - o.y);
    o.stroke_mm = o.stroke_mm.min(o.width.min(o.height));
}
fn row() -> Div {
    div().flex().flex_wrap().gap_2().min_w_0()
}
fn field_row() -> Div {
    div().grid().grid_cols(2).gap_2().min_w_0()
}
/// Open the command responsible for the highest risk on this physical page.
/// The byte range always refers to the frozen job, including after template fill.
pub(crate) fn review_offset(
    report: &labelize_printer_core::engine::protocol::JobReportV2,
    index: usize,
) -> Option<usize> {
    use labelize_printer_core::engine::protocol::{ElementKind, QualityFinding, Visibility};
    let page = report.pages.get(index)?;
    let quality = report.quality.as_ref().and_then(|q| q.pages.get(index));
    let range = report
        .integrity
        .as_ref()
        .and_then(|r| r.pages.get(index))
        .and_then(|p| p.omissions.first())
        .map(|m| &m.bytes)
        .or_else(|| {
            quality?.findings.iter().find_map(|f| match f {
                QualityFinding::Occluded(b) => b.bytes.as_ref(),
                _ => None,
            })
        })
        .or_else(|| {
            page.findings
                .iter()
                .filter(|f| {
                    f.kind == Some(ElementKind::Barcode)
                        && matches!(
                            f.visibility,
                            Some(Visibility::Outside | Visibility::Partial)
                        )
                })
                .find_map(|f| f.bytes.as_ref())
        })
        .or_else(|| quality?.findings.iter().find_map(QualityFinding::bytes))
        .or_else(|| page.findings.iter().find_map(|f| f.bytes.as_ref()))?;
    Some(range.start)
}

fn can_navigate(source: &str, digest: &str, offset: usize) -> bool {
    source.is_char_boundary(offset)
        && labelize_printer_core::engine::protocol::JobReportV2::input_digest(source.as_bytes())
            == digest
}

fn editable_source(bytes: &[u8]) -> bool {
    bytes.len() <= 1024 * 1024
        && std::str::from_utf8(bytes).is_ok_and(|s| {
            s.chars()
                .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
        })
}
fn scrolling_panel(id: &'static str, scroll: &ScrollHandle, content: Div) -> AnyElement {
    div()
        .id(id)
        .debug_selector(|| id.into())
        .size_full()
        .relative()
        .child(
            div()
                .id("panel-body")
                .size_full()
                .track_scroll(scroll)
                .overflow_y_scroll()
                .child(content),
        )
        .vertical_scrollbar(scroll)
        .into_any_element()
}

fn section(title: &'static str) -> Div {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(MUTED))
        .child(title)
}

fn panel_heading(icon: IconName, title: &'static str) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(TEXT))
        .child(
            gpui_component::Icon::new(icon)
                .size(px(15.))
                .text_color(rgb(ACCENT)),
        )
        .child(title)
}

fn segments() -> Div {
    div()
        .flex()
        .gap(px(2.))
        .p(px(3.))
        .rounded(px(6.))
        .border_1()
        .border_color(rgb(BORDER))
        .bg(rgb(ui::SUBTLE))
}

fn segment(id: impl Into<ElementId>, label: impl Into<SharedString>, selected: bool) -> Button {
    Button::new(id)
        .small()
        .ghost()
        .px_0()
        .text_xs()
        .rounded(px(4.))
        .flex_1()
        .min_w_0()
        .label(label)
        .selected(selected)
        .when(selected, |b| {
            b.bg(rgb(0xffffff))
                .border_color(rgb(BORDER))
                .text_color(rgb(ACCENT))
                .font_weight(FontWeight::MEDIUM)
        })
}

impl Studio {
    fn operation_notice(&self, short: bool, cx: &mut Context<Self>) -> Option<Div> {
        let notice = self.notice.as_ref()?;
        let text = match notice {
            Ok(s) | Err(s) => s.display(self.language),
        };
        Some(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .bg(rgb(if notice.is_err() { 0xfff0f0 } else { 0xedf8f3 }))
                .text_xs()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .max_h(px(if short { 44. } else { 100. }))
                        .id("document-notice-scroll")
                        .overflow_y_scroll()
                        .child(text),
                )
                .when(!self.outputs.is_empty(), |d| {
                    d.child(
                        Button::new("open-output")
                            .small()
                            .ghost()
                            .label(self.t(Text::Open))
                            .on_click(cx.listener(|s, _, _, cx| {
                                if let Some(path) = s.outputs.first() {
                                    if let Err(e) = open::that_detached(path) {
                                        s.fail(e, cx);
                                    }
                                }
                            })),
                    )
                })
                .child(
                    Button::new("dismiss-document-notice")
                        .small()
                        .ghost()
                        .icon(IconName::Close)
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.notice = None;
                            cx.notify();
                        })),
                ),
        )
    }

    fn selected_paper_mode(&self) -> PaperMode {
        match self.options.job_policy.paper {
            PaperMode::Compatible if self.kind == DocumentKind::Epl => PaperMode::Fixed,
            PaperMode::Compatible => PaperMode::Follow,
            mode => mode,
        }
    }

    fn paper_controls(&self, gap: Pixels, cx: &mut Context<Self>) -> Div {
        let paper = self.options.job_policy.paper;
        let legacy_epl = self.kind == DocumentKind::Epl && paper == PaperMode::Compatible;
        let selected = self.selected_paper_mode();
        let help = if legacy_epl {
            Text::LegacyMediaHelp
        } else if paper == PaperMode::Fixed {
            Text::FixedMediaHelp
        } else {
            Text::FileMediaHelp
        };
        let mut controls = div()
            .flex()
            .flex_col()
            .gap(gap)
            .child(section(self.t(Text::PaperPolicy)))
            .child(
                segments().children(
                    [
                        (PaperMode::Follow, Text::FollowJob),
                        (PaperMode::Fixed, Text::FixedPaper),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(i, (mode, label))| {
                        segment(("document-paper", i), self.t(label), selected == mode)
                            .debug_selector(move || format!("document-paper-{i}"))
                            .small()
                            .on_click(cx.listener(move |s, _, _, cx| {
                                if s.options.job_policy.paper != mode {
                                    s.options.job_policy.paper = mode;
                                    s.render_options_changed(cx);
                                }
                            }))
                    }),
                ),
            )
            .child(div().text_xs().text_color(rgb(MUTED)).child(self.t(help)));
        if self.kind != DocumentKind::Zpl {
            let active = self.options.job_policy.declared_copies;
            controls = controls.child(
                segments().children(
                    [(false, Text::SingleLabel), (true, Text::DeclaredCopies)]
                        .into_iter()
                        .enumerate()
                        .map(|(i, (enabled, key))| {
                            segment(("copy-mode", i), self.t(key), active == enabled)
                                .small()
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    if s.options.job_policy.declared_copies != enabled {
                                        s.options.job_policy.declared_copies = enabled;
                                        s.render_options_changed(cx);
                                    }
                                }))
                        }),
                ),
            );
        }
        if let Some(page) = self
            .fresh_preview()
            .and_then(|p| p.report.as_ref())
            .and_then(|r| r.pages.get(self.page))
        {
            let source = |from: MediaSource, declared: Option<f64>| {
                let text = self.t(match from {
                    MediaSource::Declared => Text::AxisDeclared,
                    MediaSource::Inherited => Text::AxisInherited,
                    MediaSource::Fallback => Text::AxisFallback,
                    MediaSource::Fixed => Text::AxisFixed,
                });
                if let (MediaSource::Fixed, Some(v)) = (from, declared) {
                    return format!(
                        "{} · {}",
                        text,
                        self.language
                            .format(Text::DeclaredSize, &[("size", &number(v))])
                    );
                }
                text.to_string()
            };
            if page.width_source == page.height_source && page.width_source != MediaSource::Fixed {
                let value = |title: &'static str, text: String| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .p_2()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(BORDER))
                        .bg(rgb(SURFACE))
                        .text_xs()
                        .child(div().text_color(rgb(MUTED)).child(title))
                        .child(div().font_family(crate::branding::MONO).child(text))
                };
                let label = self.t(match page.width_source {
                    MediaSource::Declared => Text::AxisDeclared,
                    MediaSource::Inherited => Text::AxisInherited,
                    _ => Text::AxisFallback,
                });
                let language = if self.parameter_mode {
                    self.template_language.name()
                } else {
                    self.kind.name()
                };
                controls = controls.child(
                    field_row()
                        .debug_selector(|| "current-page-media".into())
                        .child(value(self.t(Text::InputLanguage), language.to_string()))
                        .child(value(
                            label,
                            format!("{}×{} mm", number(page.width_mm), number(page.height_mm)),
                        )),
                );
            } else {
                controls = controls.child(
                    div()
                        .min_h(px(56.))
                        .text_xs()
                        .text_color(rgb(ACCENT))
                        .child(self.language.format(
                            Text::PaperDimensions,
                            &[
                                ("width", &number(page.width_mm)),
                                ("height", &number(page.height_mm)),
                                (
                                    "source_w",
                                    &source(page.width_source, page.declared_width_mm),
                                ),
                                (
                                    "source_h",
                                    &source(page.height_source, page.declared_height_mm),
                                ),
                            ],
                        )),
                );
            }
        } else if self.stale && self.preview_error.is_none() {
            // A new render must not move the controls under the pointer or
            // present the previous page's dimensions as current.
            controls = controls.child(
                div()
                    .h(px(56.))
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(self.t(Text::UpdatingPreview)),
            );
        }
        controls
    }

    fn inspector(&self, height: f32, cx: &mut Context<Self>) -> AnyElement {
        let follow = self.design.is_none() && self.selected_paper_mode() == PaperMode::Follow;
        // Keep the destination visible at the default window height without
        // shrinking hit targets or moving the export button into the scroll area.
        let compact = self.design.is_none() && height < 900.;
        let gap = px(if compact { 4. } else { 8. });
        let mut content = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(gap)
            .p_3()
            .when(compact, |d| d.py_2())
            .when(
                !self.parameter_mode && self.selected_object().is_some(),
                |panel| {
                    panel
                        .child(self.object_properties(cx))
                        .child(div().h(px(1.)).bg(rgb(BORDER)))
                },
            )
            .when(self.parameter_mode, |panel| {
                panel
                    .child(self.record_panel())
                    .child(div().h(px(1.)).bg(rgb(BORDER)))
            })
            .child(panel_heading(IconName::File, self.t(Text::PageSettings)))
            .when(self.design.is_none(), |panel| {
                panel.child(self.paper_controls(gap, cx))
            })
            .child(
                field_row()
                    .child(self.field(
                        0,
                        self.t(if follow {
                            Text::DefaultWidth
                        } else {
                            Text::WidthMm
                        }),
                    ))
                    .child(self.field(
                        1,
                        self.t(if follow {
                            Text::DefaultHeight
                        } else {
                            Text::HeightMm
                        }),
                    )),
            )
            .child(section(self.t(Text::Resolution)))
            .child(segments().children([8, 12].into_iter().map(|dpmm| {
                segment(
                    ("document-dpmm", dpmm as usize),
                    format!("{dpmm} dpmm"),
                    self.options.dpmm == dpmm,
                )
                .debug_selector(move || format!("document-dpmm-{dpmm}"))
                .on_click(cx.listener(move |s, _, _, cx| {
                    if s.options.dpmm != dpmm {
                        s.options.dpmm = dpmm;
                        s.render_options_changed(cx);
                    }
                }))
            })));
        if !self.parameter_mode && self.design.is_none() {
            content = content.child(
                segments().children(DocumentKind::LANGUAGES.into_iter().enumerate().map(
                    |(i, kind)| {
                        segment(("file-language", i), kind.name(), self.kind == kind)
                            .xsmall()
                            .h_6()
                            .on_click(cx.listener(move |s, _, _, cx| {
                                if s.kind != kind {
                                    s.kind = kind;
                                    if kind == DocumentKind::Epl
                                        && s.options.job_policy.paper == PaperMode::Compatible
                                    {
                                        s.options.job_policy.paper = PaperMode::Follow;
                                    }
                                    s.render_options_changed(cx);
                                }
                            }))
                    },
                )),
            );
        }
        if self
            .design
            .as_ref()
            .is_some_and(|d| d.objects.iter().any(|o| o.variable))
        {
            content = content.child(self.template_options(cx));
        }
        content = content
            .child(div().h(px(1.)).bg(rgb(BORDER)))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(panel_heading(
                        IconName::ArrowDown,
                        self.t(Text::ExportSection),
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(self.t(Text::TabOutputHelp)),
                    ),
            )
            .when(self.design.is_some(), |panel| {
                panel.child(
                    Button::new("export-print-template")
                        .small()
                        .label(self.t(Text::ExportTemplate))
                        .disabled(self.loading || self.submitting)
                        .on_click(cx.listener(|s, _, w, cx| s.export_template(w, cx))),
                )
            })
            .child(section(self.t(Text::OutputFormat)))
            .child(
                segments().children(
                    [
                        (OutputFormat::Pdf, "PDF"),
                        (OutputFormat::Png, "PNG"),
                        (OutputFormat::Zpl, "ZPL"),
                    ]
                    .into_iter()
                    .filter(|(format, _)| {
                        *format != OutputFormat::Zpl
                            || self.design.is_some() && !self.parameter_mode
                    })
                    .enumerate()
                    .map(|(i, (format, label))| {
                        segment(("export-format", i), label, self.options.format == format)
                            .debug_selector(move || format!("export-format-{i}"))
                            .on_click(cx.listener(move |s, _, _, cx| {
                                if s.options.format == format {
                                    return;
                                }
                                let previous = s.options.format;
                                let scale = s.options.output_scale();
                                s.options.format = format;
                                if previous == OutputFormat::Zpl
                                    || format == OutputFormat::Zpl
                                    || s.options.output_scale() != scale
                                {
                                    s.render_options_changed(cx);
                                } else {
                                    s.persist_version += 1;
                                    cx.notify();
                                }
                            }))
                    }),
                ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(match self.options.format {
                        OutputFormat::Pdf => self.t(Text::PdfPagesHelp),
                        OutputFormat::Png => self.t(Text::PngPagesHelp),
                        OutputFormat::Zpl => self.t(Text::BitmapZplHelp),
                    }),
            )
            .when(self.options.format != OutputFormat::Zpl, |panel| {
                panel.child(self.render_controls(gap, cx))
            })
            .child(div().h(px(1.)).bg(rgb(BORDER)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(panel_heading(IconName::Folder, self.t(Text::SaveTo)))
                    .child(
                        Button::new("document-folder")
                            .debug_selector(|| "document-folder".into())
                            .xsmall()
                            .h_6()
                            .ghost()
                            .text_color(rgb(ACCENT))
                            .label(self.t(Text::ChangeFolder))
                            .tooltip(self.options.output_dir.to_string_lossy().into_owned())
                            .on_click(cx.listener(|s, _, w, cx| s.folder(w, cx))),
                    ),
            )
            .child(
                div()
                    .rounded(px(5.))
                    .p_2()
                    .bg(rgb(SURFACE))
                    .id("document-output-path")
                    .debug_selector(|| "document-output-path".into())
                    .tooltip({
                        let folder = self.options.output_dir.to_string_lossy().into_owned();
                        move |w, cx| {
                            gpui_component::tooltip::Tooltip::new(folder.clone())
                                .max_w(px(480.))
                                .build(w, cx)
                        }
                    })
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_xs()
                    .font_family(crate::branding::MONO)
                    .overflow_hidden()
                    .child(ui::path_label(&self.options.output_dir, 32)),
            );
        if self.file.as_ref().is_some_and(|p| !p.exists()) {
            content = content
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(0xa22a34))
                        .child(self.t(Text::MissingSource)),
                )
                .child(
                    Button::new("relink-source")
                        .small()
                        .label(self.t(Text::LocateFile))
                        .on_click(cx.listener(|s, _, w, cx| s.relink(w, cx))),
                );
        }
        scrolling_panel("document-inspector-scroll", &self.inspector_scroll, content)
    }

    fn render_controls(&self, gap: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(gap)
            .min_w_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(section(self.t(Text::RenderMode)))
                    .child(
                        Button::new("document-antialias")
                            .small()
                            .compact()
                            .child(div().text_xs().child(self.t(if self.options.antialias {
                                Text::AntialiasOn
                            } else {
                                Text::AntialiasOff
                            })))
                            .selected(self.options.antialias)
                            .when(self.options.antialias, |b| {
                                b.icon(IconName::Check).text_color(rgb(ACCENT))
                            })
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.options.antialias = !s.options.antialias;
                                s.render_options_changed(cx);
                            })),
                    ),
            )
            .child(
                segments().children(
                    [
                        (RenderMode::Raster, Text::RasterMode),
                        (RenderMode::Vector, Text::VectorMode),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(i, (mode, label))| {
                        segment(
                            ("document-render-mode", i),
                            self.t(label),
                            self.options.render_mode == mode,
                        )
                        .debug_selector(move || format!("document-render-mode-{i}"))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if s.options.render_mode != mode {
                                s.options.render_mode = mode;
                                s.render_options_changed(cx);
                            }
                        }))
                    }),
                ),
            )
            .when(
                self.options.render_mode == RenderMode::Vector
                    && self.options.format == OutputFormat::Png,
                |panel| {
                    panel
                        .child(section(self.t(Text::PngScale)))
                        .child(segments().children((1..=4u32).map(|scale| {
                            segment(
                                ("document-png-scale", scale as usize),
                                format!("{scale}×"),
                                self.options.png_scale == scale,
                            )
                            .debug_selector(move || format!("document-png-scale-{scale}"))
                            .on_click(cx.listener(
                                move |s, _, _, cx| {
                                    if s.options.png_scale != scale {
                                        s.options.png_scale = scale;
                                        s.render_options_changed(cx);
                                    }
                                },
                            ))
                        })))
                },
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(
                        self.language
                            .text(if self.options.render_mode == RenderMode::Vector {
                                Text::VectorDescription
                            } else {
                                Text::AntialiasDescription
                            }),
                    ),
            )
    }
    fn layers(&self, cx: &mut Context<Self>) -> AnyElement {
        let selected_kind = self.selected_object().map(|o| o.kind);
        let tool = |glyph: Glyph, title: &'static str| {
            div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .relative()
                .min_w(px(56.))
                .child(gpui_component::Icon::new(glyph).size(px(16.)))
                .child(div().text_xs().child(title))
        };
        let mut tools = div().w_full().grid().grid_cols(3).gap_1();
        for (i, kind) in [
            ObjectKind::Text,
            ObjectKind::Rectangle,
            ObjectKind::Ellipse,
            ObjectKind::Line,
        ]
        .into_iter()
        .enumerate()
        {
            tools = tools.child(
                Button::new(("add-object", i))
                    .small()
                    .h(px(54.))
                    .outline()
                    .px_0()
                    .min_w_0()
                    .when(selected_kind == Some(kind), |b| {
                        b.text_color(rgb(ACCENT))
                            .bg(rgb(TINT))
                            .border_color(rgb(ACCENT))
                    })
                    .child(tool(
                        Self::object_glyph(kind),
                        if kind == ObjectKind::Ellipse {
                            self.t(Text::CompactEllipse)
                        } else {
                            self.object_name(kind)
                        },
                    ))
                    .on_click(cx.listener(move |s, _, w, cx| s.add(kind, w, cx))),
            );
        }
        tools = tools
            .child(
                Button::new("add-image")
                    .small()
                    .h(px(54.))
                    .outline()
                    .px_0()
                    .min_w_0()
                    .when(selected_kind == Some(ObjectKind::Image), |b| {
                        b.text_color(rgb(ACCENT))
                            .bg(rgb(TINT))
                            .border_color(rgb(ACCENT))
                    })
                    .child(tool(Glyph::Image, self.t(Text::AddImage)))
                    .disabled(self.loading)
                    .on_click(cx.listener(|s, _, w, cx| s.pick_file(1, w, cx))),
            )
            .child(
                Button::new("barcode-menu")
                    .debug_selector(|| "barcode-menu".into())
                    .small()
                    .h(px(54.))
                    .outline()
                    .px_0()
                    .min_w_0()
                    .selected(self.barcodes_open)
                    .when(
                        self.barcodes_open || selected_kind.is_some_and(|k| k.is_barcode()),
                        |b| {
                            b.text_color(rgb(ACCENT))
                                .bg(rgb(TINT))
                                .border_color(rgb(ACCENT))
                        },
                    )
                    .tooltip(self.t(Text::Barcodes))
                    .child(
                        tool(Glyph::Barcode, self.t(Text::BarcodeTool)).child(
                            div().absolute().top_0().right_0().child(
                                gpui_component::Icon::new(if self.barcodes_open {
                                    IconName::ChevronUp
                                } else {
                                    IconName::ChevronDown
                                })
                                .size(px(11.)),
                            ),
                        ),
                    )
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.barcodes_open = !s.barcodes_open;
                        cx.notify();
                    })),
            );
        let mut content = div().w_full().flex().flex_col().child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(section(self.t(Text::AddObject)))
                        .child(
                            Button::new("import-font")
                                .xsmall()
                                .h_6()
                                .ghost()
                                .text_color(rgb(ACCENT))
                                .label(self.t(Text::ImportFont))
                                .tooltip(self.t(Text::ImportCjkFont))
                                .disabled(self.loading)
                                .on_click(cx.listener(|s, _, w, cx| s.pick_file(2, w, cx))),
                        ),
                )
                .child(tools)
                .when(self.barcodes_open, |d| {
                    d.child(
                        field_row()
                            .gap_1()
                            .p_1()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(BORDER))
                            .children(ObjectKind::BARCODES.into_iter().enumerate().map(
                                |(i, kind)| {
                                    Button::new(("add-barcode", i))
                                        .debug_selector(move || format!("add-barcode-{i}"))
                                        .small()
                                        .px_0()
                                        .ghost()
                                        .label(self.object_name(kind))
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.barcodes_open = false;
                                            s.add(kind, w, cx);
                                        }))
                                },
                            )),
                    )
                }),
        );
        if let Some(d) = &self.design {
            content = content.child(
                div()
                    .flex()
                    .items_center()
                    .h(px(34.))
                    .px_3()
                    .gap_1()
                    .bg(rgb(SURFACE))
                    .border_y_1()
                    .border_color(rgb(BORDER))
                    .child(section(self.t(Text::Layers)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(format!("({})", d.objects.len())),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(self.t(Text::FrontToBack)),
                    ),
            );
            let mut layers = div().flex().flex_col();
            for (i, o) in d.objects.iter().enumerate().rev() {
                let kind = self.object_name(o.kind);
                let name = if o.style.name.is_empty() {
                    format!("{:02}  {kind}", i + 1)
                } else {
                    o.style.name.clone()
                };
                let selected = self.selected == Some(i);
                layers = layers.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .min_w_0()
                        .h(px(34.))
                        .px_1()
                        .border_b_1()
                        .border_color(rgb(BORDER))
                        .when(selected, |d| {
                            d.bg(rgb(TINT)).relative().child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left_0()
                                    .w(px(2.))
                                    .bg(rgb(ACCENT)),
                            )
                        })
                        .child(
                            Button::new(("layer", i))
                                .debug_selector(move || format!("layer-{i}"))
                                .ghost()
                                .small()
                                .compact()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .justify_start()
                                .selected(selected)
                                .when(selected, |b| {
                                    b.text_color(rgb(ACCENT)).font_weight(FontWeight::SEMIBOLD)
                                })
                                .tooltip(if o.style.name.is_empty() {
                                    kind.to_owned()
                                } else {
                                    format!("{name} · {kind}")
                                })
                                .icon(Self::object_glyph(o.kind))
                                .child(div().min_w_0().truncate().text_xs().child(name))
                                .on_click(cx.listener(move |s, _, w, cx| s.select(i, w, cx))),
                        )
                        .child(
                            Button::new(("layer-visible", i))
                                .debug_selector(move || format!("layer-visible-{i}"))
                                .small()
                                .ghost()
                                .icon(if o.style.visible {
                                    IconName::Eye
                                } else {
                                    IconName::EyeOff
                                })
                                .tooltip(self.t(Text::ToggleVisibility))
                                .on_click(
                                    cx.listener(move |s, _, w, cx| s.layer_flag(i, false, w, cx)),
                                ),
                        )
                        .child(
                            Button::new(("layer-lock", i))
                                .debug_selector(move || format!("layer-lock-{i}"))
                                .small()
                                .ghost()
                                .icon(if o.style.locked {
                                    Glyph::Locked
                                } else {
                                    Glyph::Unlocked
                                })
                                .selected(o.style.locked)
                                .when(o.style.locked, |b| b.text_color(rgb(ACCENT)))
                                .tooltip(self.t(Text::ToggleLock))
                                .on_click(
                                    cx.listener(move |s, _, w, cx| s.layer_flag(i, true, w, cx)),
                                ),
                        ),
                );
            }
            if !d.objects.is_empty() {
                content = content.child(layers);
            }
        }
        scrolling_panel("document-layers-scroll", &self.layers_scroll, content)
    }
    fn set_zoom(&mut self, scale: Option<f32>, cx: &mut Context<Self>) {
        self.zoom = scale;
        self.canvas_scroll.set_offset(Point::default());
        self.persist_version += 1;
        cx.notify();
    }
    fn zoom_button(&self, increase: bool, zoom: f32, cx: &mut Context<Self>) -> Button {
        let (id, icon, label, delta) = if increase {
            ("zoom-in", IconName::Plus, Text::ZoomIn, 0.1)
        } else {
            ("zoom-out", IconName::Minus, Text::ZoomOut, -0.1)
        };
        let next = zoom_step(zoom, delta);
        Button::new(id)
            .small()
            .ghost()
            .icon(icon)
            .tooltip(self.t(label))
            .disabled(next.is_none() || self.display.is_none())
            .on_click(cx.listener(move |s, _, _, cx| {
                s.zoom = next;
                s.persist_version += 1;
                cx.notify();
            }))
    }

    pub fn page_info(&self, narrow: bool) -> Div {
        let pages = self.preview.as_ref().map_or(&[][..], |p| &p.pages[..]);
        let dimensions = pages.get(self.page).map_or_else(
            || {
                format!(
                    "{} × {} mm",
                    number(self.options.width_mm),
                    number(self.options.height_mm)
                )
            },
            |p| {
                format!(
                    "{} × {} mm  ·  {} × {} px",
                    number(p.width_mm),
                    number(p.height_mm),
                    p.width,
                    p.height
                )
            },
        );
        div()
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(
                div()
                    .flex_shrink_0()
                    .px_1()
                    .rounded_sm()
                    .bg(rgb(TINT))
                    .text_color(rgb(ACCENT))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if self.parameter_mode {
                        format!(
                            "{} · {} dpmm",
                            self.template_language.name(),
                            self.options.dpmm
                        )
                    } else {
                        self.kind.name().to_owned()
                    }),
            )
            .child(
                div()
                    .min_w_0()
                    .font_family(crate::branding::MONO)
                    .truncate()
                    .child(dimensions),
            )
            .when_some(
                self.selected_object()
                    .filter(|_| !self.parameter_mode && !narrow),
                |d, o| {
                    d.child(
                        div()
                            .pl_2()
                            .border_l_1()
                            .border_color(rgb(BORDER))
                            .truncate()
                            .child(format!(
                                "{} · {} × {} mm  (X {}, Y {})",
                                self.object_name(o.kind),
                                number(o.width),
                                number(o.height),
                                number(o.x),
                                number(o.y)
                            )),
                    )
                },
            )
            .when(pages.len() > 1, |d| {
                d.child(
                    div()
                        .pl_2()
                        .border_l_1()
                        .border_color(rgb(BORDER))
                        .flex_shrink_0()
                        .child(format!("{} / {}", self.page + 1, pages.len())),
                )
            })
    }

    fn export_button(&self, icon_only: bool, cx: &mut Context<Self>) -> Button {
        let title = self.t(match self.options.format {
            OutputFormat::Pdf => Text::ExportPdf,
            OutputFormat::Png => Text::ExportPng,
            OutputFormat::Zpl => Text::ExportZpl,
        });
        Button::new("export-document")
            .debug_selector(|| "export-document".into())
            .primary()
            .small()
            .icon(IconName::ArrowDown)
            .tooltip(title)
            .when(!icon_only, |b| b.label(title))
            .disabled(!self.can_export())
            .on_click(cx.listener(|s, _, w, cx| s.export(w, cx)))
    }

    fn choose_page(&mut self, page: usize, cx: &mut Context<Self>) {
        if self.page == page || self.preview.as_ref().is_none_or(|p| page >= p.pages.len()) {
            return;
        }
        self.page = page;
        self.persist_version += 1;
        self.canvas_scroll.set_offset(Point::default());
        self.show_page(cx);
        cx.notify();
    }

    fn page_strip(&self, count: usize, vertical: bool, short: bool, cx: &mut Context<Self>) -> Div {
        let compact = short && !vertical;
        let pager = div()
            .flex()
            .items_center()
            .gap_1()
            .flex_shrink_0()
            .child(
                Button::new("previous-page")
                    .small()
                    .ghost()
                    .icon(IconName::ChevronLeft)
                    .disabled(self.page == 0)
                    .on_click(
                        cx.listener(|s, _, _, cx| s.choose_page(s.page.saturating_sub(1), cx)),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .child(format!("{} / {count}", self.page + 1)),
            )
            .child(
                Button::new("next-page")
                    .small()
                    .ghost()
                    .icon(IconName::ChevronRight)
                    .disabled(self.page + 1 >= count)
                    .on_click(cx.listener(|s, _, _, cx| s.choose_page(s.page + 1, cx))),
            );
        let mut rail = div()
            .flex()
            .flex_shrink_0()
            .gap_1()
            .items_center()
            .bg(rgb(SURFACE))
            .border_color(rgb(BORDER))
            .when(vertical, |d| {
                d.w(px(136.)).h_full().flex_col().border_r_1().py_2().child(
                    div()
                        .w_full()
                        .pl_3()
                        .pb_1()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(format!("{} ({count})", self.t(Text::PageList))),
                )
            })
            .when(!vertical, |d| {
                d.w_full()
                    .h(px(if compact { 34. } else { 76. }))
                    .justify_center()
                    .border_t_1()
            });
        let mut items = div()
            .id("page-thumbnails")
            .min_h_0()
            .min_w_0()
            .flex()
            .gap_1()
            .when(vertical, |d| d.flex_1().flex_col().overflow_y_scroll())
            .when(!vertical, |d| d.overflow_x_scroll());
        // The cache keeps only a sliding window of five thumbnails. Always
        // leave the previous/next controls outside the scrolling window.
        for (index, image) in self
            .display
            .iter()
            .flat_map(|d| &d.thumbnails)
            .filter(|(i, _)| *i < count)
        {
            let i = *index;
            let current = i == self.page;
            let page = &self.preview.as_ref().expect("page count checked").pages[i];
            let name = if vertical {
                format!(
                    "{} · {}×{}",
                    i + 1,
                    number(page.width_mm),
                    number(page.height_mm)
                )
            } else {
                (i + 1).to_string()
            };
            items = items.child(
                div()
                    .id(("page-thumbnail", i))
                    .debug_selector(move || format!("page-thumbnail-{i}"))
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .w(px(if vertical {
                        118.
                    } else if compact {
                        28.
                    } else {
                        44.
                    }))
                    .h(px(if vertical {
                        132.
                    } else if compact {
                        26.
                    } else {
                        66.
                    }))
                    .p_1()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgb(if current { ACCENT } else { BORDER }))
                    .bg(rgb(if current { TINT } else { 0xffffff }))
                    .cursor_pointer()
                    .hover(|d| d.border_color(rgb(ACCENT)))
                    .when(!compact, |d| {
                        d.child(
                            img(image.clone())
                                .w(px(if vertical { 94. } else { 32. }))
                                .h(px(if vertical { 96. } else { 40. }))
                                .object_fit(ObjectFit::Contain),
                        )
                    })
                    .child(
                        div()
                            .max_w_full()
                            .truncate()
                            .text_xs()
                            .text_color(rgb(if current { ui::PRIMARY } else { MUTED }))
                            .font_family(crate::branding::MONO)
                            .child(name),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| s.choose_page(i, cx))),
            );
        }
        rail = rail.child(items).child(pager);
        rail
    }

    fn preview_canvas(&self, zoom: f32, padding: f32, cx: &mut Context<Self>) -> AnyElement {
        let mut area = div()
            .id("label-canvas-scroll")
            .size_full()
            .overflow_scroll()
            .track_scroll(&self.canvas_scroll);
        if let Some(display) = &self.display {
            let image = &display.image;
            let page = &display.page;
            let scale = zoom * PIXELS_PER_MM;
            let w = page.width_mm as f32 * scale;
            let h = page.height_mm as f32 * scale;
            let mut canvas = div()
                .id("design-canvas")
                .relative()
                .flex_shrink_0()
                .w(px(w))
                .h(px(h))
                .bg(rgb(0xffffff))
                .shadow_md()
                .child(img(image.clone()).size_full());
            if let Some(d) = self.design.as_ref().filter(|_| !self.parameter_mode) {
                for (i, o) in d
                    .objects
                    .iter()
                    .enumerate()
                    .filter(|(_, o)| o.style.visible)
                {
                    let (object_width, object_height) = o.bounds_size();
                    canvas = canvas.child(
                        div()
                            .id(("canvas-object", i))
                            .absolute()
                            .left(px(o.x as f32 * scale))
                            .top(px(o.y as f32 * scale))
                            .w(px(object_width as f32 * scale))
                            .h(px(object_height as f32 * scale))
                            .when(!o.style.locked, |d| d.cursor_move())
                            .border_1()
                            .border_color(if self.selected == Some(i) {
                                rgb(ACCENT)
                            } else {
                                rgba(0)
                            })
                            .when(self.selected == Some(i) && !o.style.locked, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .size(px(6.))
                                        .top(px(-3.))
                                        .left(px(-3.))
                                        .bg(rgb(0xffffff))
                                        .border_1()
                                        .border_color(rgb(ACCENT)),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .size(px(9.))
                                        .rounded(px(2.))
                                        .bottom(px(-5.))
                                        .right(px(-5.))
                                        .bg(rgb(0xffffff))
                                        .border_1()
                                        .border_color(rgb(ACCENT))
                                        .cursor_crosshair()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |s, e: &MouseDownEvent, w, cx| {
                                                s.begin_drag(i, e.position, true, w, cx);
                                                cx.stop_propagation();
                                            }),
                                        ),
                                )
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |s, e: &MouseDownEvent, w, cx| {
                                    s.begin_drag(i, e.position, false, w, cx);
                                    cx.stop_propagation();
                                }),
                            ),
                    );
                }
            }
            canvas = canvas
                .on_mouse_move(cx.listener(move |s, e: &MouseMoveEvent, w, cx| {
                    if let Some(drag) = s.drag {
                        if e.pressed_button != Some(MouseButton::Left) {
                            s.finish_drag(w, cx);
                            return;
                        }
                        if let (Some(d), Some(i)) = (&mut s.design, s.selected) {
                            let o = &mut d.objects[i];
                            let dx = f64::from(f32::from(e.position.x - drag.origin.x) / scale);
                            let dy = f64::from(f32::from(e.position.y - drag.origin.y) / scale);
                            if drag.resize {
                                let width = (drag.width + dx).clamp(1., (d.width_mm - o.x).max(1.));
                                let height =
                                    (drag.height + dy).clamp(1., (d.height_mm - o.y).max(1.));
                                (o.width, o.height) = if matches!(o.style.rotation, 90 | 270) {
                                    (height, width)
                                } else {
                                    (width, height)
                                };
                                o.stroke_mm = o.stroke_mm.min(o.width.min(o.height));
                                o.style.corner_radius_mm =
                                    o.style.corner_radius_mm.min(o.width.min(o.height) / 2.);
                            } else {
                                o.x = (drag.x + dx).clamp(0., (d.width_mm - drag.width).max(0.));
                                o.y = (drag.y + dy).clamp(0., (d.height_mm - drag.height).max(0.));
                            }
                            s.changed(cx);
                        }
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|s, _, w, cx| s.finish_drag(w, cx)),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|s, _, w, cx| s.finish_drag(w, cx)),
                );
            area = area.child(
                div()
                    .min_w_full()
                    .min_h_full()
                    .w(px(w + padding))
                    .h(px(h + padding))
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(padding / 2.))
                    .child(canvas),
            );
        } else {
            area = area.child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .text_color(rgb(MUTED))
                    .child(gpui_component::Icon::new(IconName::File).size(px(32.)))
                    .child(div().text_sm().child(
                        if self.rendering.is_running()
                            || self.image_loading
                            || (self.stale && self.preview_error.is_none())
                        {
                            self.t(Text::RenderingPreview)
                        } else {
                            self.t(Text::EmptyPreview)
                        },
                    )),
            );
        }
        div()
            .id("preview-viewport")
            .size_full()
            .relative()
            .child(area)
            .when(self.zoom.is_some(), |d| {
                d.scrollbar(&self.canvas_scroll, ScrollbarAxis::Both)
            })
            .into_any_element()
    }
}
impl Render for Studio {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let height = f32::from(window.viewport_size().height);
        let short = height < 500.;
        if self.unsupported_bartender {
            return div()
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .rounded_md()
                        .p_3()
                        .text_sm()
                        .text_color(rgb(0xa22a34))
                        .bg(rgb(0xfff0f0))
                        .child(self.language.text(Text::BarTenderExport)),
                )
                .children(self.operation_notice(short, cx));
        }
        let width = f32::from(window.viewport_size().width);
        let narrow = width < 700.;
        let wide = width >= 1000.;
        let inspector_width = 288.;
        let layers_width = 228.;
        // Only the first frame uses this estimate. The canvas below measures
        // its actual constraints, including the user-expandable navigation.
        let sidebar = ui::RAIL;
        let canvas_width = width
            - sidebar
            - if narrow { 0. } else { inspector_width }
            - if wide && self.design.is_some() && !self.parameter_mode {
                layers_width
            } else {
                0.
            };
        let viewport = if self.canvas_size.width > px(0.) && self.canvas_size.height > px(0.) {
            self.canvas_size
        } else {
            size(px(canvas_width), px((height - 240.).max(1.)))
        };
        let padding = if viewport.height < px(220.) { 16. } else { 48. };
        let current_zoom = self.zoom.unwrap_or_else(|| {
            self.display.as_ref().map_or(1., |d| {
                fit_zoom(
                    viewport,
                    d.page.width_mm as f32,
                    d.page.height_mm as f32,
                    padding,
                )
            })
        });
        let page_count = self.preview.as_ref().map_or(0, |p| p.pages.len());
        let multi_page = page_count > 1 && !self.source_mode;
        let page_rail = multi_page && wide && self.design.is_none();
        let analysis = self.fresh_preview().and_then(|p| p.analysis.as_ref());
        let page_facts = analysis.and_then(|r| r.pages.get(self.page));
        let integrity = analysis
            .and_then(|r| r.integrity.as_ref())
            .and_then(|i| i.pages.get(self.page));
        let missing = page_facts.is_some_and(|p| p.summary.outside_barcodes > 0)
            || integrity.is_some_and(|i| !i.omissions.is_empty());
        let quality = analysis
            .and_then(|r| r.quality.as_ref())
            .and_then(|q| q.pages.get(self.page));
        let high_risk = missing || quality.is_some_and(|q| q.damaged_barcodes > 0);
        let additional = quality.is_some_and(|q| !q.findings.is_empty());
        let info_only = !high_risk
            && !additional
            && quality.is_some()
            && page_facts.is_some_and(|p| p.summary.warnings == 0);
        let print_warnings = if let (Some(report), Some(page)) = (analysis, page_facts) {
            let mut details = Vec::new();
            if quality.is_none() {
                details.push(self.t(Text::ReportLegacy).to_owned());
            }
            if high_risk || additional || page.summary.affected_pages > 0 {
                details.push(self.language.page_report(report, page, integrity, quality));
            }
            if self.kind == DocumentKind::Design && report.coverage.is_none() {
                details.push(self.t(Text::DesignEngineRequired).to_owned());
            } else if self.kind != DocumentKind::Design
                || self.parameter_mode
                || report
                    .coverage
                    .as_ref()
                    .is_some_and(|c| c.pages.iter().any(|p| !p.is_empty()))
            {
                details.push(self.language.inspection_scope(report));
            }
            (!details.is_empty()).then(|| details.join("\n"))
        } else {
            self.fresh_preview().and_then(|preview| {
                if self.kind == DocumentKind::Design && !self.parameter_mode {
                    return None;
                }
                let mut messages = vec![self.t(Text::ReportLegacy).to_string()];
                if let Some(page) = preview.report.as_ref().and_then(|r| r.pages.get(self.page)) {
                    messages.extend(page.warnings.iter().map(|warning| {
                        self.language
                            .print_warning(&labelize_printer_core::approval::Notice {
                                warning: warning.clone(),
                                width_mm: page.width_mm,
                                height_mm: page.height_mm,
                            })
                    }));
                }
                Some(messages.join(
                    "
",
                ))
            })
        };
        let mut toolbar = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .h(px(if short { 36. } else { 40. }))
            .px_2()
            .flex_shrink_0()
            .bg(rgb(0xffffff))
            .border_b_1()
            .border_color(rgb(BORDER));
        let mut modes = div().flex().items_center().gap_1();
        if let Some(design) = &self.design {
            let can_preview =
                self.parameter_mode || design.objects.iter().any(|o| o.variable && o.style.visible);
            let compact = width < 970.;
            modes = modes.child(
                Button::new("parameter-preview")
                    .debug_selector(|| "parameter-preview".into())
                    .small()
                    .compact()
                    .tooltip(self.t(if can_preview {
                        Text::ParameterPreview
                    } else {
                        Text::BindVisibleField
                    }))
                    .when(compact, |b| b.icon(IconName::Eye))
                    .when(wide, |b| b.outline().icon(Glyph::Code))
                    .when(!compact, |b| b.label(self.t(Text::ParameterPreview)))
                    .selected(self.parameter_mode)
                    .disabled(!can_preview)
                    .on_click(cx.listener(|s, _, w, cx| s.toggle_parameters(w, cx))),
            );
        }
        if self.design.is_some() && !self.parameter_mode {
            if !wide {
                modes = modes.child(
                    Button::new("toggle-layers")
                        .debug_selector(|| "toggle-layers".into())
                        .small()
                        .ghost()
                        .icon(IconName::GalleryVerticalEnd)
                        .compact()
                        .when(width >= 880., |b| b.label(self.t(Text::Layers)))
                        .tooltip(self.t(Text::AddObject))
                        .selected(self.layers_open)
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.focus.focus(w);
                            s.layers_open = !s.layers_open;
                            s.inspector_open = false;
                            cx.notify();
                        })),
                );
            }
            modes = div()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    Button::new("undo-design")
                        .debug_selector(|| "undo-design".into())
                        .small()
                        .ghost()
                        .icon(IconName::Undo2)
                        .tooltip(self.t(Text::Undo))
                        .when(wide, |b| b.label(self.t(Text::Undo)))
                        .disabled(self.undo.is_empty())
                        .on_click(cx.listener(|s, _, w, cx| s.history(false, w, cx))),
                )
                .child(
                    Button::new("redo-design")
                        .debug_selector(|| "redo-design".into())
                        .small()
                        .ghost()
                        .icon(IconName::Redo2)
                        .tooltip(self.t(Text::Redo))
                        .when(wide, |b| b.label(self.t(Text::Redo)))
                        .disabled(self.redo.is_empty())
                        .on_click(cx.listener(|s, _, w, cx| s.history(true, w, cx))),
                )
                .child(modes);
        } else if self.design.is_none() && !self.parameter_mode {
            modes = segments()
                .w(px(if wide { 178. } else { 158. }))
                .items_center()
                .child(
                    segment("preview-mode", self.t(Text::Preview), !self.source_mode)
                        .debug_selector(|| "preview-mode".into())
                        .when(wide, |b| b.icon(IconName::Eye))
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.focus.focus(w);
                            s.source_mode = false;
                            s.persist_version += 1;
                            cx.notify();
                        })),
                )
                .child(
                    segment("source-mode", self.t(Text::Source), self.source_mode)
                        .debug_selector(|| "source-mode".into())
                        .when(wide, |b| b.icon(Glyph::Code))
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.source_mode = true;
                            s.focus_editor(w, cx);
                            s.persist_version += 1;
                            cx.notify();
                        })),
                );
        }
        let zoom = div()
            .flex()
            .items_center()
            .gap_1()
            .when(!self.source_mode, |d| {
                let fit = Button::new("zoom-fit")
                    .debug_selector(|| "zoom-fit".into())
                    .small()
                    .compact()
                    .icon(Glyph::Fit)
                    .tooltip(self.t(Text::FitToCanvas))
                    .when(wide, |b| {
                        b.outline().h(px(28.)).label(self.t(Text::FitWindow))
                    })
                    .when(!wide, |b| b.ghost())
                    .when(self.zoom.is_none(), |b| b.text_color(rgb(ACCENT)))
                    .on_click(cx.listener(|s, _, _, cx| s.set_zoom(None, cx)));
                let actual = Button::new("zoom-actual")
                    .debug_selector(|| "zoom-actual".into())
                    .small()
                    .ghost()
                    .compact()
                    .min_w(px(48.))
                    .font_family(crate::branding::MONO)
                    .text_xs()
                    .tooltip(self.t(Text::ActualSize))
                    .disabled(self.display.is_none())
                    .label(if self.display.is_some() {
                        format!("{:.0}%", current_zoom * 100.)
                    } else {
                        "—".into()
                    })
                    .on_click(cx.listener(|s, _, _, cx| s.set_zoom(Some(1.), cx)));
                d.when(wide, |d| {
                    d.mx_1()
                        .gap_2()
                        .child(div().h(px(18.)).w(px(1.)).bg(rgb(BORDER)))
                })
                .child(fit)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .when(wide, |d| {
                            d.rounded(px(6.))
                                .border_1()
                                .border_color(rgb(BORDER))
                                .h(px(28.))
                        })
                        .child(self.zoom_button(false, current_zoom, cx))
                        .child(actual)
                        .child(self.zoom_button(true, current_zoom, cx)),
                )
            })
            .when(narrow, |d| {
                d.child(
                    Button::new("toggle-inspector")
                        .debug_selector(|| "toggle-inspector".into())
                        .small()
                        .ghost()
                        .icon(IconName::Settings2)
                        .selected(self.inspector_open)
                        .tooltip(self.t(Text::PropertiesAndExport))
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.focus.focus(w);
                            s.inspector_open = !s.inspector_open;
                            s.layers_open = false;
                            cx.notify();
                        })),
                )
            });
        let actions = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_shrink_0()
            .when(!self.parameter_mode, |d| {
                d.child(
                    Button::new("save-label")
                        .debug_selector(|| "save-label".into())
                        .small()
                        .outline()
                        .icon(Glyph::Save)
                        .tooltip(self.t(Text::Save))
                        .when(!narrow, |b| b.label(self.t(Text::Save)))
                        .disabled(self.saving)
                        .on_click(cx.listener(|s, _, w, cx| s.save(w, cx))),
                )
            })
            .when(self.design.is_some() || narrow, |d| {
                d.child(self.export_button(narrow, cx))
            });
        // The last good image stays visible on a rejected edit. Once there
        // is a diagnostic, the toolbar must not imply work is still running.
        let updating = !self.source_mode
            && self.display.is_some()
            && self.preview_error.is_none()
            && (self.stale || self.image_loading);
        toolbar = toolbar
            .child(modes)
            .child(zoom)
            .child(div().flex_1())
            .when(updating && width >= 700., |d| {
                d.child(
                    div()
                        .flex()
                        .gap_1()
                        .items_center()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(gpui_component::Icon::new(IconName::LoaderCircle).size(px(13.)))
                        .when(width >= 970., |d| d.child(self.t(Text::UpdatingPreview))),
                )
            })
            .when(!updating && width >= 970., |d| {
                let kind = if self.parameter_mode {
                    self.template_language.name()
                } else {
                    self.kind.name()
                };
                let mut meta = format!("{kind} · {} dpmm", self.options.dpmm);
                if self.design.is_none() && page_count > 0 && !self.stale {
                    meta.push_str(&format!(" · {}", self.language.page_count(page_count)));
                }
                d.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_family(crate::branding::MONO)
                        .text_color(rgb(MUTED))
                        .child(meta),
                )
            })
            .child(actions);
        let canvas = if self.source_mode && self.design.is_none() {
            if self.editable {
                div()
                    .size_full()
                    .p_4()
                    .bg(rgb(0xffffff))
                    .child(
                        Input::new(&self.editor)
                            .size_full()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(cx.theme().mono_font_size),
                    )
                    .into_any_element()
            } else {
                div()
                    .size_full()
                    .p_6()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child(self.t(Text::ReadOnlySourceHelp))
                    .into_any_element()
            }
        } else {
            self.preview_canvas(current_zoom, padding, cx)
        };
        let source_link = self.preview.as_ref().and_then(|preview| {
            if let Some(problem) = &preview.problem {
                return problem
                    .failure
                    .bytes
                    .as_ref()
                    .map(|r| (r.start, problem.input_sha256.clone()));
            }
            let report = preview.analysis.as_ref()?;
            Some((
                review_offset(report, self.page)?,
                report.input_sha256.clone(),
            ))
        });
        let mut center = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            // Keep the status outside the measured paper. A warning must
            // never hide the same ink the operator is being asked to inspect.
            .when(
                self.preview_error.is_some()
                    || (print_warnings.is_some() && !self.source_mode)
                    || (updating && narrow),
                |area| {
                    area.child(
                        div()
                            .id("preview-status")
                            .flex_shrink_0()
                            .min_w_0()
                            .mx_2()
                            .mt_1()
                            .max_h(px(80.))
                            .overflow_y_scroll()
                            .rounded_md()
                            .px_3()
                            .py_1()
                            .text_xs()
                            .text_color(rgb(if self.preview_error.is_some() || high_risk {
                                0xa22a34
                            } else if info_only {
                                ACCENT
                            } else if print_warnings.is_some() {
                                0x734103
                            } else {
                                MUTED
                            }))
                            .bg(rgb(if self.preview_error.is_some() || high_risk {
                                0xfff0f0
                            } else if info_only {
                                TINT
                            } else if print_warnings.is_some() {
                                0xfff3d6
                            } else {
                                TINT
                            }))
                            .child(if let Some(e) = &self.preview_error {
                                self.language.format(
                                    Text::PreviewNotUpdated,
                                    &[("reason", &e.display(self.language))],
                                )
                            } else if let Some(warnings) = print_warnings {
                                warnings
                            } else {
                                self.t(Text::UpdatingPreview).into()
                            })
                            .when_some(source_link, |area, (offset, digest)| {
                                let jump = self.editable && !self.stale && !self.parameter_mode;
                                area.child(
                                    Button::new("job-source-location")
                                        .label(self.t(if jump {
                                            Text::JobSourceJump
                                        } else {
                                            Text::JobSourceSnapshot
                                        }))
                                        .small()
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.inspect_source(offset, &digest, w, cx)
                                        })),
                                )
                            }),
                    )
                },
            );
        let weak = cx.weak_entity();
        center = center.child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .bg(rgb(ui::CANVAS))
                .when(!self.source_mode, |d| d.child(ui::canvas_grid()))
                .child(canvas)
                .child(
                    gpui::canvas(
                        move |bounds, _, cx| {
                            cx.defer(move |cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    if s.canvas_size != bounds.size {
                                        s.canvas_size = bounds.size;
                                        cx.notify();
                                    }
                                });
                            });
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                ),
        );
        if multi_page && !page_rail {
            center = center.child(self.page_strip(page_count, false, short, cx));
        }
        let mut content = div()
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden();
        if page_rail {
            content = content.child(self.page_strip(page_count, true, short, cx));
        }
        if wide && self.design.is_some() && !self.parameter_mode {
            content = content.child(
                div()
                    .w(px(layers_width))
                    .flex_shrink_0()
                    .h_full()
                    .bg(rgb(0xffffff))
                    .border_r_1()
                    .border_color(rgb(BORDER))
                    .child(self.layers(cx)),
            );
        }
        content = content.child(center);
        if !narrow {
            content = content.child(
                div()
                    .w(px(inspector_width))
                    .h_full()
                    .flex_shrink_0()
                    .border_l_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(0xffffff))
                    .flex()
                    .flex_col()
                    .child(div().flex_1().min_h_0().child(self.inspector(height, cx)))
                    .when(self.design.is_none(), |d| {
                        d.child(
                            div()
                                .flex_shrink_0()
                                .border_t_1()
                                .border_color(rgb(BORDER))
                                .p(if short { px(6.) } else { px(12.) })
                                .child(self.export_button(false, cx).w_full().h(px(if short {
                                    30.
                                } else {
                                    36.
                                }))),
                        )
                    }),
            );
        }
        if self.drawer_open(window) {
            let inspector = self.inspector_open;
            content = content
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(rgba(0x17243b22))
                        .occlude()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|s, _, w, cx| {
                                s.focus.focus(w);
                                s.inspector_open = false;
                                s.layers_open = false;
                                cx.notify();
                            }),
                        ),
                )
                .child(
                    div()
                        .absolute()
                        .right_0()
                        .top_0()
                        .bottom_0()
                        .w(px(280.))
                        .bg(rgb(0xffffff))
                        .shadow_lg()
                        .occlude()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .items_center()
                                .px_3()
                                .py_2()
                                .border_b_1()
                                .border_color(rgb(BORDER))
                                .child(section(if inspector {
                                    self.t(Text::PropertiesAndExportHeading)
                                } else {
                                    self.t(Text::Layers)
                                }))
                                .child(
                                    Button::new("close-inspector")
                                        .small()
                                        .ghost()
                                        .icon(IconName::Close)
                                        .on_click(cx.listener(|s, _, w, cx| {
                                            s.focus.focus(w);
                                            s.inspector_open = false;
                                            s.layers_open = false;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(div().flex_1().min_h_0().child(if inspector {
                            self.inspector(height, cx)
                        } else {
                            self.layers(cx)
                        })),
                );
        }
        div()
            .track_focus(&self.focus)
            .on_action(cx.listener(|s, _: &ScrollPageDown, w, cx| s.scroll_drawer(-1., w, cx)))
            .on_action(cx.listener(|s, _: &ScrollPageUp, w, cx| s.scroll_drawer(1., w, cx)))
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                if e.keystroke.key == "escape" && s.drawer_open(w) {
                    s.inspector_open = false;
                    s.layers_open = false;
                    s.focus.focus(w);
                    cx.stop_propagation();
                    cx.notify();
                }
                if s.focus.is_focused(w)
                    && s.design.is_some()
                    && !s.parameter_mode
                    && s.selected.is_some()
                    && !e.keystroke.modifiers.control
                    && !e.keystroke.modifiers.platform
                    && !e.keystroke.modifiers.alt
                {
                    let step = if e.keystroke.modifiers.shift { 1. } else { 0.1 };
                    let direction = match e.keystroke.key.as_str() {
                        "left" => Some((-step, 0.)),
                        "right" => Some((step, 0.)),
                        "up" => Some((0., -step)),
                        "down" => Some((0., step)),
                        _ => None,
                    };
                    if let Some((dx, dy)) = direction {
                        s.nudge(dx, dy, w, cx);
                        cx.stop_propagation();
                    } else if matches!(e.keystroke.key.as_str(), "backspace" | "delete") {
                        s.delete(w, cx);
                        cx.stop_propagation();
                    }
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .min_w_0()
            .min_h_0()
            .child(toolbar)
            .child(content)
            .children(self.operation_notice(short, cx))
    }
}

#[cfg(test)]
mod viewport_tests {
    use super::{fit_zoom, zoom_step};
    use gpui::{px, size};

    #[test]
    fn fit_respects_both_edges_and_zoom_starts_at_the_displayed_scale() {
        for (width, height, expected) in [(240., 144., 0.5), (432., 528., 2.)] {
            let fitted = fit_zoom(size(px(width), px(height)), 50.8, 50.8, 48.);
            assert!((fitted - expected).abs() < 1e-5);
            assert!(zoom_step(fitted, 0.1).unwrap() > fitted);
            assert!(zoom_step(fitted, -0.1).unwrap() < fitted);
        }
    }

    #[test]
    fn manual_zoom_never_reverses_at_or_beyond_limits() {
        for (low, high) in [(0.1, 4.), (0.04, 6.)] {
            assert_eq!(zoom_step(low, -0.1), None);
            assert_eq!(zoom_step(high, 0.1), None);
            assert!((0.1..=4.).contains(&zoom_step(low, 0.1).unwrap()));
            assert!((0.1..=4.).contains(&zoom_step(high, -0.1).unwrap()));
        }
    }
}

#[cfg(test)]
mod navigation_tests {
    use super::can_navigate;
    #[test]
    fn source_navigation_requires_matching_bytes_and_a_character_boundary() {
        let input = "一🙂\r\n^XA";
        let id =
            labelize_printer_core::engine::protocol::JobReportV2::input_digest(input.as_bytes());
        assert!(can_navigate(input, &id, input.len()));
        assert!(!can_navigate(input, &id, 1));
        assert!(!can_navigate("changed", &id, 0));
        assert!(!can_navigate(input, &id, input.len() + 1));
    }
}
