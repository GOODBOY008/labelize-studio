use crate::{
    i18n::{Language, Message, Text},
    icons::Glyph,
    studio::Studio,
    studio_worker::Preview,
    ui::{self, ACCENT, BORDER, MUTED, SURFACE, TEXT, TINT},
};
use gpui::{prelude::*, *};
use gpui_component::{
    button::{Button, ButtonVariants},
    tooltip::Tooltip,
    Disableable, Icon, IconName, Selectable, Sizable,
};
use labelize_printer::{
    preview_images::PreviewCache,
    preview_queue::PreviewQueue,
    session::{self, Draft, SessionStore, Workspace},
};
use labelize_printer_core::{
    design::DesignDocument,
    document::{self, DocumentKind},
    AppPaths, Settings,
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

enum Notice {
    Restored,
    Message(Message),
    FileError(PathBuf, Message),
    Waiting {
        activity: Option<Text>,
        tabs: String,
    },
}

enum PendingDocument {
    File(PathBuf),
    NewDesign,
}

pub struct Workbench {
    pub language: Language,
    paths: AppPaths,
    defaults: Option<Settings>,
    tabs: Vec<Entity<Studio>>,
    active: Option<String>,
    pub recent: Vec<PathBuf>,
    pub recent_info: BTreeMap<PathBuf, session::RecentInfo>,
    pub setup_dismissed: bool,
    store: Arc<SessionStore>,
    queue: Arc<PreviewQueue<Preview>>,
    images: Arc<Mutex<PreviewCache>>,
    sequence: u64,
    versions: HashMap<String, u64>,
    save_due: Option<Instant>,
    saving: bool,
    restoring: bool,
    loading: HashSet<PathBuf>,
    pending_documents: Vec<PendingDocument>,
    session_error: Option<Message>,
    recovery_warning: bool,
    notice: Option<Notice>,
    last_saved: bool,
    menu: bool,
    documents_menu: bool,
    visible: bool,
    tab_scroll: ScrollHandle,
    focus: FocusHandle,
}
impl Workbench {
    pub fn new(
        paths: AppPaths,
        language: Language,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let store = Arc::new(SessionStore::new(paths.root.clone()));
        let read = store.clone();
        let load = cx.background_executor().spawn(async move { read.load() });
        cx.spawn_in(window, async move |this, cx| {
            let (workspace, warnings) = load.await;
            let _ = this.update_in(cx, |s, window, cx| {
                s.restoring = false;
                s.recent = workspace.recent;
                s.recent_info = workspace.recent_info;
                s.setup_dismissed = workspace.setup_dismissed;
                let active = workspace.active;
                for draft in workspace.tabs {
                    s.insert(draft, window, cx);
                }
                if let Some(id) = active {
                    s.activate(&id, window, cx);
                }
                if !warnings.is_empty() {
                    s.recovery_warning = true;
                    s.session_error = Some(Message::WithDetail(
                        Text::RestorePartial,
                        warnings.join("\n"),
                    ));
                } else if !s.tabs.is_empty() {
                    s.notice = Some(Notice::Restored);
                    s.last_saved = true;
                }
                s.open_pending_documents(window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            if this.update_in(cx, |s, w, cx| s.tick(w, cx)).is_err() {
                break;
            }
        })
        .detach();
        Self {
            language,
            paths,
            defaults: None,
            tabs: Vec::new(),
            active: None,
            recent: Vec::new(),
            recent_info: BTreeMap::new(),
            setup_dismissed: false,
            store,
            queue: Arc::new(PreviewQueue::new()),
            images: Arc::new(Mutex::new(PreviewCache::default())),
            sequence: 0,
            versions: HashMap::new(),
            save_due: None,
            saving: false,
            restoring: true,
            loading: HashSet::new(),
            pending_documents: Vec::new(),
            session_error: None,
            recovery_warning: false,
            notice: None,
            last_saved: false,
            menu: false,
            documents_menu: false,
            visible: true,
            tab_scroll: ScrollHandle::default(),
            focus: cx.focus_handle(),
        }
    }
    pub fn t(&self, key: Text) -> &'static str {
        self.language.text(key)
    }
    pub fn configure(
        &mut self,
        settings: Option<&Settings>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(settings) = settings {
            self.defaults = Some(settings.clone());
        } else {
            // An unavailable service still permits local editing and preview.
            self.defaults.get_or_insert_with(Settings::default);
        }
        self.open_pending_documents(window, cx);
    }
    fn document_defaults(&self) -> Option<&Settings> {
        self.defaults.as_ref().filter(|_| !self.restoring)
    }
    fn open_pending_documents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.document_defaults().is_none() {
            return;
        }
        for document in std::mem::take(&mut self.pending_documents) {
            match document {
                PendingDocument::File(path) => self.open_path(path, window, cx),
                PendingDocument::NewDesign => self.new_design(window, cx),
            }
        }
    }
    pub fn set_language(&mut self, language: Language, cx: &mut Context<Self>) {
        self.language = language;
        for tab in &self.tabs {
            tab.update(cx, |s, cx| {
                s.language = language;
                cx.notify();
            });
        }
        cx.notify();
    }
    pub fn set_visible(&mut self, visible: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.visible = visible;
        for tab in &self.tabs {
            let active = visible && Some(&tab.read(cx).id) == self.active.as_ref();
            tab.update(cx, |s, cx| s.set_active(active, window, cx));
        }
    }
    pub fn dismiss_setup(&mut self, cx: &mut Context<Self>) {
        self.setup_dismissed = true;
        self.changed(cx);
    }
    fn active_tab(&self, cx: &App) -> Option<Entity<Studio>> {
        self.tabs
            .iter()
            .find(|t| Some(&t.read(cx).id) == self.active.as_ref())
            .cloned()
    }
    fn schedule_save(&mut self) {
        self.sequence += 1;
        self.save_due = Some(Instant::now() + Duration::from_secs(1));
    }
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.schedule_save();
        self.last_saved = false;
        cx.notify();
    }
    fn snapshot(&self, cx: &App) -> Workspace {
        Workspace {
            tabs: self.tabs.iter().map(|t| t.read(cx).snapshot(cx)).collect(),
            active: self.active.clone(),
            recent: self.recent.clone(),
            recent_info: self.recent_info.clone(),
            setup_dismissed: self.setup_dismissed,
        }
    }
    fn remember_open(&mut self, path: PathBuf, kind: DocumentKind) {
        session::remember_recent(&mut self.recent, path);
        self.recent_info.retain(|key, _| self.recent.contains(key));
        self.recent_info.insert(
            self.recent[0].clone(),
            session::RecentInfo {
                opened: chrono::Utc::now().timestamp(),
                kind,
                preview: None,
            },
        );
    }
    fn capture_preview(&mut self, doc: &Studio) {
        let Some(info) = doc.file.as_ref().and_then(|p| self.recent_info.get_mut(p)) else {
            return;
        };
        let Some(summary) = doc.saved_preview_summary() else {
            return;
        };
        if info.kind == doc.kind() && info.preview != Some(summary) {
            info.preview = Some(summary);
            self.schedule_save();
        }
    }
    fn insert(&mut self, draft: Draft, window: &mut Window, cx: &mut Context<Self>) {
        let id = draft.id.clone();
        let queue = self.queue.clone();
        let paths = self.paths.clone();
        let language = self.language;
        let images = self.images.clone();
        let tab = cx.new(|cx| Studio::new(paths, language, draft, queue, images, window, cx));
        self.versions.insert(id.clone(), 0);
        cx.observe_in(&tab, window, |s, tab, w, cx| {
            let doc = tab.read(cx);
            let id = doc.id.clone();
            let version = doc.persist_version;
            let closed = doc.close_ready;
            let file = doc.file.clone();
            if closed {
                s.remove(&id, w, cx);
                return;
            }
            if s.versions.get(&id) != Some(&version) {
                s.versions.insert(id, version);
                if let Some(path) = file {
                    if !s.recent.contains(&path) {
                        s.remember_open(path, doc.kind());
                    } else {
                        session::remember_recent(&mut s.recent, path);
                    }
                }
                s.changed(cx);
            }
            s.capture_preview(tab.read(cx));
            // Invalidate only for the visible document. Root schedules one
            // frame after notifications; refreshing here would bypass it and
            // can leave GPUI 0.2.2 painting a scene with evicted textures.
            if s.visible && s.active.as_deref() == Some(&tab.read(cx).id) {
                cx.notify();
            }
        })
        .detach();
        self.tabs.push(tab);
        self.activate(&id, window, cx);
    }
    fn activate(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.iter().position(|t| t.read(cx).id == id) else {
            return;
        };
        self.tab_scroll.scroll_to_item(index);
        let changed = self.active.as_deref() != Some(id);
        self.active = Some(id.into());
        self.queue.activate(self.active.clone());
        if changed {
            for tab in &self.tabs {
                let active = self.visible && tab.read(cx).id == id;
                tab.update(cx, |s, cx| s.set_active(active, window, cx));
            }
        }
        self.documents_menu = false;
        self.focus.focus(window);
        if let Some(tab) = self.active_tab(cx) {
            tab.update(cx, |s, cx| s.focus_editor(window, cx));
        }
        if changed {
            self.changed(cx);
        }
        cx.notify();
    }
    fn remove(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let index = self
            .tabs
            .iter()
            .position(|t| t.read(cx).id == id)
            .unwrap_or(0);
        self.queue.cancel(id);
        self.menu = false;
        self.documents_menu = false;
        self.tabs.retain(|t| t.read(cx).id != id);
        self.versions.remove(id);
        if self.active.as_deref() == Some(id) {
            self.active = None;
            if let Some(tab) = self.tabs.get(index.min(self.tabs.len().saturating_sub(1))) {
                let id = tab.read(cx).id.clone();
                self.activate(&id, window, cx);
            }
        }
        self.changed(cx);
    }
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.restoring {
            return;
        }
        if let Some(tab) = self.active_tab(cx) {
            tab.update(cx, |s, cx| s.tick(window, cx));
        }
        if !self.saving
            && self.session_error.is_none()
            && self.save_due.is_some_and(|due| Instant::now() >= due)
        {
            self.save_due = None;
            self.saving = true;
            let sequence = self.sequence;
            let snapshot = self.snapshot(cx);
            let store = self.store.clone();
            let save = cx
                .background_executor()
                .spawn(async move { store.save(sequence, snapshot) });
            cx.spawn_in(window, async move |this, cx| {
                let result = save.await;
                let _ = this.update_in(cx, |s, _, cx| {
                    s.saving = false;
                    match result {
                        Ok(()) => {
                            s.last_saved = s.sequence == sequence;
                        }
                        Err(e) => {
                            s.session_error =
                                Some(Message::WithDetail(Text::DraftSaveFailed, format!("{e:#}")));
                            s.save_due = Some(Instant::now());
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }
    pub fn resume_update_previews(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.queue.resume();
        // Re-arm any stale active document cancelled by update preparation.
        self.set_visible(self.visible, window, cx);
    }
    pub fn update_previews(&self) -> Arc<PreviewQueue<Preview>> {
        self.queue.clone()
    }
    pub fn engine_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            tab.update(cx, |s, cx| s.engine_changed(cx));
        }
        self.set_visible(self.visible, window, cx);
        cx.notify();
    }
    pub fn request_close(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        let pending: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|tab| {
                let doc = tab.read(cx);
                if doc.is_saving() || doc.is_submitting() {
                    Some(doc.title())
                } else {
                    None
                }
            })
            .collect();
        let opening = !self.loading.is_empty() || !self.pending_documents.is_empty();
        if self.restoring || opening || !pending.is_empty() {
            let activity = if self.restoring {
                Some(Text::RestoringWorkspace)
            } else if opening {
                Some(Text::OpeningFiles)
            } else {
                None
            };
            self.notice = Some(Notice::Waiting {
                activity,
                tabs: pending.join(", "),
            });
            cx.notify();
            return false;
        }
        // A failed recovery needs acknowledgement before overwriting any snapshot.
        if self.session_error.is_some() {
            cx.notify();
            return false;
        }
        self.sequence += 1;
        match self.store.save(self.sequence, self.snapshot(cx)) {
            Ok(()) => true,
            Err(e) => {
                self.session_error = Some(Message::WithDetail(
                    Text::DraftSaveBlocked,
                    format!("{e:#}"),
                ));
                cx.notify();
                false
            }
        }
    }
    pub fn new_design(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(defaults) = self.document_defaults() else {
            self.pending_documents.push(PendingDocument::NewDesign);
            return;
        };
        self.insert(Draft::new(defaults.clone()), window, cx);
        self.changed(cx);
    }
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let choice = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(self.t(Text::OpenLabelFiles).into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let paths = choice.await;
            let _ = this.update_in(cx, |s, w, cx| {
                match paths {
                    Ok(Ok(Some(paths))) => {
                        for path in paths {
                            s.open_path(path, w, cx);
                        }
                    }
                    Ok(Err(e)) => s.notice = Some(Notice::Message(e.to_string().into())),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub fn open_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(settings) = self.document_defaults().cloned() else {
            self.pending_documents.push(PendingDocument::File(path));
            return;
        };
        let path = session::canonical_path(&path);
        if let Some(tab) = self
            .tabs
            .iter()
            .find(|t| t.read(cx).file.as_ref() == Some(&path))
        {
            let doc = tab.read(cx);
            let id = doc.id.clone();
            self.remember_open(path, doc.kind());
            self.capture_preview(doc);
            if self.active.as_ref() == Some(&id) {
                self.changed(cx);
            }
            self.activate(&id, window, cx);
            return;
        }
        if !self.loading.insert(path.clone()) {
            return;
        }
        let target = path.clone();
        let read = cx.background_executor().spawn(async move {
            let bytes = document::read_input(&target)?;
            let kind = DocumentKind::detect(&target, &bytes)?;
            let mut draft = Draft::open_file(settings, kind);
            draft.design = if draft.kind == DocumentKind::Design {
                let d: DesignDocument = serde_json::from_slice(&bytes)?;
                d.validate(draft.options.dpmm)?;
                Some(d)
            } else {
                None
            };
            draft.fingerprint = Some(session::digest(&bytes));
            draft.file = Some(target);
            draft.source = if draft.design.is_none() {
                bytes
            } else {
                Vec::new()
            };
            draft.dirty = false;
            draft.selected = draft
                .design
                .as_ref()
                .and_then(|d| (!d.objects.is_empty()).then_some(0));
            Ok::<_, anyhow::Error>(draft)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.loading.remove(&path);
                match result {
                    Ok(draft) => {
                        s.remember_open(path, draft.kind);
                        s.insert(draft, w, cx);
                    }
                    Err(e) => {
                        let message = if e.is::<document::UnsupportedBarTender>() {
                            Text::BarTenderExport.into()
                        } else {
                            Message::Diagnostic(format!("{e:#}"))
                        };
                        s.notice = Some(Notice::FileError(path, message));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = self.active_tab(cx) {
            t.update(cx, |s, cx| s.save(window, cx));
        }
    }
    pub fn save_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = self.active_tab(cx) {
            t.update(cx, |s, cx| s.save_as(true, window, cx));
        }
    }
    pub fn export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = self.active_tab(cx) {
            t.update(cx, |s, cx| s.export(window, cx));
        }
    }
    pub fn history(&mut self, redo: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab(cx) {
            tab.update(cx, |s, cx| s.history(redo, window, cx));
        }
    }
    pub fn close_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = self.active_tab(cx) {
            t.update(cx, |s, cx| s.request_tab_close(window, cx));
        }
    }
    pub fn cycle_tab(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.tabs.len();
        if n == 0 {
            return;
        }
        let current = self
            .tabs
            .iter()
            .position(|t| Some(&t.read(cx).id) == self.active.as_ref())
            .unwrap_or(0);
        let i = (current + if back { n - 1 } else { 1 }) % n;
        let id = self.tabs[i].read(cx).id.clone();
        self.activate(&id, window, cx);
    }
    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    fn start_page(&self, narrow: bool, short: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = narrow || short;
        let intro = div()
            .flex()
            .gap_3()
            .when(narrow, |d| d.flex_col())
            .when(!narrow, |d| d.items_center())
            .child(
                div()
                    .min_w_0()
                    .when(!narrow, |d| d.flex_1())
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .font_family(crate::branding::DISPLAY)
                            .text_size(px(14.))
                            .child(self.t(Text::StartWithLabel)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(self.t(Text::OnDevice)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
                    .child(
                        Button::new("empty-open")
                            .outline()
                            .small()
                            .h(px(32.))
                            .icon(IconName::FolderOpen)
                            .label(self.t(Text::OpenFile))
                            .on_click(cx.listener(|s, _, w, cx| s.open(w, cx))),
                    )
                    .child(
                        Button::new("empty-new")
                            .debug_selector(|| "empty-new".into())
                            .small()
                            .h(px(32.))
                            .primary()
                            .icon(IconName::Plus)
                            .label(self.t(Text::NewDesign))
                            .disabled(self.restoring)
                            .on_click(cx.listener(|s, _, w, cx| s.new_design(w, cx))),
                    ),
            );
        let drop_zone = div()
            .id("start-drop-zone")
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .py(if compact { px(10.) } else { px(18.) })
            .px_2()
            .rounded(px(6.))
            .bg(rgb(SURFACE))
            .border_1()
            .border_dashed()
            .border_color(rgb(0x8694ae))
            .cursor_pointer()
            .hover(|d| d.bg(rgb(TINT)).border_color(rgb(ACCENT)))
            .drag_over::<ExternalPaths>(|d, _, _, _| d.bg(rgb(TINT)).border_color(rgb(ACCENT)))
            .on_click(cx.listener(|s, _, w, cx| s.open(w, cx)))
            .when(!short, |d| d.child(label_illustration()))
            .child(div().text_size(px(13.)).child(self.t(Text::DropFiles)))
            .child(
                div().flex().flex_wrap().justify_center().gap_1().children(
                    [
                        "ZPL",
                        "EPL",
                        "TSPL",
                        "CPCL",
                        "DPL",
                        ".prn",
                        ".labelize.json",
                    ]
                    .into_iter()
                    .map(|name| {
                        div()
                            .px_2()
                            .font_family(crate::branding::MONO)
                            .py(px(1.))
                            .text_xs()
                            .rounded_sm()
                            .border_1()
                            .border_color(rgb(BORDER))
                            .bg(rgb(0xffffff))
                            .text_color(rgb(MUTED))
                            .when(name == ".labelize.json", |d| {
                                d.bg(rgb(TINT)).text_color(rgb(ui::PRIMARY))
                            })
                            .child(name)
                    }),
                ),
            );
        let card = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_3()
            .p(if compact { px(12.) } else { px(16.) })
            .rounded(px(8.))
            .bg(rgb(0xffffff))
            .border_1()
            .border_color(rgb(BORDER))
            .child(intro)
            .child(div().h(px(1.)).bg(rgb(BORDER)))
            .child(drop_zone);
        let mut recent = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .overflow_hidden()
            .rounded(px(8.))
            .bg(rgb(0xffffff))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .h(px(44.))
                    .px_4()
                    .flex()
                    .items_center()
                    .gap_2()
                    .bg(rgb(SURFACE))
                    .child(
                        Icon::new(Glyph::History)
                            .size(px(16.))
                            .text_color(rgb(MUTED)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.t(Text::RecentFiles)),
                    )
                    .when(!self.recent.is_empty(), |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(ui::file_count(self.language, self.recent.len())),
                        )
                    })
                    .when(self.recent.len() > 3, |d| {
                        d.child(
                            Button::new("all-recent")
                                .small()
                                .ghost()
                                .text_color(rgb(ACCENT))
                                .label(self.t(Text::AllRecent))
                                .on_click(|_, w, cx| {
                                    w.dispatch_action(Box::new(ui::ShowRecent), cx)
                                }),
                        )
                    }),
            );
        if self.recent.is_empty() {
            recent = recent.child(
                div()
                    .p_4()
                    .text_color(rgb(MUTED))
                    .text_sm()
                    .child(self.t(Text::RecentEmptyHint)),
            );
        }
        for (index, path) in self.recent.iter().take(3).enumerate() {
            let file = path.clone();
            recent = recent.child(
                ui::file_row(
                    index,
                    path,
                    self.language,
                    self.recent_info.get(path),
                    ui::FileRow::Start,
                    !narrow,
                )
                .child(
                    Icon::new(IconName::ArrowRight)
                        .size(px(14.))
                        .text_color(rgb(MUTED)),
                )
                .on_click(cx.listener(move |s, _, w, cx| s.open_path(file.clone(), w, cx))),
            );
        }
        div()
            .flex_1()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .bg(rgb(ui::CANVAS))
            .child(ui::canvas_grid())
            .child(
                div()
                    .id("empty-workspace-scroll")
                    .debug_selector(|| "start-scroll".into())
                    .size_full()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .items_center()
                    .p(if compact { px(12.) } else { px(24.) })
                    .child(
                        div()
                            .debug_selector(|| "start-cards".into())
                            .flex_shrink_0()
                            .my_auto()
                            .w_full()
                            .max_w(px(760.))
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(card)
                            .child(recent),
                    ),
            )
    }

    pub fn status(&self, narrow: bool, cx: &App) -> Div {
        let busy = self.restoring || !self.loading.is_empty();
        let status = if self.restoring {
            Text::RestoringWorkspaceProgress
        } else if !self.loading.is_empty() {
            Text::OpeningFilesProgress
        } else if self.last_saved {
            Text::WorkspaceSaved
        } else {
            Text::DraftAutosave
        };
        let label = self.t(status);
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_3()
            .overflow_hidden()
            .when_some(self.active_tab(cx), |d, tab| {
                d.child(tab.read(cx).page_info(narrow))
            })
            .when(self.session_error.is_none(), |d| {
                d.child(
                    div()
                        .id("draft-status")
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            Icon::new(if busy {
                                IconName::LoaderCircle
                            } else if self.last_saved {
                                IconName::CircleCheck
                            } else {
                                IconName::Info
                            })
                            .size(px(13.))
                            .text_color(rgb(ACCENT)),
                        )
                        .when(!narrow || busy || self.is_empty(), |d| {
                            d.child(div().min_w_0().truncate().child(label))
                        })
                        .tooltip(move |w, cx| Tooltip::new(label).build(w, cx)),
                )
            })
    }
}

// A folded paper label is a screen-space affordance, never exported label ink.
fn label_illustration() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |bounds, _, window, _| {
            let rect =
                |x, y, w, h| Bounds::new(bounds.origin + point(px(x), px(y)), size(px(w), px(h)));
            window.paint_quad(quad(
                rect(2., 1., 36., 46.),
                px(2.),
                rgb(0xffffff),
                px(1.),
                rgb(0xb0bdd5),
                BorderStyle::Solid,
            ));
            for i in 0..11 {
                window.paint_quad(fill(
                    rect(26., 2. + i as f32, i as f32 + 1., 1.),
                    rgb(ACCENT),
                ));
            }
            for (y, w) in [(17., 17.), (21., 24.)] {
                window.paint_quad(fill(rect(8., y, w, 1.5), rgb(MUTED)));
            }
            let mut x = 8.;
            for width in [1., 2., 1., 1., 3., 1., 2., 1., 1., 2.] {
                window.paint_quad(fill(rect(x, 28., width, 11.), rgb(TEXT)));
                x += width + 1.;
            }
        },
    )
    .w(px(40.))
    .h(px(48.))
    .flex_shrink_0()
}

impl Render for Workbench {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let narrow = window.viewport_size().width < px(700.);
        let short = window.viewport_size().height < px(500.);
        let active = self.active_tab(cx);
        let tab_height = px(if short { 32. } else { 36. });
        // GPUI scroll_to_item uses the previous frame's overflow and bounds.
        // A restored workspace can populate the entire strip on its first frame.
        if self.tabs.len() > 1 && self.tab_scroll.bounds().size.width == px(0.) {
            cx.defer_in(window, |s, _, cx| {
                if s.tab_scroll.bounds().size.width == px(0.) {
                    return;
                }
                if let Some(i) = s
                    .tabs
                    .iter()
                    .position(|t| Some(&t.read(cx).id) == s.active.as_ref())
                {
                    s.tab_scroll.scroll_to_item(i);
                    cx.notify();
                }
            });
        }
        let tabs = div()
            .id("document-tabs-scroll")
            .flex_initial()
            .min_w_0()
            .h_full()
            .overflow_x_scroll()
            .track_scroll(&self.tab_scroll)
            .flex()
            .items_center()
            .gap_1()
            .children(self.tabs.iter().enumerate().map(|(i, tab)| {
                let doc = tab.read(cx);
                let id = doc.id.clone();
                let close = tab.clone();
                let current = Some(&id) == self.active.as_ref();
                let title = doc.title();
                let path = doc
                    .file
                    .as_ref()
                    .map_or_else(|| title.clone(), |p| p.to_string_lossy().into_owned());
                let label = if narrow || title.chars().count() > 27 {
                    title
                        .strip_suffix(".labelize.json")
                        .filter(|name| !name.is_empty())
                        .unwrap_or(&title)
                        .to_owned()
                } else {
                    title
                };
                div()
                    .id(("document-tab", i))
                    .debug_selector(move || format!("document-tab-{i}"))
                    .tooltip(move |w, cx| Tooltip::new(path.clone()).max_w(px(400.)).build(w, cx))
                    .flex_shrink_0()
                    .h(px(28.))
                    .rounded(px(6.))
                    .min_w(px(136.))
                    .max_w(px(240.))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if current { rgb(BORDER) } else { rgb(SURFACE) })
                    .text_color(rgb(if current { TEXT } else { MUTED }))
                    .when(current, |d| {
                        d.bg(rgb(0xffffff)).font_weight(FontWeight::MEDIUM)
                    })
                    .when(!current, |d| {
                        d.hover(|d| d.bg(rgb(TINT)).text_color(rgb(TEXT)))
                    })
                    .child(
                        Icon::new(if doc.kind() == DocumentKind::Design {
                            Glyph::Design
                        } else {
                            Glyph::Document
                        })
                        .size(px(15.))
                        .text_color(rgb(if current {
                            ACCENT
                        } else {
                            MUTED
                        })),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_family(crate::branding::MONO)
                            .min_w_0()
                            .truncate()
                            .flex_1()
                            .child(label),
                    )
                    .when(doc.dirty, |d| {
                        d.child(div().size(px(6.)).rounded_full().bg(rgb(ACCENT)))
                    })
                    .child(
                        Button::new(("close-tab", i))
                            .xsmall()
                            .ghost()
                            .icon(IconName::Close)
                            .tooltip(self.t(Text::CloseTab))
                            .on_click(move |_, w, cx| {
                                cx.stop_propagation();
                                close.update(cx, |s, cx| s.request_tab_close(w, cx));
                            }),
                    )
                    .on_click(cx.listener(move |s, _, w, cx| s.activate(&id, w, cx)))
            }));
        let tabbar = div()
            .px_2()
            .h(tab_height)
            .flex()
            .items_center()
            .flex_shrink_0()
            .bg(rgb(SURFACE))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(tabs)
            .child(
                Button::new("new-tab")
                    .debug_selector(|| "new-tab".into())
                    .small()
                    .ghost()
                    .icon(IconName::Plus)
                    .tooltip(self.t(Text::NewDesign))
                    .disabled(self.restoring)
                    .on_click(cx.listener(|s, _, w, cx| s.new_design(w, cx))),
            )
            .child(
                Button::new("document-list")
                    .small()
                    .ghost()
                    .icon(IconName::ChevronDown)
                    .selected(self.documents_menu)
                    .tooltip(self.t(Text::AllTabs))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.documents_menu = !s.documents_menu;
                        s.menu = false;
                        cx.notify();
                    })),
            );
        let tabbar = tabbar
            .child(div().flex_1())
            .when(
                window.viewport_size().width >= px(1100.) && self.tabs.len() <= 4,
                |d| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .mr_3()
                            .child(self.t(Text::DraftScope)),
                    )
                },
            )
            .child(
                Button::new("open-label")
                    .small()
                    .ghost()
                    .icon(IconName::FolderOpen)
                    .tooltip(self.t(Text::OpenFile))
                    .when(!narrow, |b| b.label(self.t(Text::OpenFile)))
                    .on_click(cx.listener(|s, _, w, cx| s.open(w, cx))),
            )
            .child(
                Button::new("document-menu")
                    .small()
                    .ghost()
                    .icon(IconName::Ellipsis)
                    .selected(self.menu)
                    .tooltip(self.t(Text::MoreActions))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.menu = !s.menu;
                        s.documents_menu = false;
                        cx.notify();
                    })),
            );
        let mut root = div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                if e.keystroke.key == "escape" && (s.menu || s.documents_menu) {
                    s.menu = false;
                    s.documents_menu = false;
                    s.focus.focus(w);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .min_w_0()
            .when(active.is_some(), |d| d.child(tabbar));
        if let Some(error) = &self.session_error {
            root = root.child(
                div()
                    .p_3()
                    .bg(rgb(0xffeeee))
                    .text_xs()
                    .child(error.display(self.language))
                    .child(
                        Button::new("retry-session")
                            .small()
                            .label(if self.recovery_warning {
                                self.t(Text::KeepSnapshots)
                            } else {
                                self.t(Text::RetryDraftSave)
                            })
                            .on_click(cx.listener(|s, _, _, cx| {
                                // Preserve a complete forensic copy before acknowledging recovery errors.
                                let root = s.paths.root.join("workspace-v2");
                                let archive = s
                                    .paths
                                    .root
                                    .join(format!("workspace-recovery-{}", uuid::Uuid::new_v4()));
                                let result = if s.recovery_warning && root.exists() {
                                    std::fs::rename(&root, archive)
                                } else {
                                    Ok(())
                                };
                                match result {
                                    Ok(()) => {
                                        s.session_error = None;
                                        s.recovery_warning = false;
                                        s.changed(cx);
                                    }
                                    Err(e) => s.session_error = Some(e.to_string().into()),
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        if let Some(notice) = &self.notice {
            let message = match notice {
                Notice::Restored => self.t(Text::WorkspaceRestored).to_owned(),
                Notice::Message(message) => message.display(self.language),
                Notice::FileError(path, error) => self.language.format(
                    Text::OutputLocationError,
                    &[
                        ("path", &path.display().to_string()),
                        ("detail", &error.display(self.language)),
                    ],
                ),
                Notice::Waiting { activity, tabs } => self.language.format(
                    Text::WaitBeforeClosing,
                    &[(
                        "activity",
                        activity.map_or(tabs.as_str(), |text| self.t(text)),
                    )],
                ),
            };
            root = root.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .bg(rgb(TINT))
                    .child(div().flex_1().child(message.to_owned()))
                    .child(
                        Button::new("dismiss-workspace-notice")
                            .small()
                            .ghost()
                            .icon(IconName::Close)
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.notice = None;
                                cx.notify();
                            })),
                    ),
            );
        }
        if let Some(active) = active {
            root = root.child(div().flex_1().min_h_0().min_w_0().child(active));
        } else {
            root = root.child(self.start_page(narrow, short, cx));
        }
        if self.menu || self.documents_menu {
            root = root.child(div().absolute().inset_0().occlude().on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, _, w, cx| {
                    s.focus.focus(w);
                    s.menu = false;
                    s.documents_menu = false;
                    cx.notify();
                }),
            ));
            let mut menu = div()
                .id("workspace-menu")
                .absolute()
                .top(tab_height)
                .right(px(12.))
                .w(px(260.))
                .max_h((window.viewport_size().height - px(150.)).min(px(320.)))
                .overflow_y_scroll()
                .occlude()
                .p_2()
                .flex()
                .flex_col()
                .gap_1()
                .rounded_lg()
                .bg(rgb(0xffffff))
                .border_1()
                .border_color(rgb(BORDER))
                .shadow_lg();
            if self.documents_menu {
                for (i, tab) in self.tabs.iter().enumerate() {
                    let doc = tab.read(cx);
                    let id = doc.id.clone();
                    menu =
                        menu.child(
                            Button::new(("switch-document", i))
                                .ghost()
                                .w_full()
                                .justify_start()
                                .selected(self.active.as_ref() == Some(&id))
                                .tooltip(doc.file.as_ref().map_or_else(
                                    || doc.title(),
                                    |p| p.to_string_lossy().into_owned(),
                                ))
                                .child(div().max_w(px(200.)).truncate().child(doc.title()))
                                .when(doc.dirty, |b| {
                                    b.child(div().size(px(6.)).rounded_full().bg(rgb(ACCENT)))
                                })
                                .on_click(cx.listener(move |s, _, w, cx| s.activate(&id, w, cx))),
                        );
                }
            } else {
                menu = menu
                    .child(
                        Button::new("menu-open")
                            .ghost()
                            .justify_start()
                            .label(self.t(Text::OpenFileDialog))
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.menu = false;
                                s.focus.focus(w);
                                s.open(w, cx);
                            })),
                    )
                    .child(
                        Button::new("menu-new")
                            .ghost()
                            .justify_start()
                            .label(self.t(Text::NewDesign))
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.menu = false;
                                s.focus.focus(w);
                                s.new_design(w, cx);
                            })),
                    )
                    .child(
                        Button::new("menu-save-as")
                            .ghost()
                            .justify_start()
                            .label(self.t(Text::SaveAs))
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.menu = false;
                                s.focus.focus(w);
                                s.save_as(w, cx);
                            })),
                    )
                    .child(
                        Button::new("menu-close")
                            .ghost()
                            .justify_start()
                            .label(self.t(Text::CloseTab))
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.menu = false;
                                s.focus.focus(w);
                                s.close_tab(w, cx);
                            })),
                    );
            }
            root = root.child(menu);
        }
        root.on_drop(cx.listener(|s, paths: &ExternalPaths, w, cx| {
            for path in paths.paths() {
                s.open_path(path.clone(), w, cx);
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{AppPaths, Language, Workbench};
    use gpui::{px, size, AppContext, Entity, Modifiers, TestAppContext, VisualTestContext};

    fn small_workspace(
        cx: &mut TestAppContext,
    ) -> (tempfile::TempDir, Entity<Workbench>, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        let directory = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(directory.path().to_owned()).unwrap();
        let mut workbench = None;
        let (_, cx) = cx.add_window_view(|w, cx| {
            let view = cx.new(|cx| Workbench::new(paths, Language::English, w, cx));
            view.update(cx, |s, cx| s.configure(None, w, cx));
            workbench = Some(view.clone());
            gpui_component::Root::new(view, w, cx)
        });
        // The navigation rail and title bar take 56 and 34 pixels respectively.
        cx.simulate_resize(size(px(424.), px(326.)));
        cx.run_until_parked();
        (directory, workbench.unwrap(), cx)
    }

    #[gpui::test]
    fn cycling_documents_reveals_the_active_tab(cx: &mut TestAppContext) {
        let (_directory, workbench, cx) = small_workspace(cx);
        let scroll = cx.update(|w, cx| {
            workbench.update(cx, |s, cx| {
                assert!(s.is_empty());
                for _ in 0..5 {
                    s.new_design(w, cx);
                }
                s.tab_scroll.clone()
            })
        });
        cx.run_until_parked();
        assert!(scroll.offset().x < px(0.));
        let last = scroll.bounds_for_item(4).unwrap();
        assert!(last.right() + scroll.offset().x <= scroll.bounds().right() + px(1.));
        cx.update(|w, cx| workbench.update(cx, |s, cx| s.cycle_tab(false, w, cx)));
        cx.run_until_parked();
        assert_eq!(scroll.offset().x, px(0.));
    }

    #[gpui::test]
    fn plus_follows_short_tab_strips_and_fit_only_resets_the_active_document(
        cx: &mut TestAppContext,
    ) {
        let (_directory, workbench, cx) = small_workspace(cx);
        cx.simulate_resize(size(px(1300.), px(900.)));
        cx.update(|w, cx| {
            workbench.update(cx, |s, cx| {
                for zoom in [1.2, 0.7] {
                    let mut draft = super::Draft::new(Default::default());
                    draft.zoom = Some(zoom);
                    s.insert(draft, w, cx);
                }
            })
        });
        cx.run_until_parked();
        let last = cx.debug_bounds("document-tab-1").unwrap();
        let plus = cx.debug_bounds("new-tab").unwrap();
        assert!(
            plus.left() >= last.right() - px(1.) && plus.left() - last.right() < px(10.),
            "{last:?}, {plus:?}"
        );
        click(cx, "zoom-fit");
        let session = cx.update(|_, cx| workbench.read(cx).snapshot(cx));
        assert_eq!(session.tabs[0].zoom, Some(1.2));
        assert_eq!(session.tabs[1].zoom, None);
    }

    #[gpui::test]
    fn wheel_scroll_reaches_output_folder_in_docked_inspector(cx: &mut TestAppContext) {
        let (_directory, workbench, cx) = small_workspace(cx);
        cx.simulate_resize(size(px(1092.), px(786.)));
        cx.update(|w, cx| workbench.update(cx, |s, cx| s.new_design(w, cx)));
        cx.run_until_parked();
        let panel = cx.debug_bounds("document-inspector-scroll").unwrap();
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: panel.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-3000.))),
            ..Default::default()
        });
        let folder = cx.debug_bounds("document-folder").unwrap();
        assert!(panel.contains(&folder.center()));
    }

    #[gpui::test]
    fn start_and_open_drawers_in_small_windows(cx: &mut TestAppContext) {
        let (_directory, workbench, cx) = small_workspace(cx);
        let drawer_open = |cx: &mut VisualTestContext| {
            cx.update(|w, cx| {
                workbench
                    .read(cx)
                    .active_tab(cx)
                    .unwrap()
                    .read(cx)
                    .drawer_open(w)
            })
        };
        for id in ["empty-new", "toggle-layers", "toggle-inspector"] {
            let bounds = cx
                .debug_bounds(id)
                .unwrap_or_else(|| panic!("missing {id}"));
            cx.simulate_click(bounds.center(), Modifiers::default());
            cx.run_until_parked();
            if id != "empty-new" {
                assert!(drawer_open(cx), "{id}");
                cx.simulate_keystrokes("escape");
                assert!(!drawer_open(cx));
            }
        }
    }

    fn click(cx: &mut VisualTestContext, id: &'static str) {
        let bounds = cx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("missing {id}"));
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn start_and_inspector_fit_both_languages(cx: &mut TestAppContext) {
        let (directory, workbench, cx) = small_workspace(cx);
        // Content area of the default 1280 × 820 macOS window.
        cx.simulate_resize(size(px(1280.), px(786.)));
        cx.run_until_parked();
        let start = cx.debug_bounds("start-scroll").unwrap();
        let cards = cx.debug_bounds("start-cards").unwrap();
        assert!((cards.center().y - start.center().y).abs() < px(2.));
        cx.update(|w, cx| {
            workbench.update(cx, |s, cx| {
                let mut draft =
                    super::Draft::open_file(Default::default(), super::DocumentKind::Zpl);
                draft.design = None;
                draft.selected = None;
                draft.source = b"^XA^FO20,10^FDlabel^FS^XZ".to_vec();
                s.insert(draft, w, cx);
            })
        });
        for &lang in Language::ALL {
            cx.update(|_, cx| workbench.update(cx, |s, cx| s.set_language(lang, cx)));
            cx.run_until_parked();
            let panel = cx.debug_bounds("document-inspector-scroll").unwrap();
            let width = cx.debug_bounds("document-field-0").unwrap();
            let height = cx.debug_bounds("document-field-1").unwrap();
            assert!(
                width.size.width >= px(100.) && width.right() < height.left(),
                "{width:?} {height:?}"
            );
            assert!(height.size.width >= px(100.) && height.right() <= panel.right());
            let pdf = cx.debug_bounds("export-format-0").unwrap();
            assert!(pdf.size.width >= px(100.), "{pdf:?}");
            let export = cx.debug_bounds("export-document").unwrap();
            assert!(panel.bottom() <= export.top() && export.bottom() <= px(786.));
            let destination = cx.debug_bounds("document-output-path").unwrap();
            assert!(
                destination.bottom() <= panel.bottom() && destination.top() >= panel.top(),
                "{destination:?} {panel:?}"
            );
            click(cx, "source-mode");
            assert!(cx.update(|_, cx| workbench.read(cx).snapshot(cx).tabs[0].source_mode));
            click(cx, "preview-mode");
            assert!(!cx.update(|_, cx| workbench.read(cx).snapshot(cx).tabs[0].source_mode));
        }
        click(cx, "document-paper-1");
        click(cx, "document-dpmm-12");
        click(cx, "export-format-1");
        assert!(cx.debug_bounds("document-png-scale-3").is_none());
        click(cx, "document-render-mode-1");
        click(cx, "document-png-scale-3");
        let workspace = cx.update(|_, cx| workbench.read(cx).snapshot(cx));
        let store = super::SessionStore::new(directory.path().to_owned());
        store.save(1, workspace).unwrap();
        let (mut restored, warnings) = store.load();
        assert!(warnings.is_empty());
        let draft = restored.tabs.remove(0);
        assert_eq!(draft.options.dpmm, 12);
        assert_eq!(
            draft.options.render_mode,
            labelize_printer_core::RenderMode::Vector
        );
        assert_eq!(draft.options.png_scale, 3);
        assert_eq!(
            draft.options.format,
            labelize_printer_core::OutputFormat::Png
        );
        assert_eq!(
            draft.options.job_policy.paper,
            labelize_printer_core::engine::protocol::PaperMode::Fixed
        );
    }

    #[gpui::test]
    fn measurement_labels_and_zoom_actions_fit_both_languages(cx: &mut TestAppContext) {
        let (_directory, workbench, cx) = small_workspace(cx);
        cx.simulate_resize(size(px(1440.), px(1024.)));
        cx.run_until_parked();
        click(cx, "empty-new");
        for &lang in Language::ALL {
            cx.update(|_, cx| workbench.update(cx, |s, cx| s.set_language(lang, cx)));
            cx.run_until_parked();
            let panel = cx.debug_bounds("document-inspector-scroll").unwrap();
            for (key, value) in [
                ("measurement-label-2", "measurement-value-2"),
                ("measurement-label-3", "measurement-value-3"),
                ("measurement-label-4", "measurement-value-4"),
                ("measurement-label-5", "measurement-value-5"),
            ] {
                let label = cx.debug_bounds(key).unwrap();
                let field = cx.debug_bounds(value).unwrap();
                assert!(
                    label.right() <= field.left() && label.size.height < px(23.),
                    "{label:?} / {field:?}"
                );
                assert!(field.size.width >= px(70.) && field.right() <= panel.right());
                if lang == Language::English {
                    assert!(label.size.width >= px(40.));
                }
            }
            let fit = cx.debug_bounds("zoom-fit").unwrap();
            let actual = cx.debug_bounds("zoom-actual").unwrap();
            assert!(fit.right() < actual.left());
        }
    }

    #[gpui::test]
    fn barcode_tools_layers_and_history_use_the_active_design(cx: &mut TestAppContext) {
        use labelize_printer_core::design::ObjectKind;
        let (_directory, workbench, cx) = small_workspace(cx);
        cx.simulate_resize(size(px(1224.), px(738.)));
        cx.run_until_parked();
        click(cx, "empty-new");
        let objects = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                workbench.read(cx).snapshot(cx).tabs[0]
                    .design
                    .take()
                    .unwrap()
                    .objects
            })
        };
        let initial = objects(cx);
        assert!(cx.debug_bounds("add-barcode-0").is_none());
        click(cx, "barcode-menu");
        for id in ["add-barcode-0", "add-barcode-6", "add-barcode-9"] {
            let bounds = cx.debug_bounds(id).unwrap();
            assert!(bounds.size.width > px(80.), "{bounds:?}");
        }
        let expanded = cx.debug_bounds("layer-0").unwrap();
        click(cx, "add-barcode-6");
        assert!(cx.debug_bounds("layer-0").unwrap().top() < expanded.top());
        assert_eq!(objects(cx).last().unwrap().kind, ObjectKind::Qr);
        click(cx, "undo-design");
        assert_eq!(objects(cx), initial);
        click(cx, "redo-design");
        let last = objects(cx).len() - 1;
        assert_eq!(last, 1);
        click(cx, "layer-visible-1");
        assert!(!objects(cx)[last].style.visible);
        click(cx, "layer-lock-1");
        assert!(objects(cx)[last].style.locked);
        click(cx, "layer-0");
        assert_eq!(
            cx.update(|_, cx| workbench.read(cx).snapshot(cx).tabs[0].selected),
            Some(0)
        );
    }
}
