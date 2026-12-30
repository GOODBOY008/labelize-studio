//! Exercise the actual desktop shell without starting a print daemon,
//! installing devices or persisting preferences in the user's home.
use super::{
    AppPaths, HoldReason, JobFilter, JobRecord, JobState, Language, OutputFormat, Page,
    Preferences, PrintJobInput, PrinterApp, RenderMode, Root, Settings, Snapshot, Work,
};
use gpui::{font, px, size, AppContext, Entity, Modifiers, TestAppContext, VisualTestContext};
use std::sync::mpsc;

pub(super) struct Fixture<'a> {
    pub app: Entity<PrinterApp>,
    pub dir: tempfile::TempDir,
    pub commands: mpsc::Receiver<Work>,
    pub cx: &'a mut VisualTestContext,
}

fn snapshot(paths: &AppPaths) -> Snapshot {
    let settings = Settings {
        output_dir: paths.root.join("output"),
        ..Default::default()
    };
    let mut job = JobRecord {
        id: "fixture-held".into(),
        title: "运单.zpl".into(),
        created_at: "2026-12-01T10:44:13Z".into(),
        updated_at: "2026-12-01T10:44:16Z".into(),
        state: JobState::Held,
        source: "desktop".into(),
        input: PrintJobInput::Zpl {
            file: "original.zpl".into(),
        },
        settings: settings.clone(),
        transport_complete: true,
        page_count: 2,
        output_files: Vec::new(),
        error: None,
        attempts: 1,
        engine: None,
        lifecycle: Default::default(),
    };
    job.lifecycle.hold = Some(HoldReason::Approval);
    let mut saved = job.clone();
    saved.lifecycle.hold = None;
    saved.id = "fixture-saved".into();
    saved.title = "Shipping.zpl".into();
    saved.state = JobState::Saved;
    saved
        .output_files
        .push(settings.output_dir.join("Shipping.pdf"));
    Snapshot {
        version: "fixture".into(),
        notices: Default::default(),
        engine: None,
        settings,
        jobs: vec![job, saved],
        held_count: 1,
        job_total: 2,
        job_filter: JobFilter::All,
        job_offset: 0,
        raw_listening: false,
        platform: Default::default(),
    }
}

impl<'a> Fixture<'a> {
    pub fn new(cx: &'a mut TestAppContext) -> Self {
        cx.update(gpui_component::init);
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(dir.path().into()).unwrap();
        let status = snapshot(&paths);
        let (tx, commands) = mpsc::channel();
        let (_, rx) = async_channel::unbounded();
        let prefs = Preferences {
            language: Language::English,
            automatic_updates: false,
            ..Default::default()
        };
        let mut app = None;
        let (_, cx) = cx.add_window_view(|w, cx| {
            let view = cx.new(|cx| {
                PrinterApp::with_worker(paths, font(".SystemUIFont"), prefs, (tx, rx), w, cx)
            });
            view.update(cx, |s, cx| s.apply_snapshot(status, true, w, cx));
            app = Some(view.clone());
            Root::new(view, w, cx)
        });
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.run_until_parked();
        Self {
            app: app.unwrap(),
            dir,
            commands,
            cx,
        }
    }

    pub fn click(&mut self, id: &'static str) {
        let bounds = self
            .cx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("missing {id}"));
        self.cx
            .simulate_click(bounds.center(), Modifiers::default());
        self.cx.run_until_parked();
    }

    pub fn at(&mut self, page: Page) -> bool {
        self.cx.update(|_, cx| self.app.read(cx).page == page)
    }
}

#[gpui::test]
fn settings_tabs_validate_the_draft_and_submit_the_selected_defaults(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    f.click("nav-settings");
    assert!(f.at(Page::Settings));
    let paper = f.cx.debug_bounds("settings-paper").unwrap();
    let panel = f.cx.debug_bounds("settings-scroll").unwrap();
    assert!(panel.contains(&paper.center()));
    for (id, page) in [
        ("settings-printer-tab", Page::Setup),
        ("settings-update-tab", Page::Updates),
        ("settings-engine-tab", Page::Engine),
        ("settings-output-tab", Page::Settings),
    ] {
        f.click(id);
        assert!(f.at(page), "{id}");
    }
    assert!(matches!(f.commands.try_recv(), Ok(Work::Refresh)));
    f.cx.update(|w, cx| {
        f.app.update(cx, |s, cx| {
            s.activity = None;
            s.width.update(cx, |state, cx| state.set_value("", w, cx));
            cx.notify();
        })
    });
    f.cx.run_until_parked();
    f.click("save-settings");
    assert!(f.commands.try_recv().is_err());
    assert!(f
        .cx
        .update(|_, cx| f.app.read(cx).notice.as_ref().is_some_and(Result::is_err)));
    f.cx.update(|w, cx| {
        f.app
            .read(cx)
            .width
            .clone()
            .update(cx, |state, cx| state.set_value("102", w, cx))
    });
    f.cx.run_until_parked();
    f.click("settings-dpmm-12");
    f.click("settings-format-png");
    f.click("settings-mode-1");
    f.click("save-settings");
    let Work::Save(options) = f.commands.try_recv().unwrap() else {
        panic!("expected settings")
    };
    assert_eq!(options.dpmm, 12);
    assert_eq!(options.format, OutputFormat::Png);
    assert_eq!(options.render_mode, RenderMode::Vector);
    assert_eq!(options.output_dir, f.dir.path().join("output"));
}

#[gpui::test]
fn pending_job_count_stays_at_the_trailing_edge_and_opens_jobs(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    for &language in Language::ALL {
        f.cx.update(|_, cx| {
            f.app.update(cx, |s, cx| {
                s.preferences.language = language;
                cx.notify();
            })
        });
        f.cx.run_until_parked();
        let nav = f.cx.debug_bounds("nav-2").unwrap();
        let badge = f.cx.debug_bounds("pending-count").unwrap();
        assert_eq!(nav.right() - badge.right(), px(8.));
        assert_eq!(nav.center().y, badge.center().y);
        f.click("pending-count");
        assert!(f.at(Page::Jobs));
        f.click("nav-0");
        assert!(f.at(Page::Studio));
    }
}

#[gpui::test]
fn narrow_navigation_keeps_jobs_back_and_settings_reachable(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    assert_eq!(
        f.cx.debug_bounds("navigation").unwrap().size.width,
        px(200.)
    );
    f.cx.simulate_resize(size(px(480.), px(360.)));
    f.cx.run_until_parked();
    assert_eq!(f.cx.debug_bounds("navigation").unwrap().size.width, px(56.));
    for &lang in Language::ALL {
        f.cx.update(|_, cx| {
            f.app.update(cx, |s, cx| {
                s.preferences.language = lang;
                s.studio.update(cx, |w, cx| w.set_language(lang, cx));
                cx.notify();
            })
        });
        f.cx.run_until_parked();
        f.click("nav-2");
        assert!(f.at(Page::Jobs));
        f.click("job-row-0");
        f.click("back-to-jobs");
        f.click("nav-settings");
        f.click("settings-engine-tab");
        assert!(f.at(Page::Engine));
        f.click("settings-output-tab");
        let save = f.cx.debug_bounds("save-settings").unwrap();
        let sheet = f.cx.debug_bounds("settings-scroll").unwrap();
        assert!(
            sheet.size.height > px(32.)
                && save.top() >= sheet.bottom()
                && save.right() <= px(480.)
                && save.bottom() <= px(360.),
            "{sheet:?} {save:?}"
        );
        f.click("nav-1");
        assert!(f.at(Page::Recent));
        f.click("nav-0");
        assert!(f.at(Page::Studio));
    }
}

#[test]
fn compact_paths_keep_the_leaf_and_never_split_utf8() {
    use std::path::Path;
    let path = Path::new("托运文件夹").join("仓库").join("订单.zpl");
    let long = path.to_string_lossy();
    assert_eq!(super::path_label(&path, long.chars().count()), long);
    assert_eq!(
        super::path_label(&path, 11),
        Path::new("…")
            .join("仓库")
            .join("订单.zpl")
            .to_string_lossy()
    );
    assert_eq!(super::path_label(&path, 6), "…单.zpl");
    assert_eq!(super::path_label(&path, 1), "…");
    assert_eq!(super::path_label(&path, 0), "");
}

#[test]
fn recent_dates_are_relative_to_the_local_calendar() {
    use chrono::Local;
    let opened = Local::now();
    let day = opened.date_naive();
    let label = |lang, today| super::opened_at(lang, opened.timestamp(), today).unwrap();
    assert!(label(Language::Chinese, day).starts_with("今天 "));
    assert!(label(Language::English, day.succ_opt().unwrap()).starts_with("Yesterday "));
    assert_eq!(
        label(Language::English, day.pred_opt().unwrap()),
        opened.format("%m-%d %H:%M").to_string()
    );
    assert!(super::opened_at(Language::English, i64::MAX, day).is_none());
}

#[gpui::test]
fn idle_directory_shortening_never_changes_the_editable_or_submitted_path(cx: &mut TestAppContext) {
    use gpui::Focusable;
    let mut f = Fixture::new(cx);
    f.click("nav-settings");
    let folder = f
        .dir
        .path()
        .join("international-shipping-labels")
        .join("上海")
        .join("output");
    let expected = folder.to_string_lossy().into_owned();
    let input = f.cx.update(|_, cx| f.app.read(cx).output_dir.clone());
    f.cx.update(|w, cx| input.update(cx, |state, cx| state.set_value(expected.clone(), w, cx)));
    f.cx.run_until_parked();
    f.click("short-display-path");
    assert!(f.cx.update(|w, cx| input.focus_handle(cx).is_focused(w)));
    assert!(f.cx.debug_bounds("editing-output-path").is_some());
    assert_eq!(
        f.cx.update(|_, cx| input.read(cx).value().to_string()),
        expected
    );
    let initial = f.cx.update(|_, cx| f.app.read(cx).draft.antialias);
    f.click("default-antialias");
    assert!(f.cx.update(|_, cx| f.app.read(cx).draft.antialias) != initial);
    f.click("save-settings");
    let Work::Save(saved) = f.commands.try_recv().unwrap() else {
        panic!("expected settings submission")
    };
    assert_eq!(saved.output_dir, folder);
    assert_ne!(saved.antialias, initial);
}
