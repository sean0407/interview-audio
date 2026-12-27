//! What macOS lets this app listen to, and the microphones there are.
//!
//! From OpenIV (MIT OR Apache-2.0), which derives from rec-rs.

use std::sync::mpsc::channel;
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2_av_foundation::*;
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use objc2_foundation::NSArray;

use crate::{Access, Device, Microphone};

/// How long the person may take to answer.
const ANSWER: Duration = Duration::from_secs(60);

pub(crate) fn access(device: Device) -> Access {
    match device {
        // Not asked yet looks the same as denied.
        Device::SystemSound if CGPreflightScreenCaptureAccess() => Access::Granted,
        Device::SystemSound => Access::Denied,
        Device::Microphone => {
            // SAFETY: a plain call; it asks nobody.
            match unsafe { AVMediaTypeAudio.map(|audio| AVCaptureDevice::authorizationStatusForMediaType(audio)) } {
                Some(AVAuthorizationStatus::Authorized) => Access::Granted,
                Some(AVAuthorizationStatus::NotDetermined) => Access::NotAsked,
                _ => Access::Denied,
            }
        }
    }
}

pub(crate) fn ask(device: Device) -> Access {
    match (device, access(device)) {
        (Device::Microphone, Access::NotAsked) => {
            let (to, answer) = channel();
            let block = RcBlock::new(move |_: Bool| {
                let _ = to.send(());
            });
            // SAFETY: a plain call; the block is copied.
            if let Some(audio) = unsafe { AVMediaTypeAudio } {
                unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &block) };
                let _ = answer.recv_timeout(ANSWER);
            }
        }
        // It returns at once. macOS doesn't tell what the person does then.
        (Device::SystemSound, Access::Denied) => drop(CGRequestScreenCaptureAccess()),
        _ => {}
    }
    access(device)
}

/// The Mac's own choice.
pub(super) fn default_microphone() -> Option<Retained<AVCaptureDevice>> {
    // SAFETY: a plain call.
    unsafe { AVCaptureDevice::defaultDeviceWithMediaType(AVMediaTypeAudio?) }
}

pub(crate) fn microphones() -> Vec<Microphone> {
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: plain calls; looking for them opens none.
        unsafe {
            let Some(audio) = AVMediaTypeAudio else { return vec![] };
            let default = default_microphone().map(|d| d.uniqueID());
            let types = NSArray::from_slice(&[AVCaptureDeviceTypeMicrophone]);
            let found = AVCaptureDeviceDiscoverySession::discoverySessionWithDeviceTypes_mediaType_position(&types, Some(audio), AVCaptureDevicePosition::Unspecified);
            let mic = |d: Retained<AVCaptureDevice>| Microphone { is_default: default.as_ref().is_some_and(|i| *i == d.uniqueID()), id: d.uniqueID().to_string(), name: d.localizedName().to_string() };
            found.devices().iter().map(mic).collect()
        }
    })
}
