use anyhow::Context;
use labelize_printer_core::{
    ipc, platform, AppPaths, Decision, JobFilter, JobList, Request, Settings, Snapshot,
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
    Save(Settings),
    Install(Settings),
    Test(Option<Settings>),
    Retry(String),
    Browse(JobFilter, usize),
    Acknowledge(u64),
    Decide(String, u64, Decision),
    Remove,
}

impl Work {
    pub fn activity(&self) -> Activity {
        match self {
            Self::Refresh => Activity::Refresh,
            Self::Save(_) => Activity::Save,
            Self::Install(_) => Activity::Install,
            Self::Test(_) => Activity::Test,
            Self::Retry(_) => Activity::Retry,
            Self::Browse(..) | Self::Acknowledge(_) => Activity::Browse,
            Self::Decide(..) => Activity::Decide,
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
        let initial = platform::ensure_daemon(&paths)
            .and_then(|()| status(&paths))
            .map_err(|error| format!("{error:#}"));
        if events.send_blocking(Event::Status(initial)).is_err() {
            return;
        }
        // Poll and perform actions on the same thread so a pre-action snapshot
        // cannot arrive after a completed save or release its busy state.
        let mut page = (JobFilter::All, 0);
        while let Some(event) = match commands.recv_timeout(Duration::from_secs(1)) {
            Ok(work) => Some(Event::Completed {
                activity: work.activity(),
                updates_settings: work.updates_settings(),
                result: {
                    if let Work::Browse(filter, offset) = &work {
                        page = (*filter, *offset);
                    }
                    if matches!(work, Work::Test(_)) {
                        page = (JobFilter::All, 0);
                    }
                    execute(&paths, work)
                        .and_then(|s| browse(&paths, s, &mut page))
                        .map_err(|error| format!("{error:#}"))
                },
            }),
            Err(mpsc::RecvTimeoutError::Timeout) => Some(Event::Status(
                status(&paths)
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
        let list: JobList = ipc::request(
            paths,
            Request::Jobs {
                filter: page.0,
                offset: page.1,
            },
        )?
        .decode()?;
        page.1 = list.offset;
        status.job_filter = page.0;
        status.job_offset = list.offset;
        status.jobs = list.jobs;
        status.job_total = list.total;
        status.held_count = list.held;
    }
    Ok(status)
}

fn status(paths: &AppPaths) -> anyhow::Result<Snapshot> {
    ipc::request(paths, Request::Status)?.decode()
}

fn save(paths: &AppPaths, settings: Settings) -> anyhow::Result<()> {
    ipc::request(paths, Request::SaveSettings { settings })?.decode::<Settings>()?;
    Ok(())
}

fn execute(paths: &AppPaths, work: Work) -> anyhow::Result<Snapshot> {
    match work {
        Work::Refresh => {
            platform::ensure_daemon(paths)?;
            return ipc::request(paths, Request::RefreshPlatform)?.decode();
        }
        Work::Save(settings) => save(paths, settings)?,
        Work::Install(settings) => {
            save(paths, settings)?;
            return ipc::request(paths, Request::Install)
                .and_then(|response| response.decode())
                .context("输出设置已保存，打印机配置失败");
        }
        Work::Test(settings) => {
            if let Some(settings) = settings {
                save(paths, settings)?;
            }
            ipc::request(paths, Request::TestPrint)?.decode::<serde_json::Value>()?;
        }
        Work::Acknowledge(through) => {
            ipc::request(paths, Request::AcknowledgeNotices { through })?
                .decode::<serde_json::Value>()?;
        }
        Work::Browse(..) => {}
        Work::Decide(id, revision, decision) => {
            ipc::request(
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
            ipc::request(paths, Request::Retry { id })?.decode::<serde_json::Value>()?;
        }
        Work::Remove => return ipc::request(paths, Request::Uninstall)?.decode(),
    }
    status(paths)
}
