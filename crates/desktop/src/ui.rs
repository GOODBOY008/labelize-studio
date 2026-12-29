#[path = "ui_updates.rs"]
mod update_ui;
use crate::branding;
use crate::i18n::{Language, Message, Preferences, Text};
use crate::worker::{self, Activity, Event, Work};
use gpui::{prelude::*, *};
#[cfg(windows)]
use gpui_component::select::{Select, SelectEvent, SelectState};
use gpui_component::{
    button::{Button, ButtonVariant, ButtonVariants},
    dialog::DialogButtonProps,
    input::{Input, InputState},
    menu::{DropdownMenu, PopupMenuItem},
    scroll::{ScrollableElement, Scrollbar, ScrollbarShow},
    Disableable, Icon, IconName, Root, Selectable, Sizable, TitleBar, WindowExt as _,
};
use labelize_printer_core::{
    approval::Consent, document::DocumentKind, AppPaths, Decision, HoldReason, JobFilter,
    JobRecord, JobState, OutputFormat, PrintJobInput, RenderMode, Settings, Snapshot,
};
use std::{
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
};

actions!(
    labelize_printer,
    [
        ShowStudio,
        OpenLabel,
        NewLabel,
        SaveLabel,
        SaveLabelAs,
        ExportLabel,
        CloseLabel,
        NextLabel,
        PreviousLabel,
        UndoLabel,
        RedoLabel,
        ShowRecent,
        ShowSetup,
        ShowSettings,
        ShowJobs,
        ScrollPageUp,
        ScrollPageDown
    ]
);

pub(crate) const ACCENT: u32 = 0x1363df;
pub(crate) const TINT: u32 = 0xe8f1ff;
pub(crate) const TEXT: u32 = 0x172b46;
pub(crate) const MUTED: u32 = 0x536982;
pub(crate) const BORDER: u32 = 0xdce5ef;
pub(crate) const SURFACE: u32 = 0xf3f7fc;

pub(crate) fn sidebar_width(width: Pixels) -> Pixels {
    // Keep enough space for the canvas when both designer panels are docked.
    if width < px(1120.) {
        px(56.)
    } else {
        px(188.)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Studio,
    Recent,
    Setup,
    Settings,
    Updates,
    Jobs,
}

impl Page {
    fn title(self, language: Language) -> &'static str {
        match self {
            Self::Studio => language.text(Text::Studio),
            Self::Recent => language.text(Text::RecentFiles),
            Self::Setup => language.text(Text::Setup),
            Self::Settings => language.text(Text::Settings),
            Self::Updates => language.text(Text::SoftwareUpdate),
            Self::Jobs => language.text(Text::Jobs),
        }
    }

    fn description(self, language: Language) -> &'static str {
        match self {
            Self::Studio => language.text(Text::StudioDescription),
            Self::Recent => language.text(Text::RecentFilesDescription),
            Self::Setup => language.text(Text::SetupDescription),
            Self::Settings => language.text(Text::SettingsDescription),
            Self::Updates => language.text(Text::SoftwareUpdateDescription),
            Self::Jobs => language.text(Text::JobsDescription),
        }
    }
}

pub struct PrinterApp {
    studio: Entity<crate::workbench::Workbench>,
    page: Page,
    focus: FocusHandle,
    scroll: ScrollHandle,
    logo: Arc<Image>,
    font: Font,
    preferences: Preferences,
    preferences_path: PathBuf,
    updates: crate::updates::Updates,
    update_after_save: bool,
    snapshot: Option<Snapshot>,
    connection_error: Option<String>,
    output_dir: Entity<InputState>,
    width: Entity<InputState>,
    height: Entity<InputState>,
    #[cfg(windows)]
    driver: Entity<SelectState<Vec<SharedString>>>,
    draft: Settings,
    commands: mpsc::Sender<Work>,
    notice: Option<Result<Message, Message>>,
    activity: Option<Activity>,
    modal: bool,
    paths: AppPaths,
    held_preview: Option<tempfile::TempDir>,
    jobs_search: Entity<InputState>,
    expanded_job: Option<String>,
}

/// A shared scrollable confirmation keeps all affected pages and the
/// destination visible, including on platforms with a fixed-width prompt.
pub(crate) fn review_labels(consent: Consent) -> (Text, Text) {
    match consent {
        Consent::MissingBarcodes => (Text::MissingBarcodeTitle, Text::ConfirmMissingBarcodes),
        Consent::DamagedBarcodes => (Text::DamagedBarcodeTitle, Text::ConfirmDamagedBarcodes),
        Consent::MissingAndDamagedBarcodes => (Text::MixedBarcodeTitle, Text::ConfirmMixedBarcodes),
        Consent::Warnings | Consent::NoWarnings => (Text::ReviewPrint, Text::AcceptWarning),
    }
}

/// Read the immutable submitted bytes on demand. Never use the current
/// template, edited tab or original path as a substitute for these bytes.
pub(crate) fn show_input_snapshot<T: 'static>(
    load: impl FnOnce() -> anyhow::Result<Vec<u8>> + Send + 'static,
    digest: String,
    offset: usize,
    language: Language,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    let task = cx.background_executor().spawn(async move {
        let data = load().ok()?;
        input_excerpt(&data, &digest, offset)
    });
    cx.spawn_in(window, async move |this, cx| {
        let body = task
            .await
            .unwrap_or_else(|| language.text(Text::JobSnapshotUnavailable).into());
        let title = language.format(Text::JobSnapshotTitle, &[("offset", &offset.to_string())]);
        let _ = this.update_in(cx, |_, w, cx| {
            let scroll = ScrollHandle::default();
            w.open_dialog(cx, move |dialog, window, _| {
                let size = window.viewport_size();
                dialog
                    .width(px(560.).min(size.width - px(38.)))
                    .max_h(size.height * 0.74)
                    .title(title.clone())
                    .child(review_body(body.clone(), size.height, &scroll))
            });
        });
    })
    .detach();
}

fn input_excerpt(data: &[u8], digest: &str, offset: usize) -> Option<String> {
    use labelize_printer_core::{document::SourcePosition, engine::protocol::JobReportV2};
    if offset > data.len() || JobReportV2::input_digest(data) != digest {
        return None;
    }
    if SourcePosition::at(data, offset).is_some() {
        let s = std::str::from_utf8(data).ok()?;
        let start = s.ceil_char_boundary(offset.saturating_sub(320));
        let end = s.floor_char_boundary((offset + 320).min(s.len()));
        return Some(format!("{}▏{}", &s[start..offset], &s[offset..end]));
    }
    let start = offset.saturating_sub(64);
    let end = (offset + 64).min(data.len());
    let mut bytes = data[start..end]
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>();
    bytes.insert(offset - start, "▏".into());
    Some(bytes.join(" "))
}

fn review_body(detail: String, height: Pixels, scroll: &ScrollHandle) -> impl IntoElement {
    let keyboard = scroll.clone();
    div()
        .relative()
        .min_w_0()
        .w_full()
        .child(
            div()
                .id("print-review-body")
                .focusable()
                .tab_index(0)
                .w_full()
                .min_w_0()
                .pr_3()
                .max_h(height * 0.44)
                .track_scroll(scroll)
                .overflow_y_scroll()
                .whitespace_normal()
                .text_sm()
                .line_height(relative(1.5))
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    let mut offset = keyboard.offset();
                    let step = keyboard.bounds().size.height * 0.85;
                    let bottom = -keyboard.max_offset().height;
                    offset.y = match event.keystroke.key.as_str() {
                        "pagedown" => (offset.y - step).max(bottom),
                        "pageup" => (offset.y + step).min(px(0.)),
                        "home" => px(0.),
                        "end" => bottom,
                        _ => return,
                    };
                    keyboard.set_offset(offset);
                    cx.stop_propagation();
                    window.refresh();
                })
                .child(detail),
        )
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .right_0()
                .child(Scrollbar::vertical(scroll).scrollbar_show(ScrollbarShow::Always)),
        )
}

pub(crate) fn confirm_output(
    window: &mut Window,
    cx: &mut App,
    language: Language,
    heading: Text,
    accept: Text,
    detail: String,
) -> async_channel::Receiver<bool> {
    let (tx, rx) = async_channel::bounded(1);
    let scroll = ScrollHandle::default();
    let high_risk = matches!(
        accept,
        Text::ConfirmMissingBarcodes | Text::ConfirmDamagedBarcodes | Text::ConfirmMixedBarcodes
    );
    window.open_dialog(cx, move |dialog, window, _| {
        let ok = tx.clone();
        let close = tx.clone();
        let size = window.viewport_size();
        dialog
            .confirm()
            .width(px(540.).min(size.width - px(38.)))
            .max_h(size.height * 0.74)
            .title(
                div()
                    .whitespace_normal()
                    .pr_2()
                    .when(high_risk, |t| {
                        t.text_color(rgb(0xa22a34))
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .child(language.text(heading)),
            )
            .button_props(
                DialogButtonProps::default()
                    .cancel_text(language.text(Text::Cancel))
                    .ok_text(language.text(accept))
                    .ok_variant(if high_risk {
                        ButtonVariant::Danger
                    } else {
                        ButtonVariant::Primary
                    }),
            )
            .child(review_body(detail.clone(), size.height, &scroll))
            .on_ok(move |_, _, _| {
                let _ = ok.try_send(true);
                true
            })
            .on_close(move |_, _, _| {
                let _ = close.try_send(false);
            })
    });
    rx
}

impl PrinterApp {
    pub fn new(
        paths: AppPaths,
        font: Font,
        preferences: Preferences,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let jobs_search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(preferences.language.text(Text::FilterJobs))
        });
        cx.observe(&jobs_search, |_, _, cx| cx.notify()).detach();
        let preferences_path = paths.root.join("desktop.json");
        let draft = Settings::default();
        let output_dir = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(draft.output_dir.to_string_lossy().into_owned())
        });
        let width =
            cx.new(|cx| InputState::new(window, cx).default_value(draft.width_mm.to_string()));
        let height =
            cx.new(|cx| InputState::new(window, cx).default_value(draft.height_mm.to_string()));
        #[cfg(windows)]
        let driver = {
            let state = cx.new(|cx| SelectState::new(Vec::<SharedString>::new(), None, window, cx));
            cx.subscribe(
                &state,
                |this, _, event: &SelectEvent<Vec<SharedString>>, cx| {
                    let SelectEvent::Confirm(selected) = event;
                    this.draft.windows_driver = selected.as_ref().map(ToString::to_string);
                    this.sync_driver_resolution();
                    cx.notify();
                },
            )
            .detach();
            state
        };
        let studio = cx.new(|cx| {
            crate::workbench::Workbench::new(paths.clone(), preferences.language, window, cx)
        });
        // Root owns frame invalidation. Avoid extra immediate window refreshes
        // at every ancestor of a document notification.
        cx.observe(&studio, |s, _, cx| {
            if matches!(s.page, Page::Studio | Page::Recent) {
                cx.notify();
            }
        })
        .detach();
        let (updates, update_events) = crate::updates::Updates::new(paths.clone());
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = update_events.recv().await {
                if this
                    .update_in(cx, |s, w, cx| s.receive_update(event, w, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let (commands, events) = worker::spawn(paths.clone());
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = events.recv().await {
                if cx
                    .update(|window, cx| this.update(cx, |app, cx| app.receive(event, window, cx)))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let focus = cx.focus_handle();
        focus.focus(window);
        Self {
            studio,
            page: Page::Studio,
            focus,
            scroll: ScrollHandle::default(),
            logo: branding::logo(),
            font,
            preferences,
            preferences_path,
            updates,
            update_after_save: false,
            snapshot: None,
            connection_error: None,
            output_dir,
            width,
            height,
            #[cfg(windows)]
            driver,
            draft,
            commands,
            notice: None,
            activity: None,
            modal: false,
            paths,
            held_preview: None,
            jobs_search,
            expanded_job: None,
        }
    }

    pub fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let close = self
            .studio
            .update(cx, |studio, cx| studio.request_close(window, cx));
        if !close {
            self.change_page(Page::Studio, window, cx);
        }
        close
    }
    pub fn open_document(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.change_page(Page::Studio, window, cx);
        self.studio
            .update(cx, |studio, cx| studio.open_path(path, window, cx));
    }

    fn text(&self, text: Text) -> &'static str {
        self.preferences.language.text(text)
    }

    fn switch_language(&mut self, language: Language, window: &mut Window, cx: &mut Context<Self>) {
        let preferences = Preferences {
            language,
            ..self.preferences.clone()
        };
        match preferences.save(&self.preferences_path) {
            Ok(()) => {
                self.preferences = preferences;
                crate::apply_language(language, cx);
                self.jobs_search.update(cx, |search, cx| {
                    search.set_placeholder(language.text(Text::FilterJobs), window, cx)
                });
                self.studio.update(cx, |studio, cx| {
                    studio.set_language(language, cx);
                    cx.notify();
                });
                window.refresh();
            }
            Err(error) => {
                self.notice = Some(Err(Message::WithDetail(
                    Text::SaveLanguageError,
                    error.to_string(),
                )));
            }
        }
        cx.notify();
    }

    fn receive(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Status(Ok(snapshot)) => {
                if self.updates.engine_phase == crate::updates::Phase::Idle
                    && self.updates.phase != crate::updates::Phase::Preparing
                    && self.updates.engine_status.is_some()
                    && labelize_printer_updater::check_due(
                        self.preferences.automatic_updates,
                        self.preferences.last_engine_check,
                        chrono::Utc::now().timestamp(),
                    )
                {
                    self.check_engine(cx);
                }
                if self.connection_error.is_none() && self.snapshot.as_ref() == Some(&snapshot) {
                    return;
                }
                self.apply_snapshot(snapshot, false, window, cx);
            }
            Event::Status(Err(error)) => {
                if self.connection_error.as_ref() == Some(&error) {
                    return;
                }
                self.studio
                    .update(cx, |studio, cx| studio.configure(None, window, cx));
                self.connection_error = Some(error);
            }
            Event::Completed {
                activity,
                updates_settings,
                result,
            } => {
                self.activity = None;
                self.notice = Some(
                    result
                        .map(|snapshot| {
                            self.apply_snapshot(snapshot, updates_settings, window, cx);
                            if activity == Activity::Test {
                                self.change_page(Page::Jobs, window, cx);
                            }
                            match activity {
                                Activity::Refresh => Text::EnvironmentRefreshed,
                                Activity::Save => Text::SettingsSaved,
                                Activity::Install => Text::PrinterConfigured,
                                Activity::Test => Text::TestSubmitted,
                                Activity::Retry => Text::JobRetried,
                                Activity::Browse => Text::SearchThisPage,
                                Activity::Decide => Text::JobDecisionSaved,
                                Activity::Remove => Text::PrinterRemoved,
                            }
                            .into()
                        })
                        .map_err(Message::Diagnostic),
                );
                if activity == Activity::Browse && self.notice.as_ref().is_some_and(Result::is_ok) {
                    self.notice = None;
                }
                self.scroll.set_offset(Point::default());
                if activity == Activity::Save && self.update_after_save {
                    self.update_after_save = false;
                    if self.notice.as_ref().is_some_and(|n| n.is_ok()) {
                        self.confirm_update(window, cx);
                    }
                }
            }
        }
        cx.notify();
    }

    fn apply_snapshot(
        &mut self,
        snapshot: Snapshot,
        sync_form: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(status) = snapshot.engine.clone() {
            self.apply_engine_status(status, window, cx);
        }
        self.studio.update(cx, |studio, cx| {
            studio.configure(Some(&snapshot.settings), window, cx)
        });
        let first = self.snapshot.is_none();
        if first && self.page == Page::Setup && snapshot.settings.setup_complete {
            self.change_page(Page::Jobs, window, cx);
        }
        if first || sync_form {
            self.draft = snapshot.settings.clone();
            for (input, value) in [
                (
                    &self.output_dir,
                    self.draft.output_dir.to_string_lossy().into_owned(),
                ),
                (&self.width, self.draft.width_mm.to_string()),
                (&self.height, self.draft.height_mm.to_string()),
            ] {
                if input.read(cx).value().as_str() != value {
                    input.update(cx, |state, cx| state.set_value(value, window, cx));
                }
            }
        }
        #[cfg(windows)]
        if (snapshot.settings.setup_complete || snapshot.platform != Default::default())
            && (sync_form
                || self.snapshot.as_ref().is_none_or(|previous| {
                    previous.platform.windows_drivers != snapshot.platform.windows_drivers
                }))
        {
            let drivers = &snapshot.platform.windows_drivers;
            if self
                .draft
                .windows_driver
                .as_ref()
                .is_none_or(|driver| !drivers.contains(driver))
            {
                self.draft.windows_driver = (drivers.len() == 1).then(|| drivers[0].clone());
            }
            let selected = self.draft.windows_driver.clone().unwrap_or_default();
            self.driver.update(cx, |state, cx| {
                state.set_items(
                    drivers
                        .iter()
                        .map(|driver| SharedString::from(driver.clone()))
                        .collect(),
                    window,
                    cx,
                );
                state.set_selected_value(&selected.into(), window, cx);
                cx.notify();
            });
            self.sync_driver_resolution();
        }
        self.snapshot = Some(snapshot);
        self.connection_error = None;
    }

    fn change_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != page {
            self.page = page;
            self.studio
                .update(cx, |s, cx| s.set_visible(page == Page::Studio, window, cx));
            self.focus.focus(window);
            self.scroll.set_offset(Point::default());
            self.notice = None;
            if page == Page::Setup && !self.printer_enabled() {
                self.send(Work::Refresh, cx);
            }
            cx.notify();
        }
    }

    fn scroll_page(&self, direction: f32, cx: &mut Context<Self>) {
        let mut offset = self.scroll.offset();
        let page = self.scroll.bounds().size.height * 0.85;
        offset.y = (offset.y + page * direction).clamp(-self.scroll.max_offset().height, px(0.));
        self.scroll.set_offset(offset);
        cx.notify();
    }

    fn connected(&self) -> bool {
        self.snapshot.is_some() && self.connection_error.is_none()
    }

    fn printer_enabled(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|s| s.settings.setup_complete)
    }
    fn printer_ready(&self) -> bool {
        self.connected()
            && self.queue_installed()
            && self.snapshot.as_ref().is_some_and(|s| {
                if cfg!(windows) {
                    s.raw_listening
                } else {
                    s.platform.ipp_running
                }
            })
    }
    fn queue_installed(&self) -> bool {
        self.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.settings.setup_complete && snapshot.platform.queue_installed
        })
    }

    fn busy(&self) -> bool {
        self.activity.is_some() || self.modal
    }

    fn send(&mut self, work: Work, cx: &mut Context<Self>) {
        if self.busy() || (!self.connected() && work.activity() != Activity::Refresh) {
            return;
        }
        let activity = work.activity();
        match self.commands.send(work) {
            Ok(()) => {
                self.notice = None;
                self.activity = Some(activity);
            }
            Err(_) => self.notice = Some(Err(Text::WorkerStopped.into())),
        }
        cx.notify();
    }

    #[cfg(windows)]
    fn driver_resolution(&self) -> Option<i32> {
        let name = self
            .draft
            .windows_driver
            .as_deref()?
            .to_ascii_lowercase()
            .replace(' ', "");
        if name.contains("203dpi") || name.contains("200dpi") {
            Some(8)
        } else if name.contains("300dpi") {
            Some(12)
        } else {
            None
        }
    }

    #[cfg(windows)]
    fn sync_driver_resolution(&mut self) {
        if let Some(dpmm) = self.driver_resolution() {
            self.draft.dpmm = dpmm;
        }
    }

    fn can_install(&self) -> bool {
        if self.busy() || !self.connected() {
            return false;
        }
        #[cfg(windows)]
        {
            self.draft.windows_driver.as_ref().is_some_and(|driver| {
                self.snapshot
                    .as_ref()
                    .is_some_and(|s| s.platform.windows_drivers.contains(driver))
            })
        }
        #[cfg(not(windows))]
        true
    }

    fn submit_form(&mut self, activity: Activity, cx: &mut Context<Self>) {
        if self.busy()
            || !self.connected()
            || (activity == Activity::Install && !self.can_install())
        {
            return;
        }
        let snapshot = self
            .snapshot
            .as_ref()
            .expect("Connected app has a snapshot");
        let result = (|| -> Result<Settings, Message> {
            let mut settings = self.draft.clone();
            settings.output_dir = PathBuf::from(self.output_dir.read(cx).value().as_str());
            settings.width_mm = self
                .width
                .read(cx)
                .value()
                .trim()
                .parse()
                .map_err(|_| Message::Label(Text::InvalidWidth))?;
            settings.height_mm = self
                .height
                .read(cx)
                .value()
                .trim()
                .parse()
                .map_err(|_| Message::Label(Text::InvalidHeight))?;
            settings.raw_port = snapshot.settings.raw_port;
            settings.ipp_port = snapshot.settings.ipp_port;
            settings.setup_complete = snapshot.settings.setup_complete;
            if !settings.output_dir.is_absolute() {
                return Err(Text::InvalidDirectory.into());
            }
            labelize_printer_core::validate_media(settings.width_mm, settings.height_mm)
                .map_err(|_| Message::Label(Text::InvalidMedia))?;
            settings
                .validate()
                .map_err(|e| Message::Diagnostic(e.to_string()))?;
            Ok(settings)
        })();
        match result {
            Ok(settings) => self.send(
                match activity {
                    Activity::Save => Work::Save(settings),
                    Activity::Install => Work::Install(settings),
                    Activity::Test => Work::Test(Some(settings)),
                    _ => unreachable!(),
                },
                cx,
            ),
            Err(error) => {
                self.notice = Some(Err(error));
                self.scroll.set_offset(Point::default());
                cx.notify();
            }
        }
    }

    fn choose_directory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        self.modal = true;
        cx.notify();
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(self.text(Text::ChooseOutputFolder).into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = selection.await;
            let _ = cx.update(|window, cx| {
                this.update(cx, |app, cx| {
                    app.modal = false;
                    match result {
                        Ok(Ok(Some(paths))) => {
                            if let Some(path) = paths.first() {
                                app.output_dir.update(cx, |input, cx| {
                                    input.set_value(
                                        path.to_string_lossy().into_owned(),
                                        window,
                                        cx,
                                    );
                                });
                                app.notice = None;
                            }
                        }
                        Ok(Err(error)) => {
                            app.notice = Some(Err(Message::WithDetail(
                                Text::FolderPickerError,
                                error.to_string(),
                            )));
                            app.scroll.set_offset(Point::default());
                        }
                        _ => {}
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }

    fn confirm_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() || !self.connected() || !self.printer_enabled() {
            return;
        }
        self.modal = true;
        cx.notify();
        let choice = window.prompt(
            PromptLevel::Warning,
            self.text(Text::ConfirmRemove),
            Some(self.text(Text::ConfirmRemoveDescription)),
            &[
                PromptButton::cancel(self.text(Text::Cancel)),
                PromptButton::new(self.text(Text::RemoveQueue)),
            ],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let confirmed = choice.await == Ok(1);
            let _ = this.update(cx, |app, cx| {
                app.modal = false;
                if confirmed {
                    app.send(Work::Remove, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_path(&mut self, path: &Path, cx: &mut Context<Self>) {
        let result = if !path.is_absolute() || !path.exists() {
            Err(Message::Label(Text::MissingPath))
        } else {
            open::that_detached(path)
                .map_err(|error| Message::WithDetail(Text::OpenPathError, error.to_string()))
        };
        if let Err(error) = result {
            self.notice = Some(Err(error));
            self.scroll.set_offset(Point::default());
            cx.notify();
        }
    }

    fn sidebar(&self, width: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = width == px(56.);
        let current_language = self.preferences.language;
        let app = cx.weak_entity();
        let mut nav = div()
            .w(width)
            .flex_shrink_0()
            .h_full()
            .flex()
            .flex_col()
            .p_2()
            .gap_1()
            .bg(rgb(0xffffff))
            .border_r_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .h(px(if compact { 48. } else { 68. }))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_1()
                    .when(compact, |d| d.justify_center())
                    .child(img(self.logo.clone()).size(px(32.)).flex_shrink_0())
                    .when(!compact, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("Labelize Studio"),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .text_color(rgb(MUTED))
                                        .child(self.text(Text::WorkspaceTagline)),
                                ),
                        )
                    }),
            );
        for (index, page, icon) in [
            (0, Page::Studio, IconName::LayoutDashboard),
            (1, Page::Recent, IconName::FolderOpen),
            (2, Page::Jobs, IconName::Inbox),
        ] {
            nav = nav.child(
                nav_button(("nav", index as usize), compact, self.page == page)
                    .icon(icon)
                    .tooltip(page.title(self.preferences.language))
                    .when(!compact, |b| b.label(page.title(self.preferences.language)))
                    .on_click(cx.listener(move |app, _, w, cx| app.change_page(page, w, cx))),
            );
        }
        nav = nav.child(div().flex_1());
        let ready = self.printer_ready();
        let status = self.text(if ready {
            Text::PrinterReady
        } else if self.printer_enabled() {
            Text::PrinterNotReady
        } else {
            Text::PrinterOff
        });
        nav = nav
            .child(
                nav_button("printer-status", compact, false)
                    .tooltip(format!("{} · {}", self.text(Text::SystemPrinter), status))
                    .child(div().size(px(8.)).rounded_full().bg(rgb(if ready {
                        0x1ba57d
                    } else {
                        0x95a6bc
                    })))
                    .when(!compact, |b| {
                        b.child(div().text_xs().text_color(rgb(MUTED)).child(status))
                    })
                    .on_click(cx.listener(|app, _, w, cx| app.change_page(Page::Setup, w, cx))),
            )
            .child(div().h(px(1.)).bg(rgb(BORDER)))
            .child(language_picker(
                current_language,
                compact,
                self.modal,
                move |language, window, cx| {
                    let _ = app.update(cx, |s, cx| s.switch_language(language, window, cx));
                },
            ))
            .child(
                nav_button(
                    "nav-settings",
                    compact,
                    matches!(self.page, Page::Setup | Page::Settings | Page::Updates),
                )
                .icon(IconName::Settings2)
                .tooltip(self.text(Text::Settings))
                .when(!compact, |b| b.label(self.text(Text::Settings)))
                .on_click(cx.listener(|app, _, w, cx| app.change_page(Page::Settings, w, cx))),
            );
        nav
    }

    fn refresh_button(&self, cx: &mut Context<Self>) -> Button {
        Button::new("refresh-platform")
            .label(if self.activity == Some(Activity::Refresh) {
                self.text(Text::Detecting)
            } else if self.connected() {
                self.text(Text::Refresh)
            } else {
                self.text(Text::Connect)
            })
            .disabled(self.busy())
            .on_click(cx.listener(|app, _, _, cx| app.send(Work::Refresh, cx)))
    }

    fn form(&self, compact: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let disabled = self.busy() || self.snapshot.is_none();
        let format_row = [
            ("pdf", OutputFormat::Pdf, self.text(Text::PdfFormat)),
            ("png", OutputFormat::Png, self.text(Text::PngFormat)),
        ]
        .into_iter()
        .fold(button_row(), |row, (id, format, label)| {
            row.child(
                choice_button(id, self.draft.format == format)
                    .outline()
                    .label(label)
                    .disabled(disabled)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.draft.format = format;
                        cx.notify();
                    })),
            )
        });
        #[cfg(windows)]
        let fixed_resolution = self.driver_resolution();
        #[cfg(not(windows))]
        let fixed_resolution: Option<i32> = None;
        let dpi_row = [(8, "203 dpi / 8 dpmm"), (12, "300 dpi / 12 dpmm")]
            .into_iter()
            .fold(button_row(), |row, (dpmm, label)| {
                row.child(
                    choice_button(("dpmm", dpmm as usize), self.draft.dpmm == dpmm)
                        .outline()
                        .label(label)
                        .disabled(disabled || fixed_resolution.is_some())
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.draft.dpmm = dpmm;
                            cx.notify();
                        })),
                )
            });
        let dir = div()
            .flex()
            .min_w_0()
            .gap_2()
            .when(compact, |this| this.flex_col().items_start())
            .when(!compact, |this| this.items_center())
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .when(!compact, |this| this.flex_1())
                    .child(Input::new(&self.output_dir).disabled(disabled)),
            )
            .child(
                Button::new("browse")
                    .label(self.text(Text::Browse))
                    .disabled(disabled)
                    .on_click(cx.listener(|app, _, window, cx| app.choose_directory(window, cx))),
            );
        card(compact)
            .child(section_title(self.text(Text::FilesAndLabels)))
            .child(field(self.text(Text::OutputFormat), format_row))
            .child(field(
                self.text(Text::RenderMode),
                button_row().children(
                    [
                        (RenderMode::Raster, Text::RasterMode),
                        (RenderMode::Vector, Text::VectorMode),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(i, (mode, label))| {
                        choice_button(("default-render-mode", i), self.draft.render_mode == mode)
                            .outline()
                            .label(self.text(label))
                            .disabled(disabled)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.draft.render_mode = mode;
                                cx.notify();
                            }))
                    }),
                ),
            ))
            .child(
                button_row().child(
                    choice_button("default-antialias", self.draft.antialias)
                        .outline()
                        .disabled(disabled)
                        .label(self.text(if self.draft.antialias {
                            Text::AntialiasOn
                        } else {
                            Text::AntialiasOff
                        }))
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.draft.antialias = !app.draft.antialias;
                            cx.notify();
                        })),
                ),
            )
            .when(
                self.draft.render_mode == RenderMode::Vector
                    && self.draft.format == OutputFormat::Png,
                |panel| {
                    panel.child(field(
                        self.text(Text::PngScale),
                        button_row().children((1..=4u32).map(|scale| {
                            choice_button(
                                ("default-png-scale", scale as usize),
                                self.draft.png_scale == scale,
                            )
                            .outline()
                            .label(format!("{scale}×"))
                            .disabled(disabled)
                            .on_click(cx.listener(
                                move |app, _, _, cx| {
                                    app.draft.png_scale = scale;
                                    cx.notify();
                                },
                            ))
                        })),
                    ))
                },
            )
            .child(div().text_sm().text_color(rgb(MUTED)).child(self.text(
                if self.draft.render_mode == RenderMode::Vector {
                    Text::VectorDescription
                } else {
                    Text::AntialiasDescription
                },
            )))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child(self.text(Text::RenderDefaultsDescription)),
            )
            .child(field(self.text(Text::OutputFolder), dir))
            .child(field(
                self.text(Text::LabelSize),
                button_row()
                    .items_center()
                    .child(
                        div()
                            .w(px(100.))
                            .child(Input::new(&self.width).disabled(disabled)),
                    )
                    .child("×")
                    .child(
                        div()
                            .w(px(100.))
                            .child(Input::new(&self.height).disabled(disabled)),
                    ),
            ))
            .child(field(self.text(Text::ZplResolution), dpi_row))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child(if fixed_resolution.is_some() {
                        self.text(Text::DriverResolution)
                    } else {
                        self.text(Text::MediaDescription)
                    }),
            )
            .when(self.page == Page::Setup || self.printer_enabled(), |form| {
                form.child(
                    button_row().child(
                        choice_button("autostart", self.draft.autostart)
                            .outline()
                            .label(if self.draft.autostart {
                                self.text(Text::AutostartOn)
                            } else {
                                self.text(Text::AutostartOff)
                            })
                            .disabled(disabled)
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.draft.autostart = !app.draft.autostart;
                                cx.notify();
                            })),
                    ),
                )
            })
    }

    fn setup(&self, compact: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let backend = if self.connected() && !self.printer_enabled() {
            self.text(Text::LocalExports)
        } else if self.printer_ready() {
            self.text(Text::PrinterReady)
        } else if self.printer_enabled() {
            self.text(Text::PrinterNotReady)
        } else if self.connection_error.is_some() {
            self.text(Text::Disconnected)
        } else {
            self.text(Text::Connecting)
        };
        let queue = if self.queue_installed() {
            self.text(Text::QueueAdded)
        } else {
            self.text(Text::QueueMissing)
        };
        #[allow(unused_mut)]
        let mut status = card(compact)
            .child(section_title(self.text(Text::SystemPrinter)))
            .child(
                button_row()
                    .items_center()
                    .child(badge(
                        backend,
                        if self.printer_ready() {
                            0x17603d
                        } else {
                            MUTED
                        },
                    ))
                    .child(badge(queue, MUTED))
                    .child(self.refresh_button(cx)),
            );
        #[cfg(windows)]
        {
            let no_drivers = self
                .snapshot
                .as_ref()
                .is_none_or(|snapshot| snapshot.platform.windows_drivers.is_empty());
            if no_drivers {
                status = status
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(MUTED))
                            .child(self.text(Text::InstallDriver)),
                    )
                    .child(
                        button_row().child(
                            Button::new("download-driver")
                                .label(self.text(Text::DownloadDriver))
                                .on_click(cx.listener(|app, _, _, cx| {
                                    if let Err(error) = open::that_detached(
                                        labelize_printer_core::platform::DRIVER_URL,
                                    ) {
                                        app.notice = Some(Err(Message::WithDetail(
                                            Text::DriverDownloadError,
                                            error.to_string(),
                                        )));
                                        cx.notify();
                                    }
                                })),
                        ),
                    );
            } else {
                status = status
                    .child(field(
                        self.text(Text::ZplDriver),
                        Select::new(&self.driver)
                            .placeholder(self.text(Text::SelectDriver))
                            .w_full()
                            .disabled(self.busy()),
                    ))
                    .child(div().text_sm().text_color(rgb(MUTED)).child(
                        if self.draft.windows_driver.is_some() && self.driver_resolution().is_none()
                        {
                            self.text(Text::ChooseResolution)
                        } else {
                            self.text(Text::DisableStatusCheck)
                        },
                    ));
            }
        }
        div()
            .flex()
            .flex_col()
            .gap_4()
            .min_w_0()
            .child(status)
            .child(self.form(compact, cx))
    }

    fn settings(&self, compact: bool, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_4()
            .min_w_0()
            .child(self.form(compact, cx))
            .when(!self.printer_enabled(), |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(rgb(MUTED))
                        .child(self.text(Text::LocalExportHint)),
                )
            })
            .when(self.printer_enabled(), |this| {
                this.child(
                    card(compact)
                        .child(section_title(self.text(Text::SystemQueue)))
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(MUTED))
                                .child(self.text(Text::BackgroundPrinting)),
                        )
                        .child(
                            button_row().child(
                                Button::new("remove-queue")
                                    .label(self.text(Text::RemovePrinter))
                                    .disabled(self.busy() || !self.connected())
                                    .on_click(cx.listener(|app, _, window, cx| {
                                        app.confirm_remove(window, cx)
                                    })),
                            ),
                        ),
                )
            })
    }

    fn open_job_report(
        &mut self,
        job: &JobRecord,
        confirm: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return;
        }
        let Some(reference) = job.lifecycle.report.clone() else {
            self.notice = Some(Err(Text::ReportUnavailable.into()));
            cx.notify();
            return;
        };
        let (id, revision) = (job.id.clone(), job.lifecycle.revision);
        let title = job.title.clone();
        let destination = job
            .destination()
            .unwrap_or_else(|_| job.settings.output_dir.clone());
        let paths = self.paths.clone();
        let query = id.clone();
        self.modal = true;
        let task = cx.background_executor().spawn(async move {
            labelize_printer_core::Store::open(paths)?.job_report(&query, revision)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let Ok(Some(prompt)) = this.update_in(cx, |s, w, cx| {
                let Ok(report) = result else {
                    s.modal = false;
                    s.notice = Some(Err(Text::ReportUnavailable.into()));
                    cx.notify();
                    return None;
                };
                if reference != labelize_printer_core::approval::ReportRef::from(&report) {
                    s.modal = false;
                    s.notice = Some(Err(Text::JobReviewChanged.into()));
                    cx.notify();
                    return None;
                }
                let language = s.preferences.language;
                let detail = format!(
                    "{}
{}

{}",
                    title,
                    destination.display(),
                    language.job_report(&report)
                );
                if !confirm {
                    s.modal = false;
                    let scroll = ScrollHandle::default();
                    w.open_dialog(cx, move |dialog, window, _| {
                        let size = window.viewport_size();
                        dialog
                            .width(px(540.).min(size.width - px(38.)))
                            .max_h(size.height * 0.74)
                            .title(language.text(Text::ReportDetails))
                            .child(review_body(detail.clone(), size.height, &scroll))
                    });
                    cx.notify();
                    return None;
                }
                let (heading, accept) = review_labels(report.required_consent());
                Some(confirm_output(w, cx, language, heading, accept, detail))
            }) else {
                return;
            };
            let accepted = prompt.recv().await == Ok(true);
            let _ = this.update(cx, |s, cx| {
                s.modal = false;
                if accepted {
                    s.send(
                        Work::ConfirmReport(
                            id,
                            revision,
                            reference.report_id.clone(),
                            reference.required_consent(),
                        ),
                        cx,
                    );
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn confirm_job(
        &mut self,
        job: &JobRecord,
        decision: Decision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return;
        }
        if decision == Decision::Approve && job.requires_diagnostics_v3() {
            self.open_job_report(job, true, window, cx);
            return;
        }
        let (id, revision) = (job.id.clone(), job.lifecycle.revision);
        let (heading, accept) = match decision {
            Decision::Approve => (Text::ReviewPrint, Text::AcceptWarning),
            Decision::Cancel => (Text::CancelJob, Text::CancelJob),
            Decision::Reissue => (Text::ReissueWarning, Text::ReissueJob),
            Decision::ConfirmDelivered => (Text::MarkDeliveredQuestion, Text::MarkDelivered),
            Decision::RetryCurrent => (Text::RetryEngineQuestion, Text::UseCurrentEngine),
            Decision::ResumeOriginal => (Text::ResumeOriginal, Text::ResumeOriginal),
        };
        let detail = format!(
            "{}\n{}\n{}",
            job.title,
            job.destination()
                .unwrap_or_else(|_| job.settings.output_dir.clone())
                .display(),
            self.preferences
                .language
                .print_warnings(&job.lifecycle.warnings)
        );
        self.modal = true;
        let prompt = confirm_output(
            window,
            cx,
            self.preferences.language,
            heading,
            accept,
            detail,
        );
        cx.spawn(async move |this, cx| {
            let accepted = prompt.recv().await == Ok(true);
            let _ = this.update(cx, |s, cx| {
                s.modal = false;
                if accepted {
                    s.send(Work::Decide(id, revision, decision), cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn preview_held_job(&mut self, job: JobRecord, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        self.modal = true;
        let paths = self.paths.clone();
        let task = cx.background_executor().spawn(async move {
            let preview = tempfile::tempdir()?;
            job.review_preview(&paths, preview.path().into())?;
            anyhow::Ok(preview)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.modal = false;
                match result {
                    Ok(dir) => {
                        s.open_path(dir.path(), cx);
                        s.held_preview = Some(dir);
                    }
                    Err(e) => s.notice = Some(Err(Message::Diagnostic(format!("{e:#}")))),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn jobs(&self, compact: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let jobs = self
            .snapshot
            .as_ref()
            .map_or(&[][..], |snapshot| snapshot.jobs.as_slice());
        let (selected, offset, total, held) = self
            .snapshot
            .as_ref()
            .map(|s| (s.job_filter, s.job_offset, s.job_total, s.held_count))
            .unwrap_or_default();
        let mut list = div().min_w_0().flex().flex_col().gap_3().child(
            button_row().child(
                Button::new("test-job")
                    .primary()
                    .label(if self.activity == Some(Activity::Test) {
                        self.text(Text::Submitting)
                    } else {
                        self.text(Text::TestZpl)
                    })
                    .disabled(self.busy() || !self.connected())
                    .on_click(cx.listener(|app, _, _, cx| app.send(Work::Test(None), cx))),
            ),
        );
        list = list.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(div().w(px(220.)).child(Input::new(&self.jobs_search)))
                .children(
                    [
                        (JobFilter::All, self.text(Text::All).to_string()),
                        (JobFilter::Active, self.text(Text::InProgress).to_string()),
                        (
                            JobFilter::Held,
                            format!("{} · {held}", self.text(Text::HeldJobs)),
                        ),
                        (JobFilter::Saved, self.text(Text::Saved).to_string()),
                        (JobFilter::Failed, self.text(Text::Failed).to_string()),
                    ]
                    .into_iter()
                    .map(|(filter, label)| {
                        choice_button(("jobs-filter", filter as usize), selected == filter)
                            .small()
                            .ghost()
                            .label(label)
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.send(Work::Browse(filter, 0), cx);
                                cx.notify();
                            }))
                    }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(self.text(Text::SearchThisPage)),
                ),
        );
        if total > jobs.len() {
            let end = offset + jobs.len();
            list = list.child(
                button_row()
                    .child(
                        Button::new("newer-jobs")
                            .small()
                            .label(self.text(Text::NewerJobs))
                            .disabled(offset == 0 || self.busy())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.send(Work::Browse(selected, offset.saturating_sub(100)), cx)
                            })),
                    )
                    .child(self.preferences.language.format(
                        Text::JobPageRange,
                        &[
                            ("first", &(offset + 1).to_string()),
                            ("last", &end.to_string()),
                            ("total", &total.to_string()),
                        ],
                    ))
                    .child(
                        Button::new("older-jobs")
                            .small()
                            .label(self.text(Text::OlderJobs))
                            .disabled(end >= total || self.busy())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.send(Work::Browse(selected, end), cx)
                            })),
                    ),
            );
        }
        if jobs.is_empty() && selected != JobFilter::All {
            list = list.child(self.text(Text::NoMatchingJobs));
        } else if jobs.is_empty() {
            list = list.child(
                card(compact)
                    .child(section_title(self.text(Text::NoJobs)))
                    .child(
                        div()
                            .text_color(rgb(MUTED))
                            .child(if self.queue_installed() {
                                self.text(Text::PrintFirstJob)
                            } else {
                                self.text(Text::SetupFirstJob)
                            }),
                    ),
            );
        }
        let query = self.jobs_search.read(cx).value().to_lowercase();
        let mut shown = 0;
        for job in jobs {
            if !job.title.to_lowercase().contains(&query) && !job.id.to_lowercase().contains(&query)
            {
                continue;
            }
            shown += 1;
            let (label, color) = match job.state {
                JobState::Receiving => (self.text(Text::Receiving), MUTED),
                JobState::Queued => (self.text(Text::Queued), MUTED),
                JobState::Processing => (self.text(Text::Processing), ACCENT),
                JobState::Committing => (self.text(Text::Committing), ACCENT),
                JobState::Held => (
                    self.text(match job.lifecycle.hold {
                        Some(labelize_printer_core::HoldReason::Approval) => Text::AwaitingApproval,
                        Some(labelize_printer_core::HoldReason::VerifyDelivery) => {
                            Text::VerifyDelivery
                        }
                        _ => Text::JobPaused,
                    }),
                    0x995b08,
                ),
                JobState::Cancelled => (self.text(Text::JobCancelled), MUTED),
                JobState::Saved => (self.text(Text::Saved), 0x17603d),
                JobState::Failed => (self.text(Text::Failed), 0xa22a34),
            };
            let source = if job.source == "test" {
                self.text(Text::TestSource)
            } else {
                match &job.input {
                    PrintJobInput::Zpl { .. } => "ZPL",
                    PrintJobInput::LabelFile {
                        language: DocumentKind::Design,
                        ..
                    } => self.text(Text::DesignSource),
                    PrintJobInput::LabelFile { language, .. } => language.name(),
                    PrintJobInput::RasterPages { .. } => self.text(Text::SystemPrint),
                }
            };
            let time = chrono::DateTime::parse_from_rfc3339(&job.created_at)
                .map(|time| {
                    time.with_timezone(&chrono::Local)
                        .format("%m-%d %H:%M:%S")
                        .to_string()
                })
                .unwrap_or_else(|_| job.created_at.clone());
            let detail = if job.page_count == 0 {
                format!("{time} · {source}")
            } else {
                format!(
                    "{time} · {source} · {}",
                    self.preferences.language.page_count(job.page_count)
                )
            };
            let mut row = card(true)
                .p_3()
                .id(SharedString::from(job.id.clone()))
                .gap_2()
                .child(
                    div()
                        .flex()
                        .min_w_0()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(job.title.clone()),
                        )
                        .child(badge(label, color)),
                )
                .child(div().text_sm().text_color(rgb(MUTED)).child(detail));
            if self.expanded_job.as_deref() == Some(&job.id) {
                row = row.child(
                    div().text_xs().text_color(rgb(MUTED)).child(
                        self.preferences
                            .language
                            .format(Text::JobId, &[("id", &job.id)]),
                    ),
                );
                if let Some(intent) = &job.lifecycle.intent {
                    row = row.child(div().text_xs().child(format!(
                        "{} · {}",
                        job.updated_at,
                        self.preferences.language.format(
                            Text::JobAttemptEvidence,
                            &[
                                ("attempt", &job.attempts.to_string()),
                                ("pages", &intent.page_count.to_string()),
                                ("count", &intent.file_count.to_string())
                            ]
                        )
                    )));
                    if job.state == JobState::Held {
                        let files = (0..intent.file_count.min(labelize_printer_core::MAX_PAGES))
                            .filter_map(|i| job.file_name(i).ok())
                            .collect::<Vec<_>>()
                            .join("\n");
                        row = row
                            .child(
                                div()
                                    .text_xs()
                                    .id("expected-files")
                                    .max_h(px(160.))
                                    .overflow_y_scroll()
                                    .child(files),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child(intent.receipt_sha256.clone()),
                            );
                    }
                }
                for record in &job.lifecycle.decisions {
                    let action = match record.decision {
                        Decision::Approve => record
                            .confirmation
                            .as_ref()
                            .map_or(Text::AcceptWarning, |c| review_labels(c.consent).1),
                        Decision::Cancel => Text::CancelJob,
                        Decision::RetryCurrent => Text::UseCurrentEngine,
                        Decision::ResumeOriginal => Text::ResumeOriginal,
                        Decision::ConfirmDelivered => Text::MarkDelivered,
                        Decision::Reissue => Text::ReissueJob,
                    };
                    row = row.child(div().text_xs().text_color(rgb(MUTED)).child(format!(
                        "{} · {}",
                        record.at,
                        self.text(action)
                    )));
                }
                for file in &job.output_files {
                    row = row.child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(file.to_string_lossy().into_owned()),
                    );
                }
            }
            if let Some(problem) = &job.lifecycle.problem {
                let language = self.preferences.language;
                row = row.child(
                    div()
                        .text_sm()
                        .text_color(rgb(color))
                        .child(language.job_problem(problem, false)),
                );
            } else if let Some(error) = &job.error {
                row = row.child(
                    div()
                        .text_sm()
                        .text_color(rgb(color))
                        .child(self.preferences.language.diagnostic(error)),
                );
            }
            let details_id = job.id.clone();
            let mut controls = button_row().child(
                Button::new("job-details")
                    .small()
                    .ghost()
                    .label(self.text(Text::Details))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.expanded_job = if s.expanded_job.as_ref() == Some(&details_id) {
                            None
                        } else {
                            Some(details_id.clone())
                        };
                        cx.notify();
                    })),
            );
            if let Some(problem) = &job.lifecycle.problem {
                let language = self.preferences.language;
                if let Some(range) = &problem.failure.bytes {
                    let offset = range.start;
                    let original = job.clone();
                    let digest = problem.input_sha256.clone();
                    controls = controls.child(
                        Button::new("inspect-job-snapshot")
                            .label(self.text(Text::JobSourceSnapshot))
                            .on_click(cx.listener(move |app, _, window, cx| {
                                let paths = app.paths.clone();
                                let original = original.clone();
                                show_input_snapshot(
                                    move || {
                                        let (path, _) = original
                                            .label_input(&paths)?
                                            .ok_or_else(|| anyhow::anyhow!("Missing job input"))?;
                                        labelize_printer_core::document::read_input(&path)
                                    },
                                    digest.clone(),
                                    offset,
                                    language,
                                    window,
                                    cx,
                                );
                            })),
                    );
                }
            }
            if let Some(reference) = job.lifecycle.report.as_ref().filter(|r| {
                r.summary.affected_pages > 0 || r.required_consent() != Consent::NoWarnings
            }) {
                let color = if reference.required_consent().high_risk() {
                    0xa22a34
                } else if reference.required_consent() == Consent::Warnings {
                    0x734103
                } else {
                    ACCENT
                };
                row = row.child(
                    div()
                        .text_xs()
                        .text_color(rgb(color))
                        .child(self.preferences.language.report_summary(reference)),
                );
                let selected = job.clone();
                controls = controls.child(
                    Button::new("report-details")
                        .label(self.text(Text::ReportDetails))
                        .disabled(self.busy())
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.open_job_report(&selected, false, w, cx)
                        })),
                );
            }
            if let Some(file) = job.output_files.first() {
                let file = file.clone();
                if let Some(folder) = file.parent().map(Path::to_path_buf) {
                    controls = controls.child(
                        Button::new("folder")
                            .label(self.text(Text::OpenFolder))
                            .on_click(cx.listener(move |app, _, _, cx| app.open_path(&folder, cx))),
                    );
                }
                controls = controls.child(
                    Button::new("open")
                        .label(if job.output_files.len() > 1 {
                            self.text(Text::OpenFirstPage)
                        } else {
                            self.text(Text::OpenFile)
                        })
                        .on_click(cx.listener(move |app, _, _, cx| app.open_path(&file, cx))),
                );
            }
            if job.state == JobState::Held {
                let key = job.lifecycle.hold;
                let actions = match key {
                    Some(HoldReason::Dependency) => Some([
                        (Decision::ResumeOriginal, Text::ResumeOriginal),
                        (Decision::RetryCurrent, Text::UseCurrentEngine),
                    ]),
                    Some(HoldReason::VerifyDelivery) => Some([
                        (Decision::ConfirmDelivered, Text::MarkDelivered),
                        (Decision::Reissue, Text::ReissueJob),
                    ]),
                    _ => None,
                };
                if let Some(actions) = actions {
                    if key == Some(HoldReason::VerifyDelivery) {
                        row = row.child(
                            div()
                                .text_sm()
                                .child(self.text(Text::MissingDeliveryEvidence)),
                        );
                    }
                    if let Some(engine) = &job.engine {
                        row = row.child(div().text_xs().child(engine.package_id()));
                    }
                    if let Ok(path) = job.destination() {
                        row = row.child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(path.to_string_lossy().into_owned()),
                        );
                    }
                    let parent = job.settings.output_dir.clone();
                    controls = controls.child(
                        Button::new("inspect-destination")
                            .small()
                            .label(self.text(Text::OpenFolder))
                            .on_click(cx.listener(move |s, _, _, cx| s.open_path(&parent, cx))),
                    );
                    for (index, (decision, label)) in actions.into_iter().enumerate() {
                        if decision == Decision::ResumeOriginal && job.needs_fresh_review() {
                            continue;
                        }
                        let held = job.clone();
                        controls = controls.child(
                            Button::new(("resolve", index))
                                .label(self.text(label))
                                .disabled(self.busy())
                                .on_click(cx.listener(move |s, _, window, cx| {
                                    s.confirm_job(&held, decision, window, cx)
                                })),
                        );
                    }
                }
                if key == Some(HoldReason::Approval) {
                    if !job.lifecycle.warnings.is_empty() {
                        row = row.child(
                            div().text_xs().text_color(rgb(0x734103)).child(
                                self.preferences
                                    .language
                                    .print_warnings(&job.lifecycle.warnings),
                            ),
                        );
                    }
                    let (label, action) = if job.needs_fresh_review() {
                        row = row.child(div().text_xs().child(self.text(Text::LegacyReview)));
                        (Text::UseCurrentEngine, Decision::RetryCurrent)
                    } else {
                        (
                            job.lifecycle
                                .report
                                .as_ref()
                                .map_or(Text::AcceptWarning, |r| {
                                    review_labels(r.required_consent()).1
                                }),
                            Decision::Approve,
                        )
                    };
                    let preview = job.clone();
                    let approve = job.clone();
                    controls = controls
                        .child(
                            Button::new("preview-held")
                                .label(self.text(Text::RefreshJobPreview))
                                .disabled(self.busy())
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.preview_held_job(preview.clone(), cx)
                                })),
                        )
                        .child(
                            Button::new("accept-approximation")
                                .primary()
                                .label(self.text(label))
                                .disabled(self.busy())
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.confirm_job(&approve, action, w, cx)
                                })),
                        );
                }
                if matches!(key, Some(HoldReason::Approval | HoldReason::Dependency)) {
                    let cancel = job.clone();
                    controls = controls.child(
                        Button::new("cancel-job")
                            .label(self.text(Text::CancelJob))
                            .disabled(self.busy())
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.confirm_job(&cancel, Decision::Cancel, w, cx)
                            })),
                    );
                }
            }
            if job.state == JobState::Failed && job.transport_complete {
                let id = job.id.clone();
                controls = controls.child(
                    Button::new("retry")
                        .label(self.text(Text::Retry))
                        .disabled(self.busy() || !self.connected())
                        .on_click(
                            cx.listener(move |app, _, _, cx| app.send(Work::Retry(id.clone()), cx)),
                        ),
                );
            }
            list = list.child(row.child(controls));
        }
        if shown == 0 && !jobs.is_empty() {
            list = list.child(
                div()
                    .p_6()
                    .text_color(rgb(MUTED))
                    .child(self.text(Text::NoMatchingJobs)),
            );
        }
        list
    }

    fn footer(&self, padding: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
        let disabled = self.busy() || !self.connected();
        let mut actions = button_row().justify_end();
        match self.page {
            Page::Setup => {
                actions = actions
                    .child(
                        Button::new("test-setup")
                            .label(if self.activity == Some(Activity::Test) {
                                self.text(Text::Submitting)
                            } else {
                                self.text(Text::SaveAndTest)
                            })
                            .disabled(disabled)
                            .on_click(
                                cx.listener(|app, _, _, cx| app.submit_form(Activity::Test, cx)),
                            ),
                    )
                    .child(
                        Button::new("install")
                            .primary()
                            .label(if self.activity == Some(Activity::Install) {
                                self.text(Text::Configuring)
                            } else if self.printer_enabled() {
                                self.text(Text::RepairPrinter)
                            } else {
                                self.text(Text::AddPrinter)
                            })
                            .disabled(!self.can_install())
                            .on_click(
                                cx.listener(|app, _, _, cx| app.submit_form(Activity::Install, cx)),
                            ),
                    );
            }
            Page::Settings => {
                actions = actions
                    .child(
                        Button::new("open-output")
                            .label(self.text(Text::OpenOutputFolder))
                            .on_click(cx.listener(|app, _, _, cx| {
                                let path = PathBuf::from(app.output_dir.read(cx).value().as_str());
                                app.open_path(&path, cx);
                            })),
                    )
                    .child(
                        Button::new("save")
                            .primary()
                            .label(if self.activity == Some(Activity::Save) {
                                self.text(Text::Saving)
                            } else {
                                self.text(Text::SaveSettings)
                            })
                            .disabled(disabled)
                            .on_click(
                                cx.listener(|app, _, _, cx| app.submit_form(Activity::Save, cx)),
                            ),
                    );
            }
            Page::Studio | Page::Recent | Page::Jobs | Page::Updates => {}
        }
        div()
            .flex()
            .justify_center()
            .flex_shrink_0()
            .bg(rgb(0xffffff))
            .border_t_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .w_full()
                    .max_w(px(if self.page == Page::Studio {
                        1240.
                    } else {
                        900.
                    }))
                    .px(padding)
                    .py_3()
                    .child(actions),
            )
    }
}

pub(crate) fn file_icon(path: &Path) -> IconName {
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    {
        IconName::Frame
    } else {
        IconName::File
    }
}

pub(crate) fn recent_list<T: 'static>(
    files: &[PathBuf],
    language: Language,
    cx: &Context<T>,
    open: impl Fn(&mut T, PathBuf, &mut Window, &mut Context<T>) + Clone + 'static,
) -> AnyElement {
    let mut list = div()
        .flex()
        .flex_col()
        .p_1()
        .rounded_lg()
        .bg(rgb(0xffffff))
        .border_1()
        .border_color(rgb(BORDER));
    if files.is_empty() {
        list = list.child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .p_5()
                .text_sm()
                .child(Icon::new(IconName::Inbox).size(px(18.)))
                .text_color(rgb(MUTED))
                .child(language.text(Text::RecentEmptyHint)),
        );
    }
    for (i, path) in files.iter().cloned().enumerate() {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let open = open.clone();
        let full_path = SharedString::from(path.to_string_lossy().into_owned());
        list = list.child(
            div()
                .id(("recent", i))
                .rounded_md()
                .px_3()
                .py_2()
                .flex()
                .items_center()
                .gap_3()
                .cursor_pointer()
                .hover(|d| d.bg(rgb(TINT)))
                .child(
                    div()
                        .size(px(34.))
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .rounded_md()
                        .bg(rgb(TINT))
                        .child(
                            Icon::new(file_icon(&path))
                                .size(px(17.))
                                .text_color(rgb(ACCENT)),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .truncate()
                                .child(name),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .truncate()
                                .child(full_path.clone()),
                        ),
                )
                .tooltip(move |w, cx| {
                    gpui_component::tooltip::Tooltip::new(full_path.clone())
                        .max_w(px(400.))
                        .build(w, cx)
                })
                .child(Icon::new(IconName::ChevronRight).text_color(rgb(MUTED)))
                .on_click(cx.listener(move |s, _, w, cx| open(s, path.clone(), w, cx))),
        );
    }
    list.into_any_element()
}

fn button_row() -> Div {
    div().flex().flex_wrap().min_w_0().gap_2()
}

fn card(compact: bool) -> Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_4()
        .p(if compact { px(14.) } else { px(20.) })
        .rounded(px(12.))
        .bg(rgb(0xffffff))
        .border_1()
        .border_color(rgb(BORDER))
}

fn section_title(text: &'static str) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(text)
}

fn field(label: &'static str, content: impl IntoElement) -> Div {
    div()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(label))
        .child(content)
}

fn choice_button(id: impl Into<ElementId>, selected: bool) -> Button {
    Button::new(id).selected(selected).when(selected, |b| {
        b.text_color(rgb(ACCENT)).font_weight(FontWeight::MEDIUM)
    })
}

fn nav_button(id: impl Into<ElementId>, compact: bool, selected: bool) -> Button {
    Button::new(id)
        .ghost()
        .w_full()
        .h(px(36.))
        .when(compact, |b| b.px_0().justify_center())
        .when(!compact, |b| b.px_3().justify_start())
        .selected(selected)
        .when(selected, |b| {
            b.text_color(rgb(ACCENT)).font_weight(FontWeight::SEMIBOLD)
        })
}

fn language_picker(
    current: Language,
    compact: bool,
    disabled: bool,
    choose: impl Fn(Language, &mut Window, &mut App) + Clone + 'static,
) -> impl IntoElement {
    nav_button("switch-language", compact, false)
        .icon(IconName::Globe)
        .tooltip(current.text(Text::InterfaceLanguage))
        .when(!compact, |button| button.label(current.name()))
        .disabled(disabled)
        .dropdown_menu(move |mut menu, _, _| {
            for &language in Language::ALL {
                let choose = choose.clone();
                menu = menu.item(
                    PopupMenuItem::new(language.name())
                        .checked(language == current)
                        .on_click(move |_, window, cx| choose(language, window, cx)),
                );
            }
            menu
        })
}

fn badge(text: &'static str, color: u32) -> Div {
    div()
        .flex_shrink_0()
        .px_2()
        .py_1()
        .rounded_full()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(color))
        .bg(rgb(0xedf1f7))
        .child(text)
}

fn banner(text: String, error: bool) -> Div {
    div()
        .min_w_0()
        .p_3()
        .rounded_md()
        .text_sm()
        .bg(rgb(if error { 0xfbeaec } else { 0xe7f5ed }))
        .text_color(rgb(if error { 0xa22a34 } else { 0x17603d }))
        .child(text)
}

impl Render for PrinterApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let nav_width = sidebar_width(window.viewport_size().width);
        let narrow = window.viewport_size().width < px(700.);
        let mut content = div().flex_1().min_w_0().min_h_0().flex().flex_col();
        if self.page != Page::Updates
            && (self.updates.offer.is_some()
                || self.updates.engine_offer.is_some()
                || self.updates.recovery.is_some())
        {
            content = content.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .bg(rgb(TINT))
                    .text_xs()
                    .child(div().flex_1().child(if self.updates.recovery.is_some() {
                        self.text(Text::VerifyInstallationHint)
                    } else {
                        self.text(Text::UpdateAvailableHint)
                    }))
                    .child(
                        Button::new("view-update")
                            .small()
                            .ghost()
                            .label(self.text(Text::ViewUpdate))
                            .on_click(
                                cx.listener(|s, _, w, cx| s.change_page(Page::Updates, w, cx)),
                            ),
                    ),
            );
        }
        if let Some(n) = self
            .snapshot
            .as_ref()
            .map(|s| &s.notices)
            .filter(|n| n.through > 0)
        {
            let through = n.through;
            let filter = if n.verify + n.approval + n.dependency > 0 {
                JobFilter::Held
            } else {
                JobFilter::All
            };
            let summary = [
                (n.resumed, Text::ResumedCount),
                (n.reconciled, Text::ReconciledCount),
                (n.interrupted, Text::InterruptedCount),
                (n.approval, Text::ApprovalCount),
                (n.verify, Text::DeliveryCheckCount),
                (n.dependency, Text::DependencyCount),
            ]
            .into_iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, key)| {
                self.preferences
                    .language
                    .format(key, &[("count", &n.to_string())])
            })
            .collect::<Vec<_>>()
            .join(" · ");
            content = content.child(
                button_row()
                    .items_center()
                    .px_3()
                    .py_2()
                    .bg(rgb(0xfff3d6))
                    .text_xs()
                    .text_color(rgb(0x734103))
                    .child(div().flex_1().min_w(px(140.)).child(summary))
                    .child(
                        Button::new("review-recovery")
                            .small()
                            .ghost()
                            .label(self.text(Text::RecoveryDetails))
                            .disabled(self.busy())
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.change_page(Page::Jobs, w, cx);
                                s.send(Work::Browse(filter, 0), cx);
                            })),
                    )
                    .child(
                        Button::new("ack-recovery")
                            .small()
                            .ghost()
                            .icon(IconName::Close)
                            .tooltip(self.text(Text::DismissNotice))
                            .disabled(self.busy())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.send(Work::Acknowledge(through), cx)
                            })),
                    ),
            );
        }
        if self.page == Page::Studio {
            if !self.queue_installed()
                && !self.studio.read(cx).setup_dismissed
                && self.studio.read(cx).is_empty()
            {
                content = content.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .bg(rgb(TINT))
                        .text_xs()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(130.))
                                .child(self.text(Text::SystemPrintHint)),
                        )
                        .child(
                            Button::new("setup-printer-hint")
                                .small()
                                .ghost()
                                .label(self.text(Text::ConfigurePrinter))
                                .on_click(
                                    cx.listener(|s, _, w, cx| s.change_page(Page::Setup, w, cx)),
                                ),
                        )
                        .child(
                            Button::new("skip-setup-hint")
                                .small()
                                .ghost()
                                .label(self.text(Text::Later))
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.studio.update(cx, |s, cx| s.dismiss_setup(cx));
                                })),
                        ),
                );
            }
            content = content.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(self.studio.clone()),
            );
        } else {
            let page_content = match self.page {
                Page::Recent => recent_list(
                    &self.studio.read(cx).recent,
                    self.preferences.language,
                    cx,
                    Self::open_document,
                ),
                Page::Setup => self.setup(narrow, cx).into_any_element(),
                Page::Settings => self.settings(narrow, cx).into_any_element(),
                Page::Updates => self.update_page(narrow, cx).into_any_element(),
                Page::Jobs => self.jobs(narrow, cx).into_any_element(),
                Page::Studio => unreachable!(),
            };
            let mut body = div()
                .w_full()
                .max_w(px(1100.))
                .min_w_0()
                .p(if narrow { px(16.) } else { px(28.) })
                .flex()
                .flex_col()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_2xl()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(self.page.title(self.preferences.language)),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(MUTED))
                                .child(self.page.description(self.preferences.language)),
                        ),
                );
            if matches!(self.page, Page::Setup | Page::Settings | Page::Updates) {
                body = body.child(
                    button_row().children(
                        [
                            ("settings-output-tab", Page::Settings, Text::OutputDefaults),
                            ("settings-printer-tab", Page::Setup, Text::SystemPrinter),
                            ("settings-update-tab", Page::Updates, Text::SoftwareUpdate),
                        ]
                        .into_iter()
                        .map(|(id, page, title)| {
                            choice_button(id, self.page == page)
                                .ghost()
                                .when(narrow, |b| b.small().compact())
                                .label(self.text(title))
                                .on_click(
                                    cx.listener(move |s, _, w, cx| s.change_page(page, w, cx)),
                                )
                        }),
                    ),
                );
            }
            if let Some(notice) = &self.notice {
                body = body.child(match notice {
                    Ok(s) => banner(s.display(self.preferences.language), false),
                    Err(s) => banner(s.display(self.preferences.language), true),
                });
            }
            if self.connection_error.is_some() {
                body = body
                    .child(banner(self.text(Text::ReconnectDescription).into(), true))
                    .child(self.refresh_button(cx));
            }
            if self.page == Page::Setup {
                if let Some(snapshot) = &self.snapshot {
                    for note in snapshot
                        .platform
                        .notes
                        .iter()
                        .filter(|n| !n.starts_with("Install the official ZDesigner"))
                    {
                        body = body.child(banner(self.preferences.language.diagnostic(note), true));
                    }
                }
            }
            content = content.child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("page-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .justify_center()
                                    .child(body.child(page_content)),
                            ),
                    )
                    .vertical_scrollbar(&self.scroll),
            );
            if matches!(self.page, Page::Setup | Page::Settings) {
                content = content.child(self.footer(px(16.), cx));
            }
        }
        div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(SURFACE))
            .font(self.font.clone())
            .text_size(px(14.))
            .line_height(relative(1.45))
            .text_color(rgb(TEXT))
            .key_context("LabelizePrinter")
            .track_focus(&self.focus)
            .on_action(cx.listener(|s, _: &crate::Quit, w, cx| {
                if s.request_close(w, cx) {
                    cx.quit();
                }
            }))
            .on_action(cx.listener(|s, _: &ShowStudio, w, cx| s.change_page(Page::Studio, w, cx)))
            .on_action(cx.listener(|s, _: &ShowRecent, w, cx| s.change_page(Page::Recent, w, cx)))
            .on_action(cx.listener(|s, _: &OpenLabel, w, cx| {
                s.change_page(Page::Studio, w, cx);
                s.studio.update(cx, |s, cx| s.open(w, cx));
            }))
            .on_action(cx.listener(|s, _: &NewLabel, w, cx| {
                s.change_page(Page::Studio, w, cx);
                s.studio.update(cx, |s, cx| s.new_design(w, cx));
            }))
            .on_action(cx.listener(|s, _: &SaveLabel, w, cx| {
                s.studio.update(cx, |s, cx| s.save(w, cx));
            }))
            .on_action(cx.listener(|s, _: &SaveLabelAs, w, cx| {
                s.studio.update(cx, |s, cx| s.save_as(w, cx));
            }))
            .on_action(cx.listener(|s, _: &ExportLabel, w, cx| {
                s.studio.update(cx, |s, cx| s.export(w, cx));
            }))
            .on_action(cx.listener(|s, _: &CloseLabel, w, cx| {
                s.studio.update(cx, |s, cx| s.close_tab(w, cx));
            }))
            .on_action(cx.listener(|s, _: &NextLabel, w, cx| {
                s.studio.update(cx, |s, cx| s.cycle_tab(false, w, cx));
            }))
            .on_action(cx.listener(|s, _: &PreviousLabel, w, cx| {
                s.studio.update(cx, |s, cx| s.cycle_tab(true, w, cx));
            }))
            .on_action(cx.listener(|s, _: &UndoLabel, w, cx| {
                if s.page == Page::Studio {
                    s.studio.update(cx, |s, cx| s.history(false, w, cx));
                }
            }))
            .on_action(cx.listener(|s, _: &RedoLabel, w, cx| {
                if s.page == Page::Studio {
                    s.studio.update(cx, |s, cx| s.history(true, w, cx));
                }
            }))
            .on_action(cx.listener(|s, _: &ShowSetup, w, cx| s.change_page(Page::Setup, w, cx)))
            .on_action(
                cx.listener(|s, _: &ShowSettings, w, cx| s.change_page(Page::Settings, w, cx)),
            )
            .on_action(cx.listener(|s, _: &ShowJobs, w, cx| s.change_page(Page::Jobs, w, cx)))
            .on_action(cx.listener(|s, _: &ScrollPageUp, _, cx| s.scroll_page(1., cx)))
            .on_action(cx.listener(|s, _: &ScrollPageDown, _, cx| s.scroll_page(-1., cx)))
            .child(
                TitleBar::new()
                    .on_close_window(cx.listener(|s, _, w, cx| {
                        if s.request_close(w, cx) {
                            w.remove_window();
                        }
                    }))
                    .child(
                        div().flex().w_full().items_center().pr_3().child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child("Labelize Studio"),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(self.sidebar(nav_width, cx))
                    .child(content),
            )
            .children(Root::render_dialog_layer(window, cx))
    }
}

#[cfg(test)]
mod language_picker_tests {
    use super::{language_picker, Language};
    use gpui::{
        div, point, px, AppContext as _, Context, IntoElement, Modifiers, ParentElement, Render,
        Styled, TestAppContext, Window,
    };
    use gpui_component::Root;
    use std::{cell::Cell, rc::Rc};

    struct Picker(Rc<Cell<Language>>);

    impl Render for Picker {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let selected = self.0.clone();
            div().w(px(170.)).child(language_picker(
                selected.get(),
                false,
                false,
                move |lang, _, _| selected.set(lang),
            ))
        }
    }

    #[gpui::test]
    fn globe_menu_selects_each_shipped_language(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let selected = Rc::new(Cell::new(Language::English));
        let (_, cx) = cx.add_window_view(|w, cx| {
            let picker = cx.new(|_| Picker(selected.clone()));
            Root::new(picker, w, cx)
        });
        for (index, &lang) in Language::ALL.iter().enumerate().rev() {
            cx.simulate_click(point(px(40.), px(16.)), Modifiers::default());
            cx.run_until_parked();
            for _ in 0..=index {
                cx.simulate_keystrokes("down");
            }
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            assert_eq!(selected.get(), lang);
        }
    }
}

#[cfg(test)]
mod snapshot_tests {
    use super::input_excerpt;
    use labelize_printer_core::engine::protocol::JobReportV2;

    #[test]
    fn snapshots_only_read_the_verified_original_bytes() {
        let text = "一😀two\r\n";
        let digest = JobReportV2::input_digest(text.as_bytes());
        assert_eq!(
            input_excerpt(text.as_bytes(), &digest, 7).unwrap(),
            "一😀▏two\r\n"
        );
        assert!(input_excerpt(text.as_bytes(), &digest, text.len())
            .unwrap()
            .ends_with('▏'));
        assert!(input_excerpt(b"other label", &digest, 1).is_none());
        assert!(input_excerpt(text.as_bytes(), &digest, text.len() + 1).is_none());
        let binary = b"\x02L\rBUG\xff";
        assert_eq!(
            input_excerpt(binary, &JobReportV2::input_digest(binary), 6).unwrap(),
            "02 4C 0D 42 55 47 ▏ FF"
        );
    }
}
