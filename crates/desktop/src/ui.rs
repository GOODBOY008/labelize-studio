#[path = "ui_jobs.rs"]
mod jobs_ui;
#[path = "ui_recent.rs"]
mod recent_ui;
#[path = "ui_settings.rs"]
mod settings_ui;
#[cfg(test)]
#[path = "ui_tests.rs"]
mod tests;
#[path = "ui_updates.rs"]
mod update_ui;
use crate::i18n::{Language, Message, Preferences, Text};
use crate::worker::{self, Activity, Event, Work};
use crate::{branding, icons::Glyph};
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

pub(crate) const PRIMARY: u32 = 0x0037b0;
pub(crate) const ACCENT: u32 = 0x1d4ed8;
pub(crate) const TINT: u32 = 0xe8eeff;
pub(crate) const TEXT: u32 = 0x161822;
pub(crate) const MUTED: u32 = 0x4b5063;
pub(crate) const BORDER: u32 = 0xe2e4ec;
pub(crate) const SURFACE: u32 = 0xf8f9fc;
pub(crate) const SUBTLE: u32 = 0xf1f3f8;
pub(crate) const CANVAS: u32 = 0xf4f6fa;
pub(crate) const SUCCESS: u32 = 0x047857;
pub(crate) const WARNING: u32 = 0xb45309;
pub(crate) const ERROR: u32 = 0xba1a1a;
pub(crate) const RAIL: f32 = 56.;
const NAV_WIDTH: f32 = 200.;

fn sidebar_width(width: Pixels, editing: bool, expanded: bool) -> Pixels {
    if width < px(1000.) || editing && (!expanded || width < px(1120.)) {
        px(RAIL)
    } else {
        px(NAV_WIDTH)
    }
}

pub(crate) fn status_bar() -> Div {
    div()
        .h(px(28.))
        .w_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap_3()
        .px_3()
        .text_xs()
        .text_color(rgb(MUTED))
        .bg(rgb(0xffffff))
        .border_t_1()
        .border_color(rgb(BORDER))
        .overflow_hidden()
}

pub(crate) fn canvas_grid() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |bounds, _, window, _| {
            // Decoration stays in screen space, outside the rendered label.
            for y in (8..f32::from(bounds.size.height) as usize).step_by(16) {
                for x in (8..f32::from(bounds.size.width) as usize).step_by(16) {
                    let origin = bounds.origin + point(px(x as f32), px(y as f32));
                    window.paint_quad(fill(
                        Bounds::new(origin, size(px(2.), px(2.))),
                        rgb(0xc7d2e6),
                    ));
                }
            }
        },
    )
    .absolute()
    .inset_0()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Studio,
    Recent,
    Setup,
    Settings,
    Updates,
    Engine,
    Jobs,
}

impl Page {
    fn is_settings(self) -> bool {
        matches!(
            self,
            Self::Setup | Self::Settings | Self::Updates | Self::Engine
        )
    }

    fn title(self, language: Language) -> &'static str {
        match self {
            Self::Studio => language.text(Text::Studio),
            Self::Recent => language.text(Text::RecentFiles),
            Self::Setup => language.text(Text::Setup),
            Self::Settings => language.text(Text::Settings),
            Self::Updates => language.text(Text::SoftwareUpdate),
            Self::Engine => language.text(Text::LabelizeEngine),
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
            Self::Engine => language.text(Text::EngineUpdateHelp),
            Self::Jobs => language.text(Text::JobsDescription),
        }
    }
}

pub struct PrinterApp {
    studio: Entity<crate::workbench::Workbench>,
    page: Page,
    expand_editor_nav: bool,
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
    recent: recent_ui::Recent,
    job_view: jobs_ui::JobView,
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

enum CapturedInput<'a> {
    Text {
        position: labelize_printer_core::document::SourcePosition,
        before: &'a str,
        after: &'a str,
    },
    Binary(String),
}

fn input_excerpt(data: &[u8], digest: &str, offset: usize) -> Option<String> {
    match captured_input(data, digest, offset)? {
        CapturedInput::Text { before, after, .. } => Some(format!("{before}▏{after}")),
        CapturedInput::Binary(hex) => Some(hex),
    }
}

// One verification path for the editor dialog and the job detail panel.
fn captured_input<'a>(data: &'a [u8], digest: &str, offset: usize) -> Option<CapturedInput<'a>> {
    use labelize_printer_core::{document::SourcePosition, engine::protocol::JobReportV2};
    if offset > data.len() || JobReportV2::input_digest(data) != digest {
        return None;
    }
    if let Some(position) = SourcePosition::at(data, offset) {
        let s = std::str::from_utf8(data).ok()?;
        let start = s.ceil_char_boundary(offset.saturating_sub(320));
        let end = s.floor_char_boundary((offset + 320).min(s.len()));
        return Some(CapturedInput::Text {
            position,
            before: &s[start..offset],
            after: &s[offset..end],
        });
    }
    let start = offset.saturating_sub(64);
    let end = (offset + 64).min(data.len());
    let mut bytes = data[start..end]
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>();
    bytes.insert(offset - start, "▏".into());
    Some(CapturedInput::Binary(bytes.join(" ")))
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
        let worker = worker::spawn(paths.clone());
        Self::with_worker(paths, font, preferences, worker, window, cx)
    }

    fn with_worker(
        paths: AppPaths,
        font: Font,
        preferences: Preferences,
        (commands, events): (mpsc::Sender<Work>, async_channel::Receiver<Event>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let jobs_search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(preferences.language.text(Text::FilterJobs))
        });
        cx.subscribe(
            &jobs_search,
            |s, _, e: &gpui_component::input::InputEvent, cx| {
                if matches!(e, gpui_component::input::InputEvent::Change) {
                    s.job_view.select(None);
                    s.scroll.set_offset(Point::default());
                    cx.notify();
                }
            },
        )
        .detach();
        let preferences_path = paths.root.join("desktop.json");
        let draft = Settings::default();
        let output_dir = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(draft.output_dir.to_string_lossy().into_owned())
        });
        cx.subscribe(
            &output_dir,
            |_, _, event: &gpui_component::input::InputEvent, cx| {
                use gpui_component::input::InputEvent;
                if matches!(
                    event,
                    InputEvent::Focus | InputEvent::Blur | InputEvent::Change
                ) {
                    cx.notify();
                }
            },
        )
        .detach();
        let width =
            cx.new(|cx| InputState::new(window, cx).default_value(draft.width_mm.to_string()));
        let height =
            cx.new(|cx| InputState::new(window, cx).default_value(draft.height_mm.to_string()));
        for input in [&width, &height] {
            cx.subscribe(
                input,
                |app, _, event: &gpui_component::input::InputEvent, cx| {
                    if app.page.is_settings()
                        && matches!(event, gpui_component::input::InputEvent::Change)
                    {
                        cx.notify();
                    }
                },
            )
            .detach();
        }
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
        cx.observe_in(&studio, window, |s, _, w, cx| {
            if s.page == Page::Recent {
                s.sync_recent(w, cx);
            }
            if matches!(s.page, Page::Studio | Page::Recent) {
                cx.notify();
            }
        })
        .detach();
        cx.observe_window_bounds(window, |s, w, cx| {
            if s.page == Page::Recent {
                s.sync_recent(w, cx);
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
            expand_editor_nav: false,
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
            recent: Default::default(),
            job_view: Default::default(),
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
                self.focus.focus(window);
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
                                self.job_view.select(None);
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
        if self.snapshot.as_ref().is_some_and(|old| {
            (old.job_filter, old.job_offset) != (snapshot.job_filter, snapshot.job_offset)
        }) {
            self.job_view.select(None);
        }
        self.job_view.reconcile(&snapshot);
        let refresh_recent = self.page == Page::Recent
            && self
                .snapshot
                .as_ref()
                .is_none_or(|prev| prev.settings != snapshot.settings);
        self.snapshot = Some(snapshot);
        self.connection_error = None;
        if refresh_recent {
            self.refresh_recent(window, cx);
        }
    }

    fn change_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != page {
            self.page = page;
            self.sync_recent(window, cx);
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

    fn sidebar(&self, width: Pixels, can_expand: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = width == px(RAIL);
        let language = self.preferences.language;
        let app = cx.weak_entity();
        let held = self.snapshot.as_ref().map_or(0, |s| s.held_count);
        let mut nav = div()
            .debug_selector(|| "navigation".into())
            .w(width)
            .flex_shrink_0()
            .h_full()
            .flex()
            .flex_col()
            .px_2()
            .gap_1()
            .pb_2()
            .bg(rgb(0xffffff))
            .border_r_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .h(px(48.))
                    .mb_1()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_1()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .when(compact, |d| d.justify_center())
                    .child(img(self.logo.clone()).size(px(24.)).flex_shrink_0())
                    .when(!compact, |d| {
                        d.child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .font_family(branding::DISPLAY)
                                .child("Labelize Studio"),
                        )
                    }),
            );
        for (index, page, icon) in [
            (0, Page::Studio, Icon::new(IconName::LayoutDashboard)),
            (1, Page::Recent, Icon::new(Glyph::History)),
            (2, Page::Jobs, Icon::new(Glyph::Jobs)),
        ] {
            let title = page.title(language);
            let needs_attention = page == Page::Jobs && held > 0;
            nav = nav.child(
                div()
                    .relative()
                    .flex_shrink_0()
                    .child(
                        nav_button(("nav", index as usize), compact, self.page == page, title)
                            .debug_selector(move || format!("nav-{index}"))
                            .tooltip(if needs_attention {
                                format!("{} · {} ({held})", title, self.text(Text::HeldJobs))
                            } else {
                                title.to_owned()
                            })
                            .icon(icon)
                            .on_click(cx.listener(move |s, _, w, cx| s.change_page(page, w, cx))),
                    )
                    .when(needs_attention && !compact, |d| {
                        d.child(
                            div()
                                .debug_selector(|| "pending-count".into())
                                .absolute()
                                .right_2()
                                .top(px(6.))
                                .h(px(20.))
                                .min_w(px(20.))
                                .px_1()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_xs()
                                .font_family(branding::MONO)
                                .rounded_sm()
                                .bg(rgb(0xfffbeb))
                                .text_color(rgb(WARNING))
                                .child(held.to_string()),
                        )
                    })
                    .when(needs_attention && compact, |d| {
                        d.child(
                            div()
                                .absolute()
                                .right_1()
                                .top_1()
                                .size(px(7.))
                                .rounded_full()
                                .bg(rgb(WARNING)),
                        )
                    }),
            );
        }
        nav.child(div().flex_1())
            .when(can_expand, |d| {
                d.child(
                    nav_button(
                        "toggle-navigation",
                        compact,
                        false,
                        self.text(Text::CollapseNavigation),
                    )
                    .icon(if compact {
                        IconName::PanelLeftOpen
                    } else {
                        IconName::PanelLeftClose
                    })
                    .tooltip(self.text(if compact {
                        Text::ExpandNavigation
                    } else {
                        Text::CollapseNavigation
                    }))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.expand_editor_nav = !s.expand_editor_nav;
                        cx.notify();
                    })),
                )
            })
            .child(div().h(px(1.)).bg(rgb(BORDER)))
            .child(language_picker(
                language,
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
                    self.page.is_settings(),
                    self.text(Text::Settings),
                )
                .debug_selector(|| "nav-settings".into())
                .icon(IconName::Settings)
                .tooltip(self.text(Text::Settings))
                .on_click(cx.listener(|s, _, w, cx| s.change_page(Page::Settings, w, cx))),
            )
    }

    fn status(&self, width: Pixels, cx: &Context<Self>) -> Div {
        let narrow = width < px(700.);
        let ready = self.printer_ready();
        let (label, color) = if self.connection_error.is_some() {
            (Text::Disconnected, ERROR)
        } else if !self.connected() {
            (Text::Connecting, MUTED)
        } else if ready {
            (Text::PrinterReady, SUCCESS)
        } else if self.printer_enabled() {
            (Text::PrinterNotReady, WARNING)
        } else {
            (Text::LocalExports, SUCCESS)
        };
        let mut bar = status_bar();
        if self.page == Page::Studio {
            bar = bar.child(self.studio.read(cx).status(width < px(1020.), cx));
        } else {
            let language = self.preferences.language;
            let summary = match self.page {
                Page::Jobs => {
                    let total = self.snapshot.as_ref().map_or(0, |s| s.job_total);
                    if total == 1 {
                        self.text(Text::OneJob).to_string()
                    } else {
                        language.format(Text::RecordCount, &[("count", &total.to_string())])
                    }
                }
                Page::Recent => format!(
                    "{} · {}",
                    self.text(Text::RecentFiles),
                    file_count(language, self.studio.read(cx).recent.len())
                ),
                Page::Settings => self.text(Text::DefaultScope).to_owned(),
                _ => self.page.title(language).to_owned(),
            };
            bar = bar.child(div().flex_1().truncate().child(summary));
        }
        let text = self.text(label);
        let setup = self.text(Text::SystemPrinter);
        bar.child(
            div()
                .id("printer-status")
                .flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .tooltip(move |w, cx| {
                    gpui_component::tooltip::Tooltip::new(format!("{setup} · {text}")).build(w, cx)
                })
                .child(div().size(px(7.)).rounded_full().bg(rgb(color)))
                .when(
                    width >= px(900.) && self.connected() && self.connection_error.is_none(),
                    |d| {
                        d.child(self.text(Text::Connected))
                            .child(div().w(px(1.)).h(px(12.)).bg(rgb(BORDER)))
                    },
                )
                .when(!narrow || self.page != Page::Studio, |d| d.child(text))
                .on_click(cx.listener(|s, _, w, cx| s.change_page(Page::Setup, w, cx))),
        )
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
}

pub(crate) fn file_count(language: Language, count: usize) -> String {
    if count == 1 {
        language.text(Text::OneFile).to_string()
    } else {
        language.format(Text::FileCount, &[("count", &count.to_string())])
    }
}

// Prefer whole trailing components. Keep the suffix of an oversized
// filename, including its extension. Commands and tooltips use the full path.
pub(crate) fn path_label(path: &Path, limit: usize) -> String {
    let label = path.to_string_lossy();
    let length = label.chars().count();
    if length <= limit {
        return label.into_owned();
    }
    if limit == 0 {
        return String::new();
    }
    let mut components = path.components();
    while components.next().is_some() {
        let rest = components.as_path();
        if rest.as_os_str().is_empty() {
            break;
        }
        if rest.to_string_lossy().chars().count() + 2 <= limit {
            return Path::new("…").join(rest).to_string_lossy().into_owned();
        }
    }
    let tail = label.chars().skip(length - limit + 1);
    std::iter::once('…').chain(tail).collect()
}

pub(crate) enum FileRow {
    Start,
    Browse { selected: bool },
}

fn opened_at(language: Language, opened: i64, today: chrono::NaiveDate) -> Option<String> {
    let local = chrono::DateTime::from_timestamp(opened, 0)?.with_timezone(&chrono::Local);
    let day = match (today - local.date_naive()).num_days() {
        0 => language.text(Text::Today).to_owned(),
        1 => language.text(Text::Yesterday).to_owned(),
        _ => local.format("%m-%d").to_string(),
    };
    Some(format!("{day} {}", local.format("%H:%M")))
}

pub(crate) fn file_row(
    index: usize,
    path: &Path,
    language: Language,
    info: Option<&labelize_printer::session::RecentInfo>,
    mode: FileRow,
    show_time: bool,
) -> Stateful<Div> {
    let start = matches!(mode, FileRow::Start);
    let selected = matches!(mode, FileRow::Browse { selected: true });
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let full_path = path.to_string_lossy().into_owned();
    let folder = path_label(path.parent().unwrap_or(path), if start { 46 } else { 32 });
    let format = path
        .extension()
        .and_then(|v| v.to_str())
        .map(str::to_ascii_uppercase)
        .unwrap_or_default();
    let design = info.map_or(format == "JSON", |i| i.kind == DocumentKind::Design);
    let kind = if design {
        language.text(Text::DesignSource).to_owned()
    } else if start && !format.is_empty() && format.len() <= 5 {
        format
    } else {
        language.text(Text::PrintCommands).to_owned()
    };
    let time = info
        .filter(|_| show_time)
        .and_then(|i| opened_at(language, i.opened, chrono::Local::now().date_naive()));
    let mut tooltip = full_path;
    let media = info.and_then(|i| i.preview).map(|m| {
        let dimensions = format!(
            "{} × {} mm",
            crate::studio::number(m.width_mm),
            crate::studio::number(m.height_mm)
        );
        let details = format!(
            "{dimensions} · {} · {} dpmm",
            language.page_count(m.pages),
            m.dpmm
        );
        tooltip.push_str(&format!(
            "\n{} · {details}",
            language.text(Text::LastPreview)
        ));
        if start {
            details
        } else {
            dimensions
        }
    });
    let icon = Icon::new(if design { Glyph::Design } else { Glyph::Code });
    let badge = div()
        .text_xs()
        .px_1()
        .rounded_sm()
        .flex_shrink_0()
        .bg(rgb(if design || selected { TINT } else { SUBTLE }))
        .text_color(rgb(if design || selected { PRIMARY } else { MUTED }))
        .child(kind);
    div()
        .id(("recent", index))
        .debug_selector(move || format!("recent-{index}"))
        .px(if start { px(16.) } else { px(12.) })
        .py_3()
        .flex()
        .items_center()
        .gap_2()
        .min_w_0()
        .flex_shrink_0()
        .cursor_pointer()
        .border_t_1()
        .border_color(rgb(BORDER))
        .bg(rgb(if selected { 0xf2f5ff } else { 0xffffff }))
        .relative()
        .when(selected, |d| {
            d.child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(2.))
                    .bg(rgb(ACCENT)),
            )
        })
        .hover(|d| d.bg(rgb(TINT)))
        .when(start, |d| {
            d.child(
                div()
                    .size(px(32.))
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .bg(rgb(if design { TINT } else { SUBTLE }))
                    .child(
                        Icon::new(if design {
                            Glyph::Design
                        } else {
                            Glyph::Document
                        })
                        .size(px(16.))
                        .text_color(rgb(ACCENT)),
                    ),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .when(!start, |d| {
                            d.child(icon.size(px(15.)).text_color(rgb(ACCENT)))
                        })
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_family(branding::MONO)
                                .min_w_0()
                                .truncate()
                                .child(name),
                        )
                        .when(!start, |d| d.child(div().flex_1()))
                        .when(start || show_time, |d| d.child(badge)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .w_full()
                        .child(div().min_w_0().flex_1().truncate().child(folder))
                        .when_some(media.filter(|_| show_time), |d, text| {
                            d.child(
                                div()
                                    .font_family(branding::MONO)
                                    .text_xs()
                                    .min_w_0()
                                    .truncate()
                                    .child(text),
                            )
                        })
                        .when_some(time, |d, time| d.child(div().flex_shrink_0().child(time))),
                ),
        )
        .tooltip(move |w, cx| {
            gpui_component::tooltip::Tooltip::new(tooltip.clone())
                .max_w(px(480.))
                .build(w, cx)
        })
}

fn button_row() -> Div {
    div().flex().flex_wrap().min_w_0().gap_2()
}

fn scroll_area(id: &'static str, handle: &ScrollHandle, body: impl IntoElement) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .relative()
        .child(
            div()
                .id(id)
                .debug_selector(move || id.into())
                .size_full()
                .overflow_y_scroll()
                .track_scroll(handle)
                .child(body),
        )
        .vertical_scrollbar(handle)
}

fn card(compact: bool) -> Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_4()
        .p(if compact { px(14.) } else { px(20.) })
        .rounded(px(8.))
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

fn nav_button(
    id: impl Into<ElementId>,
    compact: bool,
    selected: bool,
    title: &'static str,
) -> Button {
    Button::new(id)
        .ghost()
        .w_full()
        .h(px(32.))
        .rounded(px(6.))
        .when(compact, |b| b.px_0().justify_center())
        .when(!compact, |b| {
            b.px_2().justify_start().child(
                div()
                    .text_size(px(13.))
                    .line_height(relative(1.))
                    .child(title),
            )
        })
        .text_color(rgb(MUTED))
        .selected(selected)
        .when(selected, |b| {
            b.bg(rgb(TINT))
                .text_color(rgb(PRIMARY))
                .font_weight(FontWeight::SEMIBOLD)
        })
}

fn language_picker(
    current: Language,
    compact: bool,
    disabled: bool,
    choose: impl Fn(Language, &mut Window, &mut App) + Clone + 'static,
) -> impl IntoElement {
    let picker = nav_button("switch-language", compact, false, current.name())
        .icon(IconName::Globe)
        .when(compact, |b| {
            b.tooltip(current.text(Text::InterfaceLanguage))
        })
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
        });
    div()
        .relative()
        .flex_shrink_0()
        .child(picker)
        .when(!compact, |d| {
            d.child(
                div()
                    .absolute()
                    .right_2()
                    .top_2()
                    .text_color(rgb(MUTED))
                    .child(Icon::new(IconName::ChevronsUpDown).size(px(16.))),
            )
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
        let width = window.viewport_size().width;
        let editing = self.page == Page::Studio && !self.studio.read(cx).is_empty();
        let nav_width = sidebar_width(width, editing, self.expand_editor_nav);
        let narrow = window.viewport_size().width < px(700.);
        let mut content = div().flex_1().min_w_0().min_h_0().flex().flex_col();
        if !matches!(self.page, Page::Updates | Page::Engine)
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
                            .on_click(cx.listener(|s, _, w, cx| {
                                let target =
                                    if s.updates.offer.is_none() && s.updates.recovery.is_none() {
                                        Page::Engine
                                    } else {
                                        Page::Updates
                                    };
                                s.change_page(target, w, cx)
                            })),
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
            let language = self.preferences.language;
            let title = if self.page.is_settings() {
                self.text(Text::Settings)
            } else {
                self.page.title(language)
            };
            let header = div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_3()
                .px_4()
                .h(px(if window.viewport_size().height < px(500.) {
                    36.
                } else {
                    48.
                }))
                .bg(rgb(0xffffff))
                .border_b_1()
                .border_color(rgb(BORDER))
                .child(
                    div()
                        .text_size(px(14.))
                        .font_family(branding::DISPLAY)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .when(!narrow, |d| {
                    d.child(
                        div()
                            .text_xs()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(MUTED))
                            .child(self.page.description(language)),
                    )
                })
                .when(width >= px(1120.), |d| {
                    let hint = match self.page {
                        Page::Recent => Text::RecentLimit,
                        Page::Settings => Text::LocalSettings,
                        _ => Text::LocalOnly,
                    };
                    d.child(div().flex_1()).child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .flex_shrink_0()
                            .child(self.text(hint)),
                    )
                });
            content = content.child(header);
            if let Some(notice) = &self.notice {
                content = content.child(
                    div()
                        .id("page-message")
                        .max_h(px(66.))
                        .overflow_y_scroll()
                        .child(match notice {
                            Ok(s) => banner(s.display(language), false),
                            Err(s) => banner(s.display(language), true),
                        }),
                );
            }
            if self.connection_error.is_some() {
                content = content.child(
                    button_row()
                        .items_center()
                        .bg(rgb(0xfef2f2))
                        .px_3()
                        .py_1()
                        .child(
                            div()
                                .text_xs()
                                .flex_1()
                                .text_color(rgb(ERROR))
                                .child(self.text(Text::ReconnectDescription)),
                        )
                        .child(self.refresh_button(cx)),
                );
            }
            let available = width - nav_width;
            content = match self.page {
                Page::Recent => content.child(self.recent_page(available, cx)),
                Page::Jobs => content.child(self.jobs(
                    available,
                    window.viewport_size().height < px(540.),
                    cx,
                )),
                Page::Studio => unreachable!(),
                _ => content.child(self.settings_page(available, cx)),
            };
        }
        div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(SURFACE))
            .font(self.font.clone())
            .text_size(px(13.))
            .line_height(relative(1.4))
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
                    .child(self.sidebar(nav_width, editing && width >= px(1120.), cx))
                    .child(content),
            )
            .child(self.status(width, cx))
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
