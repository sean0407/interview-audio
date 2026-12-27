//! What Windows lets this app listen to, and the microphones there are.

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

fn capability() -> windows::core::Result<AppCapability> {
    com();
    AppCapability::Create(h!("microphone"))
}

/// Whether this app may use the microphone, by Windows' settings. If they can't
/// be read, opening it tells.
pub(super) fn may() -> Access {
    capability().and_then(|c| c.CheckAccess()).map_or(Access::Granted, |status| listen::may(status.0))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing is checked: what Windows says differs from one to the other.
    #[test]
    fn what_windows_says_of_the_permission() {
        let one = || capability().and_then(|c| c.CheckAccess()).map(|s| s.0).map_err(|e| e.code().0);
        let row = move || (0..12).map(|_| one()).collect::<Vec<_>>();
        println!("one after the other: {:?}", row());
        sleep(Duration::from_millis(500));
        println!("half a second later: {:?}", row());
        let kept = capability();
        println!("the same one asked again: {:?}", (0..12).map(|_| kept.as_ref().map(|c| c.CheckAccess().map(|s| s.0).map_err(|e| e.code().0)).ok()).collect::<Vec<_>>());
        let many: Vec<_> = (0..4).map(|_| std::thread::spawn(row)).collect();
        many.into_iter().for_each(|t| println!("at once: {:?}", t.join().unwrap()));
        println!("after that: {:?}", row());
    }
}
