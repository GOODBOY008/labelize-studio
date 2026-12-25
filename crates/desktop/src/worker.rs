use anyhow::Context;
use labelize_printer_core::{
    control, platform, AppPaths, Decision, JobFilter, Request, Settings, Snapshot, Store,
};
use std::{sync::mpsc, time::Duration};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    Refresh,
    Save,
    Install,
    Test,
    Retry,
    Browse,
    Decide,
    Remove,
}

pub enum Work {
    Refresh,
    Resume,
    Save(Settings),
    Install(Settings),
    Test(Option<Settings>),
    Retry(String),
    Browse(JobFilter, usize),
    Acknowledge(u64),
    Decide(String, u64, Decision),
    ConfirmReport(
        String,
        u64,
        String,
        labelize_printer_core::approval::Consent,
    ),
    Remove,
}

impl Work {
    pub fn activity(&self) -> Activity {
        match self {
            Self::Refresh | Self::Resume => Activity::Refresh,
            Self::Save(_) => Activity::Save,
            Self::Install(_) => Activity::Install,
            Self::Test(_) => Activity::Test,
            Self::Retry(_) => Activity::Retry,
            Self::Browse(..) | Self::Acknowledge(_) => Activity::Browse,
            Self::Decide(..) | Self::ConfirmReport(..) => Activity::Decide,
            Self::Remove => Activity::Remove,
        }
    }

    fn updates_settings(&self) -> bool {
        matches!(
            self,
            Self::Save(_) | Self::Install(_) | Self::Test(Some(_)) | Self::Remove
        )
    }
}

type Status = Result<Snapshot, String>;

pub enum Event {
    Status(Status),
    Completed {
        activity: Activity,
        updates_settings: bool,
        result: Status,
    },
}

pub fn spawn(paths: AppPaths) -> (mpsc::Sender<Work>, async_channel::Receiver<Event>) {
    let (work, commands) = mpsc::channel::<Work>();
    let (events, updates) = async_channel::unbounded();
    std::thread::spawn(move || {
        let mut session = control::LocalSession::default();
        let initial = control::start_if_needed(&paths)
            .and_then(|()| session.read(&paths, false))
            .map_err(|error| format!("{error:#}"));
        if events.send_blocking(Event::Status(initial)).is_err() {
            return;
        }
        // Poll and perform actions on the same thread so a pre-action snapshot
        // cannot arrive after a completed save or release its busy state.
        let mut page = (JobFilter::All, 0);
        while let Some(event) = match commands.recv_timeout(Duration::from_secs(1)) {
            Ok(work) => {
                let activity = work.activity();
                let updates_settings = work.updates_settings();
                let resume = matches!(work, Work::Resume);
                if let Work::Browse(filter, offset) = &work {
                    page = (*filter, *offset);
                }
                if matches!(work, Work::Test(_)) {
                    page = (JobFilter::All, 0);
                }
                let result = execute(&paths, work, &mut session)
                    .and_then(|s| browse(&paths, s, &mut page))
                    .map_err(|error| format!("{error:#}"));
                Some(if resume {
                    // Recovery is independent of any user action already in flight.
                    Event::Status(result)
                } else {
                    Event::Completed {
                        activity,
                        updates_settings,
                        result,
                    }
                })
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Some(Event::Status(
                session
                    .read(&paths, false)
                    .and_then(|s| browse(&paths, s, &mut page))
                    .map_err(|error| format!("{error:#}")),
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => None,
        } {
            if events.send_blocking(event).is_err() {
                break;
            }
        }
    });
    (work, updates)
}

fn browse(
    paths: &AppPaths,
    mut status: Snapshot,
    page: &mut (JobFilter, usize),
) -> anyhow::Result<Snapshot> {
    if *page != (JobFilter::All, 0) {
        let list = Store::open(paths.clone())?.list_jobs(page.0, page.1)?;
        page.1 = list.offset;
        status.job_filter = page.0;
        status.job_offset = list.offset;
        status.jobs = list.jobs;
        status.job_total = list.total;
        status.held_count = list.held;
    }
    Ok(status)
}

fn execute(
    paths: &AppPaths,
    work: Work,
    session: &mut control::LocalSession,
) -> anyhow::Result<Snapshot> {
    match work {
        Work::Refresh | Work::Resume => {
            control::start_if_needed(paths)?;
            return session.read(paths, matches!(work, Work::Refresh));
        }
        Work::Save(settings) => control::save(paths, settings)?,
        Work::Install(settings) => {
            control::save(paths, settings)?;
            return platform::request_work(paths, Request::Install)
                .and_then(|response| response.decode())
                .context("输出设置已保存，打印机配置失败");
        }
        Work::Test(settings) => {
            if let Some(settings) = settings {
                control::save(paths, settings)?;
            }
            platform::request_work(paths, Request::TestPrint)?.decode::<serde_json::Value>()?;
        }
        Work::Acknowledge(through) => control::dismiss(paths, through)?,
        Work::Browse(..) => {}
        Work::ConfirmReport(id, revision, report_id, consent) => {
            platform::request_work(
                paths,
                Request::DecideV2 {
                    id,
                    revision,
                    report_id,
                    consent,
                },
            )?
            .decode::<serde_json::Value>()?;
        }
        Work::Decide(id, revision, decision) => {
            platform::request_work(
                paths,
                Request::Decide {
                    id,
                    revision,
                    decision,
                },
            )?
            .decode::<serde_json::Value>()?;
        }
        Work::Retry(id) => {
            platform::request_work(paths, Request::Retry { id })?.decode::<serde_json::Value>()?;
        }
        Work::Remove => {
            return platform::request_work(paths, Request::Uninstall)?.decode();
        }
    }
    session.read(paths, false)
}
