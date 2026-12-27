//! What the Mac plays, with ScreenCaptureKit, and its microphones, with
//! AVFoundation: a microphone alone needs no permission to record the screen,
//! and goes on if there is none.
//!
//! From OpenIV (MIT OR Apache-2.0), which derives from rec-rs.

use std::panic::AssertUnwindSafe;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, channel};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_av_foundation::*;
use objc2_core_audio_types::*;
use objc2_core_foundation::CFRetained;
use objc2_core_media::*;
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol, NSString};
use objc2_screen_capture_kit::*;

use super::access::{access, default_microphone};
use crate::capture::{Caught, Devices, Layout, Missing, Packet, RATE, Wanted, decode};
use crate::{Access, Device, Result, Why};

/// How often it is looked whether all is still there.
const LOOK: Duration = Duration::from_millis(500);
/// And whether it is to end.
const TICK: Duration = Duration::from_millis(20);
/// What macOS takes at most to begin.
const BEGIN: Duration = Duration::from_secs(8);
/// A device that went away may come back, or another in its place, within this.
const BACK: Duration = Duration::from_secs(3);
/// So many times within `CALM` it is begun anew, not more.
const AGAIN: usize = 5;
const CALM: Duration = Duration::from_secs(30);
/// Dropping a capture takes at most 2 seconds, however long macOS takes.
const END: Duration = Duration::from_millis(1700);

/// This Mac's.
pub(crate) struct Mac;

impl Devices for Mac {
    fn now(&self) -> f64 {
        // SAFETY: plain calls.
        unsafe { CMClock::host_time_clock().time().seconds() }
    }

    fn listen(&self, wanted: Wanted, to: SyncSender<Caught>) -> Result<(Box<dyn Send>, Missing)> {
        let ending = Arc::new(AtomicBool::new(false));
        let (tell, told) = channel();
        let (working, done) = channel();
        let all = wanted.system.iter().count() + wanted.mic.iter().count();
        let stop = ending.clone();
        // All of macOS's objects stay on one thread.
        std::thread::Builder::new()
            .name("devices".into())
            .spawn(move || {
                autoreleasepool(|_| keep(wanted, to, &stop, |missing| drop(tell.send(missing))));
                drop(working);
            })
            .context("starting a thread")?;
        let capture = Capture { ending, done };
        let missing: Missing = told.recv().context("listening to this Mac")?;
        if missing.len() == all {
            bail!("nothing to listen to: {}", missing.iter().map(|m| format!("{:?}", m.1)).collect::<Vec<_>>().join(", "));
        }
        Ok((Box::new(capture), missing))
    }
}

/// Dropping it ends the capture, with the mark macOS shows for it.
struct Capture {
    ending: Arc<AtomicBool>,
    done: Receiver<()>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.ending.store(true, SeqCst);
        let _ = self.done.recv_timeout(END);
    }
}

fn failed(why: impl std::fmt::Display) -> Why {
    Why::Failed(why.to_string())
}

/// macOS raises an exception where others return an error.
fn guarded<T>(f: impl FnOnce() -> Result<T, Why>) -> Result<T, Why> {
    objc2::exception::catch(AssertUnwindSafe(f)).unwrap_or_else(|e| Err(failed(e.map_or("macOS raised an exception".into(), |e| e.to_string()))))
}

/// Where a side's sound goes, from whatever thread macOS has it on.
#[derive(Clone)]
struct To {
    side: usize,
    to: SyncSender<Caught>,
    /// Why nothing more comes, if something said so.
    over: Arc<Mutex<Option<Over>>>,
}

#[derive(Clone)]
enum Over {
    /// It may work again.
    Broke(Why),
    ForGood(Why),
}

impl To {
    fn new(side: usize, to: &SyncSender<Caught>) -> To {
        To { side, to: to.clone(), over: Arc::default() }
    }

    fn ends(&self, over: Over) {
        self.over.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(over);
    }

    fn over(&self) -> Option<Over> {
        self.over.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// `clock`: the one its time is on, if it isn't the host's.
    fn sound(&self, buffer: &CMSampleBuffer, clock: Option<&CMClock>) {
        match read(buffer, clock) {
            // Never wait on macOS's queue; what doesn't fit is silence.
            Ok(Some(packet)) => drop(self.to.try_send(Caught::Sound(self.side, packet))),
            Ok(None) => {}
            Err(why) => self.ends(Over::ForGood(why)),
        }
    }
}

/// None for one without sound in it.
fn read(buffer: &CMSampleBuffer, clock: Option<&CMClock>) -> Result<Option<Packet>, Why> {
    // SAFETY: the buffer is macOS's own and valid; the list has the size it
    // asked for and lives, with the block it points into, until it is decoded.
    unsafe {
        let frames = buffer.num_samples();
        if !buffer.is_valid() || frames <= 0 {
            return Ok(None);
        }
        let Some(format) = buffer.format_description() else { return Ok(None) };
        let Some(asbd) = CMAudioFormatDescriptionGetStreamBasicDescription(&format).as_ref() else { return Ok(None) };
        let flag = |f| asbd.mFormatFlags & f != 0;
        let (channels, planar) = (asbd.mChannelsPerFrame as usize, flag(kAudioFormatFlagIsNonInterleaved));
        let room = 8 * asbd.mBytesPerFrame / if planar { 1 } else { channels.max(1) as u32 };
        // 24 bits at the top of 32 are 32 bits.
        let bits = if flag(kAudioFormatFlagIsAlignedHigh) { room } else { asbd.mBitsPerChannel };
        let layout = Layout { float: flag(kAudioFormatFlagIsFloat), bits, channels, planar };
        let unreadable = || failed(format!("the sound comes in a format that can't be read: {layout:?}"));
        if asbd.mFormatID != kAudioFormatLinearPCM || flag(kAudioFormatFlagIsBigEndian) || room != bits {
            return Err(unreadable());
        }
        let mut needed = 0;
        buffer.audio_buffer_list_with_retained_block_buffer(&mut needed, std::ptr::null_mut(), 0, None, None, 0, std::ptr::null_mut());
        if needed == 0 {
            return Ok(None);
        }
        let mut storage = vec![0u64; needed.div_ceil(8)];
        let list = storage.as_mut_ptr() as *mut AudioBufferList;
        let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
        // kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment
        let status = buffer.audio_buffer_list_with_retained_block_buffer(std::ptr::null_mut(), list, needed, None, None, 1, &mut block);
        let _block = NonNull::new(block).map(|b| CFRetained::from_raw(b));
        if status != 0 {
            return Ok(None);
        }
        let buffers: Vec<&[u8]> = std::slice::from_raw_parts((*list).mBuffers.as_ptr(), (*list).mNumberBuffers as usize)
            .iter()
            .map(|b| if b.mData.is_null() { &[][..] } else { std::slice::from_raw_parts(b.mData as *const u8, b.mDataByteSize as usize) })
            .collect();
        let samples = decode(layout, &buffers, frames as usize).ok_or_else(unreadable)?;
        let mut at = buffer.presentation_time_stamp();
        if let Some(clock) = clock {
            at = CMSyncConvertTime(at, clock, &CMClock::host_time_clock());
        }
        Ok(Some(Packet { at: at.seconds(), rate: asbd.mSampleRate, samples }))
    }
}

// ---- what the Mac plays ----

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "InterviewAudioSystem"]
    #[ivars = To]
    struct SystemOutput;

    unsafe impl NSObjectProtocol for SystemOutput {}

    unsafe impl SCStreamOutput for SystemOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        unsafe fn did_output(&self, _stream: &SCStream, buffer: &CMSampleBuffer, kind: SCStreamOutputType) {
            // The picture (2 x 2 pixels) is thrown away.
            if kind == SCStreamOutputType::Audio {
                self.ivars().sound(buffer, None);
            }
        }
    }

    unsafe impl SCStreamDelegate for SystemOutput {
        #[unsafe(method(stream:didStopWithError:))]
        unsafe fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            self.ivars().ends(over(error));
        }
    }
);

fn over(error: &NSError) -> Over {
    match SCStreamErrorCode(error.code()) {
        SCStreamErrorCode::UserDeclined => Over::ForGood(Why::NoPermission),
        // In macOS's own menu.
        SCStreamErrorCode::UserStopped => Over::ForGood(failed(error.localizedDescription())),
        _ => Over::Broke(failed(error.localizedDescription())),
    }
}

/// Whether macOS did it; None if it hasn't said so when `until` says to give up.
fn answer<T>(from: &Receiver<T>, until: impl Fn() -> bool) -> Option<T> {
    loop {
        match from.recv_timeout(TICK) {
            Ok(v) => return Some(v),
            Err(RecvTimeoutError::Timeout) if !until() => {}
            Err(_) => return None,
        }
    }
}

struct System {
    stream: Retained<SCStream>,
    output: Retained<SystemOutput>,
    _queue: DispatchRetained<DispatchQueue>,
}

impl System {
    fn begin(side: usize, to: &SyncSender<Caught>, ending: &AtomicBool) -> Result<System, Why> {
        // Asking for the displays would make macOS ask the person.
        if access(Device::SystemSound) != Access::Granted {
            return Err(Why::NoPermission);
        }
        let t = Instant::now();
        let enough = || ending.load(SeqCst) || t.elapsed() >= BEGIN;
        let slow = || failed("macOS doesn't answer");
        guarded(|| {
            let (tell, told) = channel();
            let block = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
                // SAFETY: macOS hands over one of them, or null.
                let content = unsafe { Retained::retain(content) };
                let _ = tell.send(content.ok_or_else(|| unsafe { error.as_ref() }.map_or_else(|| failed("no displays"), |e| why(over(e)))));
            });
            // SAFETY: plain ScreenCaptureKit calls; `output` and the queue live
            // as long as the stream.
            unsafe {
                SCShareableContent::getShareableContentWithCompletionHandler(&block);
                let content = answer(&told, enough).ok_or_else(slow)??;
                // There is no capture without a display.
                let display = content.displays().firstObject().ok_or(Why::NoDevice)?;
                let filter = SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), &display, &NSArray::new());
                let conf = SCStreamConfiguration::new();
                // Nor without a picture: as little as possible.
                conf.setWidth(2);
                conf.setHeight(2);
                conf.setMinimumFrameInterval(CMTime::new(1, 1));
                conf.setShowsCursor(false);
                conf.setCapturesAudio(true);
                conf.setSampleRate(RATE as isize);
                conf.setChannelCount(2);
                conf.setExcludesCurrentProcessAudio(true);
                let output = SystemOutput::alloc().set_ivars(To::new(side, to));
                let output: Retained<SystemOutput> = msg_send![super(output), init];
                let stream = SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), &filter, &conf, Some(ProtocolObject::from_ref(&*output)));
                let queue = DispatchQueue::new("interview-audio.system", None);
                for kind in [SCStreamOutputType::Screen, SCStreamOutputType::Audio] {
                    stream
                        .addStreamOutput_type_sampleHandlerQueue_error(ProtocolObject::from_ref(&*output), kind, Some(&queue))
                        .map_err(|e| failed(e.localizedDescription()))?;
                }
                let system = System { stream, output, _queue: queue };
                let (block, begun) = done();
                system.stream.startCaptureWithCompletionHandler(Some(&block));
                match answer(&begun, enough) {
                    Some(None) => Ok(system),
                    Some(Some(over)) => Err(why(over)),
                    None => {
                        // It may begin after all.
                        let _ = system.end();
                        Err(slow())
                    }
                }
            }
        })
    }

    /// Asks it to end. It has once there is an answer.
    fn end(&self) -> Receiver<Option<Over>> {
        let (block, ended) = done();
        // SAFETY: a plain call; the block is copied.
        let _ = guarded(|| {
            unsafe { self.stream.stopCaptureWithCompletionHandler(Some(&block)) };
            Ok(())
        });
        ended
    }
}

fn why(over: Over) -> Why {
    match over {
        Over::Broke(why) | Over::ForGood(why) => why,
    }
}

/// For macOS to call, and what it then says went wrong.
#[allow(clippy::type_complexity)]
fn done() -> (RcBlock<dyn Fn(*mut NSError)>, Receiver<Option<Over>>) {
    let (tell, told) = channel();
    // SAFETY: an error of macOS's own, or null.
    (RcBlock::new(move |error: *mut NSError| drop(tell.send(unsafe { error.as_ref() }.map(over)))), told)
}

// ---- the microphone ----

struct MicIvars {
    to: To,
    /// Its clock is the one of the times.
    session: Retained<AVCaptureSession>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "InterviewAudioMicrophone"]
    #[ivars = MicIvars]
    struct MicOutput;

    unsafe impl NSObjectProtocol for MicOutput {}

    unsafe impl AVCaptureAudioDataOutputSampleBufferDelegate for MicOutput {
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        unsafe fn did_output(&self, _output: &AVCaptureOutput, buffer: &CMSampleBuffer, _connection: &AVCaptureConnection) {
            let clock = unsafe { self.ivars().session.synchronizationClock() };
            self.ivars().to.sound(buffer, clock.as_deref());
        }
    }
);

struct Mic {
    device: Retained<AVCaptureDevice>,
    session: Retained<AVCaptureSession>,
    data: Retained<AVCaptureAudioDataOutput>,
    output: Retained<MicOutput>,
    _queue: DispatchRetained<DispatchQueue>,
}

impl Mic {
    fn begin(side: usize, id: Option<&str>, to: &SyncSender<Caught>) -> Result<Mic, Why> {
        // Opening it would make macOS ask the person.
        if access(Device::Microphone) != Access::Granted {
            return Err(Why::NoPermission);
        }
        guarded(|| {
            // SAFETY: plain AVFoundation calls; the session doesn't keep the
            // delegate, `Mic` does.
            unsafe {
                let device = match id {
                    Some(id) => AVCaptureDevice::deviceWithUniqueID(&NSString::from_str(id)),
                    None => default_microphone(),
                };
                let device = device.ok_or(Why::NoDevice)?;
                let input = AVCaptureDeviceInput::deviceInputWithDevice_error(&device).map_err(|e| failed(e.localizedDescription()))?;
                let (session, data) = (AVCaptureSession::new(), AVCaptureAudioDataOutput::new());
                if !session.canAddInput(&input) || !session.canAddOutput(&data) {
                    return Err(failed("the microphone can't be used"));
                }
                session.addInput(&input);
                session.addOutput(&data);
                let output = MicOutput::alloc().set_ivars(MicIvars { to: To::new(side, to), session: session.clone() });
                let output: Retained<MicOutput> = msg_send![super(output), init];
                let queue = DispatchQueue::new("interview-audio.microphone", None);
                data.setSampleBufferDelegate_queue(Some(ProtocolObject::from_ref(&*output)), Some(&queue));
                // Before it starts: dropping it ends it.
                let mic = Mic { device, session, data, output, _queue: queue };
                mic.session.startRunning();
                if mic.session.isRunning() { Ok(mic) } else { Err(failed("the microphone doesn't start")) }
            }
        })
    }

    /// Still the right one, and running.
    fn well(&self, id: Option<&str>) -> bool {
        // SAFETY: plain calls.
        unsafe { self.device.isConnected() && self.session.isRunning() && (id.is_some() || default_microphone().is_none_or(|d| d.uniqueID() == self.device.uniqueID())) }
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        // SAFETY: plain calls.
        let _ = guarded(|| {
            unsafe {
                self.data.setSampleBufferDelegate_queue(None, None);
                self.session.stopRunning();
            }
            Ok(())
        });
    }
}

// ---- keeping both ----

/// One side. `T` is what listens to it at the moment.
struct Kept<T> {
    side: usize,
    now: Option<T>,
    /// Since when there is none.
    since: Instant,
    /// When it was begun anew.
    begun: Vec<Instant>,
}

impl<T> Kept<T> {
    fn new(side: usize, now: T) -> Kept<T> {
        Kept { side, now: Some(now), since: Instant::now(), begun: vec![] }
    }

    /// What was there is gone: another in its place. Why it is lost, if it is.
    fn again(&mut self, tell: &dyn Fn(Caught), begin: impl FnOnce() -> Result<T, Why>) -> Option<Why> {
        if self.now.take().is_some() {
            self.since = Instant::now();
            tell(Caught::NewDevice(self.side));
        }
        self.begun.retain(|t| t.elapsed() < CALM);
        if self.begun.len() >= AGAIN {
            return Some(failed("it stops again and again"));
        }
        match begin() {
            Ok(now) => {
                self.begun.push(Instant::now());
                self.now = Some(now);
                None
            }
            Err(why) => (why == Why::NoPermission || self.since.elapsed() >= BACK).then_some(why),
        }
    }
}

/// Listens until `ending`. First it tells, once, what can't be had.
fn keep(wanted: Wanted, to: SyncSender<Caught>, ending: &AtomicBool, first: impl FnOnce(Missing)) {
    // These have to get there; meanwhile there is nothing else to do.
    let tell = |mut caught: Caught| {
        while let Err(TrySendError::Full(back)) = to.try_send(caught) {
            if ending.load(SeqCst) {
                return;
            }
            caught = back;
            sleep(TICK);
        }
    };
    let mut missing = vec![];
    let mut system = wanted.system.and_then(|side| System::begin(side, &to, ending).map(|s| Kept::new(side, s)).map_err(|why| missing.push((side, why))).ok());
    let id = wanted.mic.as_ref().and_then(|m| m.1.as_deref());
    let mut mic = wanted.mic.as_ref().and_then(|m| Mic::begin(m.0, id, &to).map(|now| Kept::new(m.0, now)).map_err(|why| missing.push((m.0, why))).ok());
    first(missing);

    let mut looked = Instant::now();
    while !ending.load(SeqCst) && (system.is_some() || mic.is_some()) {
        sleep(TICK);
        if looked.elapsed() < LOOK {
            continue;
        }
        looked = Instant::now();
        autoreleasepool(|_| {
            if let Some(s) = &mut system {
                let side = s.side;
                let lost = match s.now.as_ref().map(|n| n.output.ivars().over()) {
                    Some(None) => None,
                    Some(Some(Over::ForGood(why))) => Some(why),
                    // Perhaps its display is gone.
                    Some(Some(Over::Broke(_))) | None => s.again(&tell, || System::begin(side, &to, ending)),
                };
                if let Some(why) = lost.filter(|_| !ending.load(SeqCst)) {
                    tell(Caught::Lost(side, why));
                    system.take().and_then(|s| s.now).iter().for_each(|n| drop(n.end()));
                }
            }
            if let Some(m) = &mut mic {
                let side = m.side;
                let bad = m.now.as_ref().and_then(|n| n.output.ivars().to.over());
                let lost = match (&m.now, bad) {
                    (_, Some(over)) => Some(why(over)),
                    (Some(now), None) if now.well(id) => None,
                    // The person chose this one: no other in its place.
                    (Some(now), None) if id.is_some() && unsafe { !now.device.isConnected() } => Some(Why::NoDevice),
                    _ => m.again(&tell, || Mic::begin(side, id, &to)),
                };
                if let Some(why) = lost {
                    tell(Caught::Lost(side, why));
                    mic = None;
                }
            }
        });
    }

    // Both at once: each may take a moment.
    let t = Instant::now();
    let ended = system.and_then(|s| s.now).map(|s| (s.end(), s));
    drop(mic);
    if let Some((ended, _system)) = ended {
        answer(&ended, || t.elapsed() >= END);
    }
}

/// No device is opened here: the buffers are made up.
#[cfg(test)]
mod tests {
    use super::*;

    fn buffer(rate: f64, flags: AudioFormatFlags, bits: u32, room: u32, channels: u32, data: &[u8], at: CMTime) -> CFRetained<CMSampleBuffer> {
        let frame = room / 8 * if flags & kAudioFormatFlagIsNonInterleaved != 0 { 1 } else { channels };
        let frames = data.len() as u32 / (room / 8 * channels);
        let asbd = AudioStreamBasicDescription {
            mSampleRate: rate,
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: flags,
            mBytesPerPacket: frame,
            mFramesPerPacket: 1,
            mBytesPerFrame: frame,
            mChannelsPerFrame: channels,
            mBitsPerChannel: bits,
            mReserved: 0,
        };
        let (mut format, mut block, mut out) = (std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: plain CoreMedia calls; all of it is copied.
        unsafe {
            CMAudioFormatDescriptionCreate(None, NonNull::from(&asbd), 0, std::ptr::null(), 0, std::ptr::null(), None, NonNull::from(&mut format));
            let format: CFRetained<CMAudioFormatDescription> = CFRetained::from_raw(NonNull::new(format.cast_mut()).expect("a format"));
            CMBlockBuffer::create_with_memory_block(None, std::ptr::null_mut(), data.len(), None, std::ptr::null(), 0, data.len(), kCMBlockBufferAssureMemoryNowFlag, NonNull::from(&mut block));
            let block = CFRetained::from_raw(NonNull::new(block).expect("a block"));
            CMBlockBuffer::replace_data_bytes(NonNull::new(data.as_ptr() as *mut _).unwrap(), &block, 0, data.len());
            CMAudioSampleBufferCreateReadyWithPacketDescriptions(None, &block, &format, frames as isize, at, std::ptr::null(), NonNull::from(&mut out));
            CFRetained::from_raw(NonNull::new(out).expect("a buffer"))
        }
    }

    fn at(secs: f64) -> CMTime {
        // SAFETY: a plain call.
        unsafe { CMTime::with_seconds(secs, 1_000_000_000) }
    }

    fn floats(v: &[f32]) -> Vec<u8> {
        v.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    #[test]
    fn macos_buffers_are_read() {
        let float = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked;
        let int = kAudioFormatFlagIsSignedInteger;
        let planar = float | kAudioFormatFlagIsNonInterleaved;
        let high: Vec<u8> = [1i32 << 30, i32::MIN].iter().flat_map(|v| v.to_le_bytes()).collect();
        let shorts: Vec<u8> = [16384i16, -32768].iter().flat_map(|v| v.to_le_bytes()).collect();
        for (rate, flags, bits, room, channels, data, want) in [
            (48000.0, planar, 32, 32, 2, floats(&[0.5, 0.25, 0.0, 0.75]), vec![0.25, 0.5]),
            (44100.0, float, 32, 32, 2, floats(&[0.5, 0.25, 0.0, 1.0]), vec![0.375, 0.5]),
            (16000.0, int | kAudioFormatFlagIsPacked, 16, 16, 1, shorts, vec![0.5, -1.0]),
            (48000.0, int | kAudioFormatFlagIsAlignedHigh, 24, 32, 1, high, vec![0.5, -1.0]),
        ] {
            let p = read(&buffer(rate, flags, bits, room, channels, &data, at(12345.678)), None).unwrap().expect("sound");
            assert_eq!((p.rate, &p.samples), (rate, &want), "{flags} {bits} {channels}");
            assert!((p.at - 12345.678).abs() < 1e-6, "{}", p.at);
        }
    }

    #[test]
    fn a_format_it_cant_read_is_told() {
        let low = kAudioFormatFlagIsSignedInteger;
        let big = kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked | kAudioFormatFlagIsBigEndian;
        for (flags, bits, room) in [(low, 24, 32), (big, 16, 16)] {
            assert!(matches!(read(&buffer(48000.0, flags, bits, room, 1, &[0; 8], at(1.0)), None), Err(Why::Failed(_))), "{bits} of {room}");
        }
    }

    /// The microphone's times are on a clock of its own.
    #[test]
    fn times_are_on_the_hosts_clock() {
        // SAFETY: plain calls.
        let host = unsafe { CMClock::host_time_clock() };
        let now = Mac.now();
        let b = buffer(48000.0, kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked, 32, 32, 1, &floats(&[0.0; 4]), at(now));
        assert!((read(&b, Some(&host)).unwrap().unwrap().at - now).abs() < 1e-6);
        sleep(Duration::from_millis(50));
        assert!((0.04..1.0).contains(&(Mac.now() - now)));
    }

    #[test]
    fn a_device_is_begun_anew_but_not_for_ever() {
        let told = Mutex::new(0);
        let tell = |c: Caught| {
            assert!(matches!(c, Caught::NewDevice(1)));
            *told.lock().unwrap() += 1;
        };
        let mut k = Kept::new(1, "one");
        assert_eq!(k.again(&tell, || Err(Why::NoDevice)), None, "it may come back");
        assert_eq!(k.again(&tell, || Ok("two")), None);
        assert_eq!((k.now, *told.lock().unwrap()), (Some("two"), 1), "told once");
        k.now = None;
        k.since = Instant::now() - BACK;
        assert_eq!(k.again(&tell, || Err(Why::NoDevice)), Some(Why::NoDevice));
        assert_eq!(k.again(&tell, || Err(Why::NoPermission)), Some(Why::NoPermission));
        for _ in 1..AGAIN {
            assert_eq!(k.again(&tell, || Ok("again")), None);
        }
        assert!(matches!(k.again(&tell, || Ok("again")), Some(Why::Failed(_))));
    }
}
