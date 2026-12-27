//! WASAPI, as `listen` asks for it. Sound is copied out of Windows' buffer and
//! goes nowhere but on.

use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::mpsc::SyncSender;

use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::core::{Error, GUID, HSTRING, PWSTR};

use super::access::may;
use super::listen::{Awake, Computer, Fault, HELD, Kind, Listening, Piece, Usual, Wave, fault, listen};
use crate::capture::{Caught, Devices, Missing, Wanted};
use crate::{Access, Result};

/// This computer's, for one session.
#[derive(Default)]
pub(crate) struct Windows(Arc<Awake>);

impl Devices for Windows {
    fn now(&self) -> f64 {
        self.0.now(clock())
    }

    fn listen(&self, wanted: Wanted, to: SyncSender<Caught>) -> Result<(Box<dyn Send>, Missing)> {
        listen(Arc::new(This), self.0.clone(), wanted, to)
    }
}

/// Seconds on the clock that the sound's times are on.
fn clock() -> f64 {
    let (mut ticks, mut second) = (0, 1);
    // SAFETY: plain calls, which can't fail.
    unsafe {
        let _ = QueryPerformanceCounter(&mut ticks);
        let _ = QueryPerformanceFrequency(&mut second);
    }
    ticks as f64 / second as f64
}

pub(super) fn said(e: Error) -> Fault {
    fault(e.code().0 as u32, e.message())
}

/// While it lives this thread may use COM. A thread of windows has it already,
/// in another way that does as well.
pub(super) struct Com {
    ours: bool,
    /// It stays on its thread.
    _here: PhantomData<*const ()>,
}

impl Com {
    pub fn new() -> Com {
        // SAFETY: a plain call; undone once if it did something.
        Com { ours: unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok(), _here: PhantomData }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.ours {
            // SAFETY: whatever was made on this thread is gone by now.
            unsafe { CoUninitialize() };
        }
    }
}

pub(super) fn devices() -> Result<IMMDeviceEnumerator, Fault> {
    // SAFETY: a plain call, on a thread with `Com`.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(said)
}

/// A text of Windows' own, which is let go.
pub(super) fn text(s: PWSTR) -> String {
    if s.is_null() {
        return String::new();
    }
    // SAFETY: Windows gave it to us, with an end.
    unsafe {
        let text = String::from_utf16_lossy(s.as_wide());
        CoTaskMemFree(Some(s.0 as _));
        text
    }
}

pub(super) fn usual(which: Usual) -> Result<String, Fault> {
    let (flow, role) = match which {
        Usual::Microphone => (eCapture, eCommunications),
        Usual::Calls => (eRender, eCommunications),
        Usual::Sound => (eRender, eConsole),
    };
    // SAFETY: plain calls.
    unsafe { devices()?.GetDefaultAudioEndpoint(flow, role).and_then(|d| d.GetId()) }.map_err(said).map(text)
}

struct This;

impl Computer for This {
    type Listening = Stream;
    type Thread = Com;

    fn thread(&self) -> Com {
        Com::new()
    }

    fn clock(&self) -> f64 {
        clock()
    }

    fn may(&self) -> Access {
        may()
    }

    fn usual(&self, which: Usual) -> Result<String, Fault> {
        usual(which)
    }

    fn open(&self, kind: Kind, id: &str) -> Result<Stream, Fault> {
        // SAFETY: plain calls; what GetMixFormat gives is read and let go here.
        unsafe {
            // By its ID also if it is the default: one got as the default for
            // calls would make Windows turn all other sound down.
            let device = devices()?.GetDevice(&HSTRING::from(id)).map_err(|e| if e.code() == E_INVALIDARG { Fault::Gone } else { said(e) })?;
            if device.GetState().map_err(said)? != DEVICE_STATE_ACTIVE {
                return Err(Fault::Gone);
            }
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(said)?;
            let mix = client.GetMixFormat().map_err(said)?;
            let wave = wave(mix);
            let flags = if kind == Kind::Playing { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };
            let begun = client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, (HELD * 1e7) as i64, 0, mix, None);
            CoTaskMemFree(Some(mix as _));
            begun.map_err(said)?;
            let sound: IAudioCaptureClient = client.GetService().map_err(said)?;
            client.Start().map_err(said)?;
            Ok(Stream { client, sound, wave })
        }
    }
}

/// # Safety
/// `mix` points to a whole WAVEFORMATEX, or what its `cbSize` says.
unsafe fn wave(mix: *const WAVEFORMATEX) -> Wave {
    // SAFETY: as above; it may be anywhere in memory.
    let f = unsafe { mix.read_unaligned() };
    let kind = match f.wFormatTag {
        // WAVE_FORMAT_EXTENSIBLE: the number is the first part of an ID.
        0xFFFE if f.cbSize >= 22 => {
            // SAFETY: as above.
            let id = unsafe { mix.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned() }.SubFormat;
            let rest = GUID::from_u128(0x00000000_0000_0010_8000_00aa00389b71);
            if (GUID { data1: 0, ..id }) == rest { id.data1 } else { 0 }
        }
        tag => tag.into(),
    };
    Wave { kind, bits: f.wBitsPerSample, channels: f.nChannels, rate: f.nSamplesPerSec, frame: f.nBlockAlign }
}

struct Stream {
    client: IAudioClient,
    sound: IAudioCaptureClient,
    wave: Wave,
}

impl Listening for Stream {
    fn wave(&self) -> Wave {
        self.wave
    }

    fn read(&mut self) -> Result<Option<Piece>, Fault> {
        let (mut data, mut frames, mut flags, mut at) = (std::ptr::null_mut(), 0, 0, 0);
        // SAFETY: the buffer has so many frames until it is released, and is
        // copied before.
        unsafe {
            if self.sound.GetNextPacketSize().map_err(said)? == 0 {
                return Ok(None);
            }
            self.sound.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut at)).map_err(said)?;
            let flag = |f: _AUDCLNT_BUFFERFLAGS| flags & f.0 as u32 != 0;
            let silent = data.is_null() || flag(AUDCLNT_BUFFERFLAGS_SILENT);
            let bytes = (!silent).then(|| std::slice::from_raw_parts(data, frames as usize * self.wave.frame as usize).to_vec());
            // In units of 100 ns.
            let at = (!flag(AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR)).then_some(at as f64 / 1e7);
            self.sound.ReleaseBuffer(frames).map_err(said)?;
            Ok((frames > 0).then_some(Piece { frames: frames as usize, bytes, at }))
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: a plain call.
        let _ = unsafe { self.client.Stop() };
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::sync_channel;
    use std::time::{Duration, Instant};

    use super::super::listen::{FLOAT, PCM};
    use super::*;

    #[test]
    fn windows_formats_are_read() {
        let plain = WAVEFORMATEX { wFormatTag: 1, nChannels: 2, nSamplesPerSec: 44100, nAvgBytesPerSec: 0, nBlockAlign: 4, wBitsPerSample: 16, cbSize: 0 };
        // SAFETY: they are whole.
        let read = |f: &WAVEFORMATEX| unsafe { wave(f) };
        assert_eq!(read(&plain), Wave { kind: PCM, bits: 16, channels: 2, rate: 44100, frame: 4 });
        assert_eq!(read(&WAVEFORMATEX { wFormatTag: 3, ..plain }).kind, FLOAT);
        let mut more = WAVEFORMATEXTENSIBLE { Format: WAVEFORMATEX { wFormatTag: 0xFFFE, cbSize: 22, ..plain }, ..Default::default() };
        for (id, kind) in [(0x00000003_0000_0010_8000_00aa00389b71, FLOAT), (0x00000001_0000_0010_8000_00aa00389b71, PCM), (0x00000003_0000_0010_8000_000000000000, 0)] {
            more.SubFormat = GUID::from_u128(id);
            // SAFETY: it is whole.
            assert_eq!(unsafe { wave((&raw const more).cast()) }.kind, kind, "{id:x}");
        }
    }

    #[test]
    fn the_clock_goes_on() {
        let (t, before) = (Instant::now(), clock());
        std::thread::sleep(Duration::from_millis(50));
        let passed = clock() - before;
        assert!((0.049..=t.elapsed().as_secs_f64() + 0.001).contains(&passed), "{passed}");
    }

    /// For a computer in the cloud. Where there is a device nothing is opened.
    #[test]
    fn this_computer_without_devices_says_so() {
        let _com = Com::new();
        let there: Vec<_> = [Usual::Microphone, Usual::Calls, Usual::Sound].map(usual).into_iter().collect();
        println!("devices here: {:?}; the microphone is {:?}", there.iter().map(|d| d.as_ref().map(|_| "one")).collect::<Vec<_>>(), may());
        if there.iter().any(|d| d.is_ok()) {
            println!("SKIPPED without devices: there are some");
            return;
        }
        let (to, _from) = sync_channel(10);
        let t = Instant::now();
        let e = Windows::default().listen(Wanted { system: Some(0), mic: Some((1, None)) }, to).err().expect("there is nothing");
        println!("it says: {e}");
        assert!(e.to_string().starts_with("nothing to listen to: ") && t.elapsed() < Duration::from_secs(5), "{e}");
        // An ID that means nothing here.
        for id in ["{0.0.1.00000000}.{00000000-0000-0000-0000-000000000000}", "from a Mac", ""] {
            assert!(This.open(Kind::Microphone, id).is_err(), "{id}");
        }
    }

    /// By hand, on a real computer: it opens the microphone for 3 seconds. The
    /// rest is in docs/windows-capture.md.
    #[test]
    #[ignore = "opens the real microphone: cargo test --lib real_devices -- --ignored --nocapture"]
    fn real_devices_are_heard_and_let_go() {
        let (to, from) = sync_channel(1000);
        let this = Windows::default();
        let (capture, missing) = this.listen(Wanted { system: Some(0), mic: Some((1, None)) }, to).unwrap();
        assert_eq!(missing, vec![]);
        std::thread::sleep(Duration::from_secs(3));
        let (now, t) = (this.now(), Instant::now());
        drop(capture);
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        let mic: Vec<_> = from.try_iter().filter_map(|c| if let Caught::Sound(1, p) = c { Some(p) } else { None }).collect();
        let secs: f64 = mic.iter().map(|p| p.samples.len() as f64 / p.rate).sum();
        let late = now - mic.last().expect("sound").at;
        println!("{secs:.2} seconds at {}, the last from {late:.3} seconds ago", mic[0].rate);
        assert!(secs > 2.0 && late < 0.5);
    }
}
