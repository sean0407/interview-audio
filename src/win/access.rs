//! What Windows lets this app listen to, and the microphones there are.

use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant};

use windows::Security::Authorization::AppCapabilityAccess::AppCapability;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{DEVICE_STATE_ACTIVE, IMMDevice, eCapture};
use windows::Win32::System::Com::STGM_READ;
use windows::core::h;

use super::listen::{self, Fault, Usual};
use super::wasapi::{com, devices, said, text, usual};
use crate::{Access, Device, Microphone};

/// How long the person may take to answer.
const ANSWER: Duration = Duration::from_secs(60);

/// AppCapabilityAccessStatus::Allowed
const ALLOWED: i32 = 4;

fn capability() -> windows::core::Result<AppCapability> {
    com();
    AppCapability::Create(h!("microphone"))
}

/// Whether this app may use the microphone, by Windows' settings. If they can't
/// be read, opening it tells.
pub(super) fn may() -> Access {
    // One at a time: asked by several at once Windows gives wrong answers.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(capability) = capability() else { return Access::Granted };
    listen::sure(|| capability.CheckAccess().map_or(ALLOWED, |status| status.0), || sleep(Duration::from_millis(10)))
}

pub(crate) fn access(device: Device) -> Access {
    match device {
        // Windows has no permission for it.
        Device::SystemSound => Access::Granted,
        Device::Microphone => may(),
    }
}

pub(crate) fn ask(device: Device) -> Access {
    if device == Device::Microphone && access(device) == Access::NotAsked {
        if let Ok(asking) = capability().and_then(|c| c.RequestAccessAsync()) {
            let t = Instant::now();
            // 0: it still asks.
            while asking.Status().is_ok_and(|s| s.0 == 0) && t.elapsed() < ANSWER {
                sleep(Duration::from_millis(50));
            }
        }
    }
    access(device)
}

pub(crate) fn microphones() -> Vec<Microphone> {
    list().unwrap_or_default()
}

fn list() -> Result<Vec<Microphone>, Fault> {
    let own = usual(Usual::Microphone).ok();
    // SAFETY: plain calls; looking for them opens none.
    unsafe {
        let found = devices()?.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE).map_err(said)?;
        let one = |i| {
            let device = found.Item(i).ok()?;
            let id = text(device.GetId().ok()?);
            let name = name(&device).filter(|n| !n.is_empty()).unwrap_or_else(|| id.clone());
            Some(Microphone { is_default: own.as_ref() == Some(&id), id, name })
        };
        // One that is unplugged meanwhile is left out.
        Ok((0..found.GetCount().map_err(said)?).filter_map(one).collect())
    }
}

fn name(device: &IMMDevice) -> Option<String> {
    // SAFETY: plain calls; the value lets go of its text itself.
    unsafe { Some(device.OpenPropertyStore(STGM_READ).ok()?.GetValue(&PKEY_Device_FriendlyName).ok()?.to_string()) }
}
