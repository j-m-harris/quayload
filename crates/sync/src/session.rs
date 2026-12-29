//! Compare first, then apply exactly what was compared.

use crate::execute::{Event, execute, proceed};
use crate::plan::{Options, PhoneEntry, Plan, plan};
use crate::progress::Stage;
use crate::scan;
use crate::state::State;
use anyhow::{Context, Result, bail};
use mtp_rs::ObjectHandle;
use mtp_rs::mtp::{MtpDevice, Storage};
use std::ops::ControlFlow;
use std::path::PathBuf;

/// Where to find the phone.
#[derive(Debug, Clone)]
pub enum Source {
    /// The first phone on USB.
    Usb,
    /// A folder that stands in for a phone's storage.
    #[cfg(feature = "virtual-device")]
    Virtual(PathBuf),
}

/// Transfers with a simulated phone are nearly instant. For demonstrations, `QUAYLOAD_SIMULATED_SPEED` limits them to
/// that many bytes a second.
#[cfg(feature = "virtual-device")]
pub(crate) fn simulate_cable(bytes: usize) {
    let speed = std::env::var("QUAYLOAD_SIMULATED_SPEED").ok();
    if let Some(speed) = speed.and_then(|v| v.parse::<f64>().ok().filter(|v| *v > 0.)) {
        std::thread::sleep(std::time::Duration::from_secs_f64(bytes as f64 / speed));
    }
}

/// Why the phone can't be used. Connecting it properly fixes all of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotReady {
    Missing,
    Locked,
    Lost,
}

impl std::error::Error for NotReady {}

impl std::fmt::Display for NotReady {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Self::Missing => "no phone found: connect it, unlock it and set USB to File transfer",
            Self::Locked => "the phone shows no storage: unlock it and set USB to File transfer",
            Self::Lost => "the phone was disconnected",
        })
    }
}

impl NotReady {
    /// Whether an operation failed for one of these reasons.
    pub fn from_error(source: &Source, error: &anyhow::Error) -> Option<Self> {
        if let Some(known) = error.downcast_ref::<Self>() {
            return Some(*known);
        }
        let phone_error = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<mtp_rs::Error>())?;
        // USB can also report a pulled cable as some other fault, so look whether the phone is still there.
        (phone_error.is_disconnected() || !source.is_present()).then_some(Self::Lost)
    }
}

impl Source {
    /// Whether a phone is connected. It may still be locked.
    pub fn is_present(&self) -> bool {
        match self {
            Source::Usb => MtpDevice::list_devices().is_ok_and(|devices| !devices.is_empty()),
            #[cfg(feature = "virtual-device")]
            Source::Virtual(folder) => folder.is_dir(),
        }
    }

    /// Whether the phone can be used now.
    pub async fn is_ready(&self) -> bool {
        self.is_present() && connect(self).await.is_ok()
    }
}

#[derive(Debug, Clone)]
pub struct Request {
    pub source: Source,
    pub local: PathBuf,
    pub phone_folder: String,
    pub options: Options,
}

/// What a sync would do. Making one changes nothing.
#[derive(Debug)]
pub struct Comparison {
    pub request: Request,
    pub plan: Plan,
    pub device: String,
    pub local_files: usize,
    pub phone_files: usize,
    /// Local paths left out because they are hidden.
    pub hidden: Vec<String>,
    pub free_space: u64,
}

impl Comparison {
    pub fn fits(&self) -> bool {
        self.plan.space_needed() <= self.free_space
    }
}

struct Scanned {
    storage: Storage,
    root: ObjectHandle,
    phone: Vec<PhoneEntry>,
    state: State,
    state_path: PathBuf,
    comparison: Comparison,
}

/// Returning `Break` from `on_event` stops it.
pub async fn compare(
    request: Request,
    mut on_event: impl FnMut(Event) -> ControlFlow<()> + Send,
) -> Result<Comparison> {
    Ok(scan_both(request, &mut on_event).await?.comparison)
}

/// Carry out an approved comparison.
///
/// Both sides are scanned again first. If that gives different actions, nothing is changed and this fails.
pub async fn apply(
    approved: &Comparison,
    mut on_event: impl FnMut(Event) -> ControlFlow<()> + Send,
) -> Result<()> {
    let mut now = scan_both(approved.request.clone(), &mut on_event).await?;
    if !now.comparison.plan.same_actions(&approved.plan) {
        bail!(
            "the files have changed since they were compared. Nothing was changed: compare again"
        );
    }
    if !now.comparison.fits() {
        bail!("not enough free space on the phone. Nothing was changed");
    }
    let Request {
        local,
        phone_folder,
        ..
    } = &now.comparison.request;
    let known = now.state.known(local, phone_folder);
    let plan = &now.comparison.plan;
    let outcome = execute(
        &now.storage,
        now.root,
        &now.phone,
        local,
        plan,
        known,
        on_event,
    )
    .await;
    // Save even after a failure: it records the files that did finish.
    now.state.save(&now.state_path)?;
    outcome
}

async fn scan_both(
    mut request: Request,
    on_event: &mut (impl FnMut(Event) -> ControlFlow<()> + Send),
) -> Result<Scanned> {
    let shown = request.local.display().to_string();
    request.local = request
        .local
        .canonicalize()
        .with_context(|| shown.clone())?;
    let (here, hidden) = scan::local(&request.local, &mut *on_event)?;
    // An unmounted disk looks like an empty folder, and would make every phone file an extra.
    if here.is_empty() {
        bail!("{shown} has no files to sync");
    }

    proceed(on_event(Event::Started {
        stage: Stage::Connect,
        path: "",
    }))?;
    let (device, storage) = connect(&request.source).await?;
    if !device.capabilities().can_move || !device.supports_rename() {
        bail!("this phone doesn't support moving and renaming files");
    }
    if request.phone_folder.trim_matches('/').is_empty() {
        bail!("choose a folder on the phone, such as Music");
    }
    let root = scan::find_folder(&storage, &request.phone_folder)
        .await?
        .with_context(|| format!("{} isn't a folder on the phone", request.phone_folder))?;
    let phone = scan::phone(&storage, root, &mut *on_event).await?;

    let info = device.device_info();
    let state_path = match &request.source {
        Source::Usb => State::path(&info.serial_number)?,
        #[cfg(feature = "virtual-device")]
        Source::Virtual(folder) => folder.with_extension("state.json"),
    };
    let mut state = State::load(&state_path)?;
    let known = state.known(&request.local, &request.phone_folder);
    let comparison = Comparison {
        plan: plan(&here, &phone, known, &request.options),
        device: format!("{} {}", info.manufacturer, info.model),
        local_files: here.len(),
        phone_files: phone.iter().filter(|e| !e.is_dir).count(),
        hidden,
        free_space: storage.info().free_space,
        request,
    };
    Ok(Scanned {
        storage,
        root,
        phone,
        state,
        state_path,
        comparison,
    })
}

pub(crate) async fn connect(source: &Source) -> Result<(MtpDevice, Storage)> {
    let device = open(source).await?;
    let storages = device.storages().await?;
    let storage = storages.into_iter().next().ok_or(NotReady::Locked)?;
    Ok((device, storage))
}

async fn open(source: &Source) -> Result<MtpDevice> {
    match source {
        Source::Usb => match MtpDevice::open_first().await {
            Err(mtp_rs::Error::NoDevice) => Err(NotReady::Missing.into()),
            opened => opened.context("connecting to the phone"),
        },
        #[cfg(feature = "virtual-device")]
        Source::Virtual(folder) if !folder.is_dir() => Err(NotReady::Missing.into()),
        #[cfg(feature = "virtual-device")]
        Source::Virtual(folder) => {
            use mtp_rs::virtual_device::{VirtualDeviceConfig, VirtualStorageConfig};
            let device = MtpDevice::builder().open_virtual(VirtualDeviceConfig {
                model: "Simulated phone".into(),
                serial: folder.display().to_string(),
                storages: vec![VirtualStorageConfig {
                    description: "Simulated phone".into(),
                    capacity: 128_000_000_000,
                    backing_dir: folder.clone(),
                    read_only: false,
                }],
                event_poll_interval: std::time::Duration::ZERO,
                watch_backing_dirs: false,
                // Close to a recent Pixel, so progress can be seen.
                long_operation_answer_delay: std::time::Duration::from_millis(60),
                ..Default::default()
            });
            Ok(device.await?)
        }
    }
}
