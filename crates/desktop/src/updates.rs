use labelize_printer_core::AppPaths;
use labelize_printer_updater::{
    self as updater,
    handoff::{self, Ticket},
    InstallSource, Offer, Target, Verified,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

pub enum UpdateEvent {
    Detected(InstallSource, Result<Target, String>, bool),
    Checked(Result<Option<Offer>, String>, bool),
    Progress(u64, u64),
    Downloaded(Result<Verified, String>),
    Prepared(Result<Ticket, String>),
    Recovery(Result<String, String>),
    Pending(String),
    EngineReady(Result<labelize_printer_core::engine::Status, String>),
    EngineChecked(
        Result<
            (
                labelize_printer_core::engine::Status,
                Option<updater::engine::Offer>,
            ),
            String,
        >,
    ),
    EngineProgress(u64, u64),
    EngineStaged {
        generation: u64,
        result: Result<String, String>,
    },
    EngineActivated(Result<labelize_printer_core::engine::Status, String>),
}
#[derive(PartialEq)]
pub enum Phase {
    Idle,
    Checking,
    Downloading,
    Preparing,
}
pub struct Updates {
    pub engine_status: Option<labelize_printer_core::engine::Status>,
    pub engine_offer: Option<updater::engine::Offer>,
    pub engine_phase: Phase,
    pub engine_error: Option<String>,
    pub engine_message: Option<crate::i18n::Message>,
    pub engine_checked: bool,
    pub engine_progress: (u64, u64),
    pub engine_cancel: Arc<AtomicBool>,
    pub paths: AppPaths,
    pub events: async_channel::Sender<UpdateEvent>,
    pub source: InstallSource,
    pub target: Option<Target>,
    pub manual_install: bool,
    pub phase: Phase,
    pub offer: Option<Offer>,
    pub verified: Option<Verified>,
    pub progress: (u64, u64),
    pub error: Option<String>,
    pub recovery: Option<String>,
    pub message: Option<crate::i18n::Message>,
    pub checked: bool,
    pub cancel: Arc<AtomicBool>,
    pub ticket: Option<Ticket>,
}
impl Updates {
    pub fn new(paths: AppPaths) -> (Self, async_channel::Receiver<UpdateEvent>) {
        let (tx, rx) = async_channel::unbounded();
        let send = tx.clone();
        let root = paths.clone();
        std::thread::spawn(move || {
            if let Err(error) = updater::engine::cleanup(&root) {
                log::warn!("Engine cache: {error:#}");
            }
            let _ = send.send_blocking(UpdateEvent::EngineReady(
                labelize_printer_core::engine::status(&root).map_err(|e| format!("{e:#}")),
            ));
            if let Err(error) = updater::cleanup_cache(&root) {
                log::warn!("Update cache: {error:#}");
            }
            if labelize_printer_core::maintenance::pending(&root).exists() {
                match handoff::recover(&root, false) {
                    Ok(message) => {
                        let _ = send.send_blocking(UpdateEvent::Recovery(Ok(message)));
                    }
                    Err(error) => {
                        let _ = send.send_blocking(UpdateEvent::Pending(format!("{error:#}")));
                    }
                }
            }
            let _ = send.send_blocking(UpdateEvent::Detected(
                updater::platform::source(),
                updater::platform::target().map_err(|e| format!("{e:#}")),
                !updater::platform::deb_handler(),
            ));
        });
        (
            Self {
                engine_status: None,
                engine_offer: None,
                engine_phase: Phase::Idle,
                engine_error: None,
                engine_message: None,
                engine_checked: false,
                engine_progress: (0, 0),
                engine_cancel: Arc::new(AtomicBool::new(false)),
                paths,
                events: tx,
                source: InstallSource::Unknown,
                target: None,
                manual_install: false,
                phase: Phase::Idle,
                offer: None,
                verified: None,
                progress: (0, 0),
                error: None,
                recovery: None,
                message: None,
                checked: false,
                cancel: Arc::new(AtomicBool::new(false)),
                ticket: None,
            },
            rx,
        )
    }
    pub fn check(&mut self, manual: bool) {
        if self.phase != Phase::Idle {
            return;
        }
        let Some(target) = self.target.clone() else {
            return;
        };
        self.phase = Phase::Checking;
        self.error = None;
        let tx = self.events.clone();
        std::thread::spawn(move || {
            let result =
                updater::check(env!("CARGO_PKG_VERSION"), target).map_err(|e| format!("{e:#}"));
            let _ = tx.send_blocking(UpdateEvent::Checked(result, manual));
        });
    }
    pub fn check_engine(&mut self) {
        if self.engine_phase != Phase::Idle {
            return;
        }
        self.engine_phase = Phase::Checking;
        self.engine_error = None;
        self.engine_message = None;
        let tx = self.events.clone();
        let paths = self.paths.clone();
        std::thread::spawn(move || {
            let result = (|| -> anyhow::Result<_> {
                let status = labelize_printer_core::engine::status(&paths)?;
                let offer = updater::engine::check(&status.identity)?;
                Ok((status, offer))
            })()
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send_blocking(UpdateEvent::EngineChecked(result));
        });
    }
    pub fn install_engine(&mut self) {
        if self.engine_phase != Phase::Idle {
            return;
        }
        let (Some(offer), Some(status)) = (self.engine_offer.clone(), &self.engine_status) else {
            return;
        };
        let generation = status.generation;
        self.engine_phase = Phase::Downloading;
        self.engine_error = None;
        self.engine_message = None;
        self.engine_progress = (0, offer.archive.size);
        self.engine_cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.engine_cancel.clone();
        let tx = self.events.clone();
        let paths = self.paths.clone();
        std::thread::spawn(move || {
            let mut last = std::time::Instant::now();
            let result = updater::engine::install(&paths, &offer, &cancel, |done, total| {
                if last.elapsed().as_millis() >= 100 || done == total {
                    let _ = tx.send_blocking(UpdateEvent::EngineProgress(done, total));
                    last = std::time::Instant::now();
                }
            })
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send_blocking(UpdateEvent::EngineStaged { generation, result });
        });
    }
    pub fn activate_engine(&mut self, package_id: String, generation: u64) {
        self.change_engine(labelize_printer_core::Request::ActivateEngine {
            package_id,
            expected_generation: Some(generation),
        });
    }
    pub fn rollback_engine(&mut self) {
        self.change_engine(labelize_printer_core::Request::RollbackEngine);
    }
    pub fn restore_bundled_engine(&mut self) {
        self.change_engine(labelize_printer_core::Request::RestoreBundledEngine);
    }
    fn change_engine(&mut self, request: labelize_printer_core::Request) {
        self.engine_phase = Phase::Preparing;
        self.engine_error = None;
        self.engine_message = None;
        let tx = self.events.clone();
        let paths = self.paths.clone();
        std::thread::spawn(move || {
            let result = (|| -> anyhow::Result<_> {
                labelize_printer_core::platform::ensure_daemon(&paths)?;
                labelize_printer_core::ipc::request(&paths, request)?.decode()
            })()
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send_blocking(UpdateEvent::EngineActivated(result));
        });
    }
    pub fn download(&mut self) {
        if self.phase != Phase::Idle || self.source != InstallSource::Package {
            return;
        }
        let Some(offer) = self.offer.clone() else {
            return;
        };
        self.phase = Phase::Downloading;
        self.error = None;
        self.verified = None;
        self.progress = (0, offer.installer.size);
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        let tx = self.events.clone();
        let paths = self.paths.clone();
        std::thread::spawn(move || {
            let mut last = std::time::Instant::now();
            let result = updater::download(&paths, offer, &cancel, |n, total| {
                if last.elapsed().as_millis() >= 100 || n == total {
                    let _ = tx.send_blocking(UpdateEvent::Progress(n, total));
                    last = std::time::Instant::now();
                }
            })
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send_blocking(UpdateEvent::Downloaded(result));
        });
    }
    pub fn recover(&mut self, acknowledge: bool) {
        if self.phase != Phase::Idle {
            return;
        }
        self.phase = Phase::Preparing;
        let paths = self.paths.clone();
        let tx = self.events.clone();
        std::thread::spawn(move || {
            let result = handoff::recover(&paths, acknowledge).map_err(|e| format!("{e:#}"));
            let _ = tx.send_blocking(UpdateEvent::Recovery(result));
        });
    }
}
impl Drop for Updates {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.engine_cancel.store(true, Ordering::Release);
    }
}
