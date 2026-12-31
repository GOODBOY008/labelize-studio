use super::*;
use crate::studio_worker::{self, Preview};
use labelize_printer::{
    preview_images::{self, PreviewImages},
    session::{Draft, RecentInfo},
};
use labelize_printer_core::{
    design::TemplateLanguage,
    document::{self, TemplateRecord},
};
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicBool, Ordering},
};

const SPLIT_WIDTH: f32 = 780.;
const RECENT_REQUEST: &str = "recent-file-preview";

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Filter {
    #[default]
    All,
    Commands,
    Designs,
}

impl Filter {
    fn matches(self, path: &Path, info: Option<&RecentInfo>) -> bool {
        let design = info
            .map(|i| i.kind == DocumentKind::Design)
            .unwrap_or_else(|| {
                path.extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("json"))
            });
        match self {
            Self::All => true,
            Self::Commands => !design,
            Self::Designs => design,
        }
    }
}

struct RecentPreview {
    images: Arc<PreviewImages>,
    count: usize,
    kind: DocumentKind,
    dpmm: i32,
}

#[derive(Default)]
pub(super) struct Recent {
    filter: Filter,
    selected: Option<PathBuf>,
    cancel: Arc<AtomicBool>,
    preview: Option<Result<RecentPreview, Message>>,
}

impl Recent {
    fn selection(
        &self,
        files: &[PathBuf],
        info: &BTreeMap<PathBuf, RecentInfo>,
    ) -> Option<PathBuf> {
        let mut options = files
            .iter()
            .filter(|p| self.filter.matches(p, info.get(*p)));
        self.selected
            .as_ref()
            .filter(|p| options.clone().any(|v| v == *p))
            .or_else(|| options.next())
            .cloned()
    }
}

// Reuse the same bounded, cancellable engine queue as open documents. A recent
// file preview never inserts a tab, modifies the MRU list or replaces a draft.
fn preview_file(
    path: &Path,
    paths: &AppPaths,
    defaults: Settings,
    cancel: Arc<AtomicBool>,
) -> anyhow::Result<Preview> {
    let bytes = document::read_input(path)?;
    let kind = DocumentKind::detect(path, &bytes)?;
    let options = Draft::open_file(defaults, kind).options;
    let template = TemplateLanguage::from_template_path(path).map(|language| TemplateRecord {
        language,
        values: Default::default(),
    });
    studio_worker::preview(paths, bytes, kind, options, template, cancel)
}

// The engine returns the full-resolution image. Fit the physical page into
// the remaining canvas, independently of the image's intrinsic pixel size.
fn paper_bounds(area: Bounds<Pixels>, width: f32, height: f32) -> Option<Bounds<Pixels>> {
    let w = (area.size.width - px(48.)).min(px(440.));
    let h = (area.size.height - px(48.)).min(px(388.));
    if w <= px(0.) || h <= px(0.) || width <= 0. || height <= 0. {
        return None;
    }
    let scale = (w / width).min(h / height);
    let page = size(scale * width, scale * height);
    Some(Bounds::new(
        area.center() - point(page.width * 0.5, page.height * 0.5),
        page,
    ))
}

impl PrinterApp {
    pub(super) fn sync_recent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.studio.read(cx);
        let width = window.viewport_size().width;
        let next = if self.page == Page::Recent
            && width - sidebar_width(width, false, false) >= px(SPLIT_WIDTH)
        {
            self.recent
                .selection(&workspace.recent, &workspace.recent_info)
        } else {
            None
        };
        if self.recent.selected != next {
            self.select_recent(next, window, cx);
        }
    }

    pub(super) fn refresh_recent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.recent.selected.clone() {
            self.select_recent(Some(path), window, cx);
        }
    }

    fn select_recent(
        &mut self,
        path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recent.cancel.store(true, Ordering::Release);
        if let Some(Ok(old)) = self.recent.preview.take() {
            crate::studio::retire_images(old.images, window.window_handle(), cx);
        }
        let queue = self.studio.read(cx).update_previews();
        queue.cancel(RECENT_REQUEST);
        self.recent.selected = path.clone();
        cx.notify();
        let Some(path) = path else { return };
        let paths = self.paths.clone();
        let defaults = self
            .snapshot
            .as_ref()
            .map(|s| s.settings.clone())
            .unwrap_or_default();
        let dpmm = defaults.dpmm;
        let cancel = Arc::new(AtomicBool::new(false));
        self.recent.cancel = cancel.clone();
        let result = queue.submit(RECENT_REQUEST.into(), move |cancel| {
            preview_file(&path, &paths, defaults, cancel)
        });
        let token = cancel.clone();
        cx.spawn(async move |this, cx| {
            let event = result.recv().await;
            if cancel.load(Ordering::Acquire) {
                return;
            }
            let decoded = cx
                .background_executor()
                .spawn(async move {
                    let preview = event
                        .map_err(|_| Message::Label(Text::DiagnosticPreviewCancelled))?
                        .map_err(|e| match e {
                            labelize_printer::preview_queue::PreviewError::Cancelled => {
                                Message::Label(Text::DiagnosticPreviewCancelled)
                            }
                            labelize_printer::preview_queue::PreviewError::Render(error) => {
                                Message::from_error(&error)
                            }
                        })?;
                    if let Some(problem) = preview.problem {
                        return Err(Message::PrintJob(problem, preview.template.is_some()));
                    }
                    let count = preview.pages.len();
                    if count == 0 {
                        return Err(Text::EmptyPreview.into());
                    }
                    let kind = preview.kind;
                    let pages = preview.pages.into_iter().take(1).collect();
                    let images = preview_images::load(
                        preview.directory.path().into(),
                        pages,
                        0,
                        cancel.clone(),
                    )
                    .map_err(|e| Message::Diagnostic(e.to_string()))?;
                    Ok(RecentPreview {
                        images,
                        count,
                        kind,
                        dpmm,
                    })
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                if !token.load(Ordering::Acquire) && s.page == Page::Recent {
                    s.recent.preview = Some(decoded);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn recent_page(&self, available: Pixels, cx: &Context<Self>) -> Div {
        let language = self.preferences.language;
        let workspace = self.studio.read(cx);
        let files = &workspace.recent;
        let info = &workspace.recent_info;
        let filter = self.recent.filter;
        let compact = available < px(SPLIT_WIDTH);
        let mut filters = button_row()
            .items_center()
            .gap_1()
            .px_3()
            .py_2()
            .bg(rgb(SURFACE));
        for (i, (kind, title)) in [
            (Filter::All, Text::All),
            (Filter::Commands, Text::PrintCommands),
            (Filter::Designs, Text::DesignSource),
        ]
        .into_iter()
        .enumerate()
        {
            let count = files
                .iter()
                .filter(|path| kind.matches(path, info.get(*path)))
                .count();
            filters = filters.child(
                choice_button(("recent-filter", i), filter == kind)
                    .debug_selector(move || format!("recent-filter-{i}"))
                    .small()
                    .h(px(28.))
                    .compact()
                    .outline()
                    .label(format!("{} ({count})", self.text(title)))
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.recent.filter = kind;
                        s.scroll.set_offset(Point::default());
                        s.sync_recent(w, cx);
                        cx.notify();
                    })),
            );
        }
        let mut list = div().flex().flex_col().w_full();
        let mut count = 0;
        for (i, path) in files
            .iter()
            .enumerate()
            .filter(|(_, path)| filter.matches(path, info.get(*path)))
        {
            count += 1;
            let current = self.recent.selected.as_ref() == Some(path);
            let pick = path.clone();
            let open = path.clone();
            list = list.child(
                file_row(
                    i,
                    path,
                    language,
                    info.get(path),
                    FileRow::Browse { selected: current },
                    available >= px(500.),
                )
                .child(
                    Button::new(("recent-open", i))
                        .small()
                        .ghost()
                        .icon(IconName::ArrowRight)
                        .tooltip(self.text(Text::OpenFile))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            cx.stop_propagation();
                            s.open_document(open.clone(), w, cx);
                        })),
                )
                .on_click(cx.listener(move |s, event: &ClickEvent, w, cx| {
                    if event.click_count() > 1 || compact {
                        s.open_document(pick.clone(), w, cx);
                    } else if !current || s.recent.preview.as_ref().is_some_and(Result::is_err) {
                        s.select_recent(Some(pick.clone()), w, cx);
                    }
                })),
            );
        }
        if count == 0 {
            list = list.child(
                div()
                    .p_4()
                    .text_color(rgb(MUTED))
                    .child(self.text(Text::NoRecentFiles)),
            );
        }
        let total = file_count(language, count);
        let show_total_above = available >= px(1110.) && !compact;
        if show_total_above {
            filters = filters
                .child(div().flex_1())
                .child(div().text_xs().text_color(rgb(MUTED)).child(total.clone()));
        }
        let left = div()
            .flex()
            .flex_col()
            .min_h_0()
            .h_full()
            .bg(rgb(0xffffff))
            .when(compact, |d| d.flex_1())
            .when(!compact, |d| {
                d.w((available * 0.45).clamp(px(360.), px(500.)))
                    .border_r_1()
                    .border_color(rgb(BORDER))
            })
            .child(filters)
            .child(scroll_area("recent-scroll", &self.scroll, list))
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .p_2()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(if show_total_above {
                                self.text(Text::RecentOpenHint).to_owned()
                            } else {
                                total
                            }),
                    )
                    .child(
                        Button::new("recent-open-other")
                            .small()
                            .ghost()
                            .text_color(rgb(ACCENT))
                            .icon(IconName::FolderOpen)
                            .label(self.text(Text::OpenOtherFile))
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.change_page(Page::Studio, w, cx);
                                s.studio.update(cx, |studio, cx| studio.open(w, cx));
                            })),
                    ),
            );
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(left)
            .when(!compact, |d| {
                d.child(self.recent_preview(available >= px(1110.), cx))
            })
    }

    fn recent_preview(&self, wide: bool, cx: &Context<Self>) -> Div {
        let language = self.preferences.language;
        let mut area = div()
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .bg(rgb(CANVAS))
            .items_center()
            .justify_center()
            .overflow_hidden()
            .child(canvas_grid());
        let mut detail = String::new();
        if self.recent.selected.is_some() {
            match &self.recent.preview {
                Some(Ok(preview)) => {
                    let page = &preview.images.page;
                    detail = format!(
                        "{} · {}×{} mm · {} · {} dpmm",
                        preview.kind.name(),
                        crate::studio::number(page.width_mm),
                        crate::studio::number(page.height_mm),
                        language.page_count(preview.count),
                        preview.dpmm
                    );
                    let image = preview.images.image.clone();
                    let (width, height) = (page.width_mm as f32, page.height_mm as f32);
                    area = area.child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                if let Some(paper) = paper_bounds(bounds, width, height) {
                                    window.paint_quad(fill(paper.dilate(px(1.)), rgb(BORDER)));
                                    if let Err(e) = window.paint_image(
                                        paper,
                                        Corners::default(),
                                        image,
                                        0,
                                        false,
                                    ) {
                                        log::warn!("Could not draw recent preview: {e}");
                                    }
                                }
                            },
                        )
                        .absolute()
                        .inset_0(),
                    );
                }
                Some(Err(error)) => {
                    area = area.child(
                        div()
                            .max_w(px(380.))
                            .max_h_full()
                            .id("recent-preview-error")
                            .overflow_y_scroll()
                            .p_4()
                            .child(banner(error.display(language), true)),
                    );
                }
                None => area = area.child(self.text(Text::RenderingPreview)),
            }
        } else {
            area = area.child(
                div()
                    .text_color(rgb(MUTED))
                    .child(self.text(Text::RecentEmptyHint)),
            );
        }
        let mut panel = div().flex_1().min_w_0().flex().flex_col().child(area);
        if let Some(path) = self.recent.selected.clone() {
            let display = path.to_string_lossy().into_owned();
            let column = |title: &'static str, line: String| {
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .text_xs()
                    .child(div().text_color(rgb(MUTED)).child(title))
                    .child(
                        div()
                            .min_h(px(17.))
                            .font_family(branding::MONO)
                            .truncate()
                            .child(line),
                    )
            };
            let filename = path_label(&path, if wide { 34 } else { 42 });
            let hint = format!("{}\n{detail}\n{display}", self.text(Text::PreviewFromFile));
            let location = if wide {
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap_3()
                    .child(column(self.text(Text::FileAndSize), detail))
                    .child(column(self.text(Text::LocalPath), filename))
            } else {
                column(self.text(Text::PreviewFromFile), detail)
                    .child(div().truncate().text_color(rgb(MUTED)).child(filename))
            };
            panel =
                panel.child(
                    div()
                        .bg(rgb(0xffffff))
                        .border_t_1()
                        .border_color(rgb(BORDER))
                        .p_3()
                        .flex()
                        .items_center()
                        .gap_3()
                        .flex_shrink_0()
                        .child(location.id("recent-location").flex_1().min_w_0().tooltip(
                            move |w, cx| {
                                gpui_component::tooltip::Tooltip::new(hint.clone())
                                    .max_w(px(480.))
                                    .build(w, cx)
                            },
                        ))
                        .child(
                            Button::new("open-recent-file")
                                .debug_selector(|| "open-recent-file".into())
                                .primary()
                                .small()
                                .h(px(36.))
                                .label(self.text(Text::OpenFile))
                                .icon(IconName::FolderOpen)
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.open_document(path.clone(), w, cx)
                                })),
                        ),
                );
        }
        panel
    }
}

#[cfg(test)]
mod tests {
    use super::{
        paper_bounds, point, px, size, BTreeMap, Bounds, DocumentKind, Filter, PathBuf, Recent,
        RecentInfo,
    };

    #[test]
    fn file_filters_use_the_detected_kind_and_support_older_manifests() {
        let files: Vec<PathBuf> = ["packing.ZPL", "old.labelize.JSON", "custom.prn"]
            .map(PathBuf::from)
            .into();
        let info = BTreeMap::from([(
            files[2].clone(),
            RecentInfo {
                opened: 42,
                kind: DocumentKind::Design,
                preview: None,
            },
        )]);
        let mut recent = Recent {
            selected: Some(files[2].clone()),
            filter: Filter::Designs,
            ..Default::default()
        };
        assert_eq!(recent.selection(&files, &info), Some(files[2].clone()));
        recent.filter = Filter::Commands;
        assert_eq!(recent.selection(&files, &info), Some(files[0].clone()));
        recent.filter = Filter::Designs;
        assert_eq!(
            recent.selection(&files, &BTreeMap::new()),
            Some(files[1].clone())
        );
        assert!(recent.selection(&files[..1], &info).is_none());
    }

    #[test]
    fn both_page_orientations_fit_above_the_file_actions() {
        for (w, h) in [(740., 668.), (416., 180.), (416., 860.)] {
            let viewport = Bounds::new(point(px(700.), px(122.)), size(px(w), px(h)));
            for (width, height) in [(102., 152.), (100., 50.), (2000., 30.), (1., 600.)] {
                let paper = paper_bounds(viewport, width, height).unwrap();
                assert!(paper.left() >= viewport.left() + px(23.9));
                assert!(paper.top() >= viewport.top() + px(23.9));
                assert!((paper.center().y - viewport.center().y).abs() < px(0.01));
                assert!(paper.right() <= viewport.right() - px(23.9));
                assert!(paper.bottom() <= viewport.bottom() - px(23.9));
                assert!((paper.size.width / paper.size.height - width / height).abs() < 0.001);
            }
        }
        assert!(paper_bounds(Bounds::default(), 102., 152.).is_none());
    }

    #[gpui::test]
    fn preview_never_opens_or_reorders_tabs_and_cancel_follows_selection(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::ui::{tests::Fixture, Page};
        use std::sync::atomic::Ordering;
        let mut f = Fixture::new(cx);
        f.cx.simulate_resize(size(px(1152.), px(744.)));
        f.cx.run_until_parked();
        let first = f.dir.path().join("sample.zpl");
        let second = f.dir.path().join("demo.labelize.json");
        std::fs::write(&first, b"^XA^FO4,4^FDtest^FS^XZ").unwrap();
        std::fs::write(
            &second,
            include_bytes!("../../../examples/print-templates/shipping.labelize.json"),
        )
        .unwrap();
        let docs = vec![first, second.clone()];
        f.cx.update(|_, cx| {
            f.app.read(cx).studio.clone().update(cx, |s, cx| {
                s.recent = docs.clone();
                cx.notify();
            })
        });
        f.cx.run_until_parked();
        f.click("nav-1");
        let original = f.cx.update(|_, cx| f.app.read(cx).recent.cancel.clone());
        f.click("recent-filter-2");
        assert!(original.load(Ordering::Acquire));
        let current = f.cx.update(|_, cx| {
            let s = f.app.read(cx);
            assert_eq!(s.recent.selected.as_ref(), Some(&second));
            assert_eq!(s.studio.read(cx).recent, docs);
            assert!(s.studio.read(cx).is_empty());
            s.recent.cancel.clone()
        });
        f.click("open-recent-file");
        assert!(f.at(Page::Studio));
        assert!(current.load(Ordering::Acquire));
        f.cx.update(|_, cx| {
            let s = f.app.read(cx);
            assert!(!s.studio.read(cx).is_empty());
            assert!(s.recent.preview.is_none());
            assert!(s.studio.read(cx).recent[0].ends_with("demo.labelize.json"));
        });
    }
}
