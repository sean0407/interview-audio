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
use crate::capture::{Caught, Devices, KEEP, Layout, Missing, Packet, RATE, WAIT, Wanted, decode};
use crate::{Access, Device, Result, Why};

/// How often it is looked whether all is still there.
const LOOK: Duration = Duration::from_millis(500);
/// And whether it is to end.
const TICK: Duration = Duration::from_millis(20);
/// What macOS takes at most to begin.
const BEGIN: Duration = Duration::from_secs(8);
/// A device that went away may come back, or another in its place, within this.
const BACK: Duration = Duration::from_secs(3);
/// A microphone sends sound all the time, also silence. After this long without
/// something is wrong with it.
const QUIET: Duration = Duration::from_secs(5);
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
    /// When sound came last that isn't too late, or it began; and whether any
    /// did.
    came: Arc<Mutex<(Instant, bool)>>,
}

#[derive(Clone)]
enum Over {
    /// It may work again.
    Broke(Why),
    ForGood(Why),
}

impl To {
    fn new(side: usize, to: &SyncSender<Caught>) -> To {
        To { side, to: to.clone(), over: Arc::default(), came: Arc::new(Mutex::new((Instant::now(), false))) }
    }

    fn ends(&self, over: Over) {
        self.over.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(over);
    }

    fn over(&self) -> Option<Over> {
        self.over.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// For a device that never pauses.
    fn how(&self, t: Instant) -> How {
        match (self.over(), *self.came.lock().unwrap_or_else(|e| e.into_inner())) {
            (Some(over), _) => How::ForGood(why(over)),
            (None, (last, _)) if t.saturating_duration_since(last) >= QUIET => How::Quiet,
            (None, (_, true)) => How::Well,
            (None, (_, false)) => How::Begun,
        }
    }

    /// `clock`: the one its time is on, if it isn't the host's.
    fn sound(&self, buffer: &CMSampleBuffer, clock: Option<&CMClock>) {
        match read(buffer, clock) {
            // Never wait on macOS's queue; what doesn't fit is silence.
            Ok(Some(packet)) => {
                if in_time(&packet, Mac.now()) {
                    *self.came.lock().unwrap_or_else(|e| e.into_inner()) = (Instant::now(), true);
                }
                let _ = self.to.try_send(Caught::Sound(self.side, packet));
            }
            Ok(None) => {}
            Err(why) => self.ends(Over::ForGood(why)),
        }
    }
}

/// Whether the timeline still has a place for it, or already.
fn in_time(p: &Packet, now: f64) -> bool {
    p.at + p.samples.len() as f64 / p.rate > now - WAIT && p.at < now - WAIT + KEEP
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

/// Starts something that says later whether it began; None if it hasn't when
/// `until` says to give up. Then it is stopped, and again if it begins after
/// all: stopping what hasn't begun may do nothing.
fn begin(start: impl FnOnce(Box<dyn Fn(Option<Over>)>), stop: impl Fn() + Clone + 'static, until: impl Fn() -> bool) -> Option<Option<Over>> {
    let (tell, told) = channel();
    let given_up = Arc::new(Mutex::new(false));
    let (gone, stops) = (given_up.clone(), stop.clone());
    start(Box::new(move |error| {
        // Held until it is told, or it could be given up in between.
        let gone = gone.lock().unwrap_or_else(|e| e.into_inner());
        if !*gone {
            let _ = tell.send(error);
        } else if error.is_none() {
            stops();
        }
    }));
    if let Some(said) = answer(&told, until) {
        return Some(said);
    }
    let mut given_up = given_up.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(said) = told.try_recv() {
        return Some(said);
    }
    *given_up = true;
    drop(given_up);
    stop();
    None
}

struct System {
    stream: Retained<SCStream>,
    output: Retained<SystemOutput>,
    _queue: DispatchRetained<DispatchQueue>,
}

impl System {
    fn begin(side: usize, to: &SyncSender<Caught>, ending: &AtomicBool) -> Result<Arc<System>, Why> {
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
                // macOS lets go of the block on a thread of its own.
                #[allow(clippy::arc_with_non_send_sync)]
                let system = Arc::new(System { stream, output, _queue: queue });
                let (one, two) = (system.clone(), system.clone());
                let start = move |begun: Box<dyn Fn(Option<Over>)>| {
                    let block = RcBlock::new(move |error: *mut NSError| begun(error.as_ref().map(over)));
                    one.stream.startCaptureWithCompletionHandler(Some(&block));
                };
                match begin(start, move || drop(two.end()), enough) {
                    Some(None) => Ok(system),
                    Some(Some(over)) => Err(why(over)),
                    None => Err(slow()),
                }
            }
        })
    }

    /// It hands over nothing while the Mac is quiet: only macOS tells.
    fn how(&self) -> How {
        match self.output.ivars().over() {
            None => How::Well,
            // Perhaps its display is gone.
            Some(Over::Broke(_)) => How::Broke,
            Some(Over::ForGood(why)) => How::ForGood(why),
        }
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

    fn how(&self, id: Option<&str>) -> How {
        match self.output.ivars().to.how(Instant::now()) {
            How::ForGood(why) => How::ForGood(why),
            _ if !self.runs(id) => How::Broke,
            // The person may have taken it back meanwhile.
            How::Quiet if access(Device::Microphone) != Access::Granted => How::ForGood(Why::NoPermission),
            how => how,
        }
    }

    /// Still the right one, and running.
    fn runs(&self, id: Option<&str>) -> bool {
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

/// How what listens to a device is.
#[derive(Debug, PartialEq)]
enum How {
    /// Begun, and too short a time ago to say more.
    Begun,
    Well,
    /// It runs, but no sound comes that can be used.
    Quiet,
    /// It stopped, or its device isn't there any more.
    Broke,
    ForGood(Why),
}

/// How long to try again.
struct Patience {
    /// It is lost after so long without.
    back: Duration,
    /// Having run for so long, it counts as well again.
    calm: Duration,
    /// The time between two tries gets longer, up to this.
    pause: Duration,
    /// It is begun so many times within `CALM`, not more.
    again: usize,
}

/// With the screen locked or asleep there is no display, and no sound without
/// one; it comes back with the person.
const SYSTEM: Patience = Patience { back: Duration::from_secs(300), calm: Duration::from_secs(5), pause: Duration::from_secs(10), again: usize::MAX };
const MIC: Patience = Patience { back: BACK, calm: Duration::ZERO, pause: Duration::ZERO, again: AGAIN };

/// One side. `T` is what listens to it at the moment.
struct Kept<T> {
    side: usize,
    patience: Patience,
    now: Option<T>,
    /// When that was begun.
    began: Instant,
    /// Since when it isn't well.
    since: Option<Instant>,
    /// Not to be tried before, and how long to wait the next time.
    next: Instant,
    pause: Duration,
    /// When it was begun anew.
    begun: Vec<Instant>,
    /// It was begun anew because no sound came, and none has since.
    quiet: bool,
}

impl<T> Kept<T> {
    fn new(side: usize, patience: Patience, now: T) -> Kept<T> {
        let t = Instant::now();
        Kept { side, patience, now: Some(now), began: t, since: None, next: t, pause: LOOK, begun: vec![], quiet: false }
    }

    /// Looks after it at `t`: if it is gone, another in its place. Why it is
    /// lost, if it is.
    fn look(&mut self, t: Instant, how: impl FnOnce(&T) -> How, tell: &dyn Fn(Caught), begin: impl FnOnce() -> Result<T, Why>) -> Option<Why> {
        match self.now.as_ref().map_or(How::Broke, how) {
            How::Begun => None,
            How::Well => {
                self.quiet = false;
                if t.duration_since(self.began) >= self.patience.calm {
                    (self.since, self.pause) = (None, LOOK);
                }
                None
            }
            How::Quiet if self.quiet => Some(failed("no sound comes from the microphone")),
            How::Quiet => {
                self.quiet = true;
                self.again(t, tell, begin)
            }
            How::Broke => self.again(t, tell, begin),
            How::ForGood(why) => Some(why),
        }
    }

    fn again(&mut self, t: Instant, tell: &dyn Fn(Caught), begin: impl FnOnce() -> Result<T, Why>) -> Option<Why> {
        let stopped = self.now.take().is_some();
        let since = *self.since.get_or_insert(t);
        if stopped {
            // Nothing is heard until there is another: what was measured with
            // the old one is forgotten now.
            tell(Caught::NewDevice(self.side));
        }
        let long = t.duration_since(since) >= self.patience.back;
        self.begun.retain(|b| t.duration_since(*b) < CALM);
        if self.begun.len() >= self.patience.again || (stopped && long) {
            return Some(failed("it stops again and again"));
        }
        if t < self.next {
            return None;
        }
        self.next = t + self.pause.min(self.patience.pause);
        self.pause *= 2;
        match begin() {
            Ok(now) => {
                self.begun.push(t);
                (self.now, self.began) = (Some(now), t);
                if self.patience.calm.is_zero() {
                    self.since = None;
                }
                None
            }
            Err(why) => (why == Why::NoPermission || long).then_some(why),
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
    let mut system = wanted.system.and_then(|side| System::begin(side, &to, ending).map(|s| Kept::new(side, SYSTEM, s)).map_err(|why| missing.push((side, why))).ok());
    let id = wanted.mic.as_ref().and_then(|m| m.1.as_deref());
    let mut mic = wanted.mic.as_ref().and_then(|m| Mic::begin(m.0, id, &to).map(|now| Kept::new(m.0, MIC, now)).map_err(|why| missing.push((m.0, why))).ok());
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
                let lost = s.look(Instant::now(), |s| s.how(), &tell, || System::begin(side, &to, ending));
                if let Some(why) = lost.filter(|_| !ending.load(SeqCst)) {
                    tell(Caught::Lost(side, why));
                    system.take().and_then(|s| s.now).iter().for_each(|n| drop(n.end()));
                }
            }
            if let Some(m) = &mut mic {
                let side = m.side;
                // One that the person chose has no other in its place, but may
                // come back.
                let lost = m.look(Instant::now(), |mic| mic.how(id), &tell, || Mic::begin(side, id, &to));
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
        let before = Instant::now();
        let now = Mac.now();
        let after = Instant::now();
        let b = buffer(48000.0, kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked, 32, 32, 1, &floats(&[0.0; 4]), at(now));
        assert!((read(&b, Some(&host)).unwrap().unwrap().at - now).abs() < 1e-6);
        sleep(Duration::from_millis(50));
        // It goes as fast as any other clock, however busy the Mac is.
        let least = after.elapsed().as_secs_f64();
        let passed = Mac.now() - now;
        let most = before.elapsed().as_secs_f64();
        assert!(least - 0.001 <= passed && passed <= most + 0.001, "{least} {passed} {most}");
    }

    fn secs(s: f64) -> Duration {
        Duration::from_secs_f64(s)
    }

    /// Looks every half second from `from` to `to`, as `keep` does, until it is
    /// lost: when, and why.
    fn looks(k: &mut Kept<f64>, t: Instant, from: f64, to: f64, how: impl Fn(f64, f64) -> How, begin: impl Fn(f64) -> Result<(), Why>) -> Option<(f64, Why)> {
        let mut at = from;
        while at < to {
            if let Some(why) = k.look(t + secs(at), |began| how(at, *began), &|_| {}, || begin(at).map(|_| at)) {
                return Some((at, why));
            }
            at += 0.5;
        }
        None
    }

    #[test]
    fn a_device_is_begun_anew_but_not_for_ever() {
        let told = Mutex::new(0);
        let tell = |c: Caught| {
            assert!(matches!(c, Caught::NewDevice(1)));
            *told.lock().unwrap() += 1;
        };
        let t = Instant::now();
        let mut k = Kept::new(1, MIC, "one");
        assert_eq!(k.look(t, |_| How::Broke, &tell, || Err(Why::NoDevice)), None, "it may come back");
        assert_eq!(k.look(t + LOOK, |_| How::Well, &tell, || Ok("two")), None);
        assert_eq!((k.now, *told.lock().unwrap()), (Some("two"), 1), "told once");
        let mut k = Kept::new(1, MIC, 0.0);
        assert_eq!(looks(&mut k, t, 1.0, 99.0, |_, _| How::Broke, |_| Err(Why::NoDevice)), Some((4.0, Why::NoDevice)));
        let mut k = Kept::new(1, MIC, 0.0);
        assert_eq!(looks(&mut k, t, 1.0, 99.0, |_, _| How::Broke, |_| Err(Why::NoPermission)), Some((1.0, Why::NoPermission)));
        let mut k = Kept::new(1, MIC, 0.0);
        let lost = looks(&mut k, t, 1.0, 99.0, |_, _| How::Broke, |_| Ok(())).expect("it can't go on like that");
        assert!(lost.0 < 10.0 && matches!(lost.1, Why::Failed(_)), "{lost:?}");
    }

    /// The screen is locked: no display, or a capture that ends at once.
    #[test]
    fn the_macs_sound_may_be_away_for_minutes() {
        let t = Instant::now();
        let tries = Mutex::new(vec![]);
        let away = |from: f64, to: f64| {
            let tries = &tries;
            move |at: f64| {
                tries.lock().unwrap().push(at);
                if (from..to).contains(&at) { Err(Why::NoDevice) } else { Ok(()) }
            }
        };
        let mut k = Kept::new(0, SYSTEM, 0.0);
        // Away from 100 on, back at 380; the same again.
        for from in [100.0, 1000.0] {
            let how = |at: f64, began: f64| if at >= from && began < from { How::Broke } else { How::Well };
            assert_eq!(looks(&mut k, t, from - 1.0, from + 400.0, how, away(from, from + 280.0)), None);
            let back = k.now.expect("it is back");
            assert!((from + 280.0..from + 291.0).contains(&back), "back at {back}");
        }
        let n = tries.lock().unwrap().len();
        assert!((20..100).contains(&n), "tried {n} times");
        // It doesn't come back.
        let mut k = Kept::new(0, SYSTEM, 0.0);
        let lost = looks(&mut k, t, 1.0, 999.0, |_, _| How::Broke, |_| Err(Why::NoDevice)).expect("lost in the end");
        assert!((300.0..312.0).contains(&lost.0) && lost.1 == Why::NoDevice, "{lost:?}");
        // It begins each time, but never lasts.
        let mut k = Kept::new(0, SYSTEM, 0.0);
        let lost = looks(&mut k, t, 1.0, 999.0, |at, began| if at - began >= 1.0 { How::Broke } else { How::Well }, |_| Ok(())).expect("lost in the end");
        assert!((300.0..315.0).contains(&lost.0), "{lost:?}");
        // Without permission there is nothing to wait for.
        let mut k = Kept::new(0, SYSTEM, 0.0);
        assert_eq!(looks(&mut k, t, 1.0, 99.0, |_, _| How::Broke, |_| Err(Why::NoPermission)), Some((1.0, Why::NoPermission)));
    }

    /// Unplugged for a moment. One that isn't the person's choice is there at
    /// once, as another.
    #[test]
    fn a_microphone_may_be_gone_for_a_moment() {
        let t = Instant::now();
        let mut k = Kept::new(1, MIC, 0.0);
        let how = |at: f64, began: f64| if at >= 10.0 && began < 10.0 { How::Broke } else { How::Well };
        assert_eq!(looks(&mut k, t, 9.0, 60.0, how, |at| if at < 12.0 { Err(Why::NoDevice) } else { Ok(()) }), None);
        assert_eq!(k.now, Some(12.0));
    }

    #[test]
    fn a_microphone_that_sends_nothing_is_begun_anew_once() {
        let t = Instant::now();
        // From 10 on nothing comes, whatever is done.
        let how = |at: f64, began: f64| match at - began.max(10.0) {
            _ if at < 10.0 => How::Well,
            quiet if quiet >= QUIET.as_secs_f64() => How::Quiet,
            _ if began < 10.0 => How::Well,
            _ => How::Begun,
        };
        let mut k = Kept::new(1, MIC, 0.0);
        let lost = looks(&mut k, t, 1.0, 99.0, how, |_| Ok(())).expect("it goes on in silence for ever");
        assert!((19.0..22.0).contains(&lost.0) && matches!(lost.1, Why::Failed(_)), "{lost:?}");
        // Beginning anew helps, each time.
        let mut k = Kept::new(1, MIC, 0.0);
        for from in [10.0, 100.0] {
            let how = |at: f64, began: f64| if at >= from + 5.0 && began < from { How::Quiet } else { How::Well };
            assert_eq!(looks(&mut k, t, from, from + 60.0, how, |_| Ok(())), None);
            assert_eq!(k.now, Some(from + 5.0));
        }
        // Permission was taken back.
        let mut k = Kept::new(1, MIC, 0.0);
        assert_eq!(looks(&mut k, t, 1.0, 99.0, how, |_| Err(Why::NoPermission)), Some((15.0, Why::NoPermission)));
    }

    /// Also if packets come, but always too late to be heard.
    #[test]
    fn a_microphone_is_quiet_without_sound_in_time() {
        let (to, _from) = std::sync::mpsc::sync_channel(100);
        let float = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked;
        let send = |mic: &To, late: f64| mic.sound(&buffer(48000.0, float, 32, 32, 1, &floats(&[0.1; 480]), at(Mac.now() - late)), None);
        let later = |s: f64| Instant::now() + secs(s);
        let mic = To::new(1, &to);
        assert_eq!((mic.how(later(0.0)), mic.how(later(5.1))), (How::Begun, How::Quiet));
        for (late, how) in [(2.0, How::Begun), (-20.0, How::Begun), (f64::NAN, How::Begun), (0.1, How::Well)] {
            send(&mic, late);
            assert_eq!(mic.how(later(0.0)), how, "{late} seconds late");
        }
        assert_eq!((mic.how(later(4.0)), mic.how(later(5.1))), (How::Well, How::Quiet));
        // What is late now doesn't count, though some was in time before.
        sleep(secs(0.3));
        send(&mic, 1.0);
        assert_eq!(mic.how(later(4.8)), How::Quiet);
    }

    /// macOS says that the capture began when nobody waits any more.
    #[test]
    fn what_begins_too_late_is_stopped() {
        use std::cell::{Cell, RefCell};
        use std::rc::Rc;
        for begins in [true, false] {
            let (runs, says) = (Rc::new(Cell::new(false)), RefCell::new(None));
            let r = runs.clone();
            // Stopping what doesn't run yet does nothing.
            let given = begin(|begun| drop(says.replace(Some(begun))), move || r.set(false), || true);
            assert!(given.is_none());
            runs.set(begins);
            says.take().unwrap()((!begins).then(|| Over::Broke(failed("no"))));
            assert!(!runs.get(), "it goes on listening");
        }
        // In time: it is left alone.
        let stops = Rc::new(Cell::new(0));
        let s = stops.clone();
        assert!(matches!(begin(|begun| begun(None), move || s.set(s.get() + 1), || false), Some(None)));
        assert_eq!(stops.get(), 0);
    }
}
