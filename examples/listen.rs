//! What this computer's devices bring in, for a look at a real one by hand:
//! docs/windows-capture.md. It writes only how loud each second was, no sound.
//!
//! `cargo run --example listen` tells what there is and opens nothing;
//! `cargo run --example listen -- call SECONDS [MICROPHONE]` and `room` listen,
//! the microphone by its ID.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use interview_audio::{Device, Engine, Event, Heard, Hearing, Input, Lang, Result, Session, Span, access, microphones};

const RATE: usize = 48000;

/// Says how loud each second was. The two sides have different words, or the
/// microphone's would be taken for an echo of the other's.
#[derive(Default)]
struct Loudness(AtomicUsize);

const WORDS: [[&str; 4]; 2] = [["安靜無聲", "聲音很小", "音量正常", "音量很大"], ["silent", "quiet", "normal", "loud"]];

struct Meter {
    words: [&'static str; 4],
    ready: bool,
    second: Vec<f32>,
    at: usize,
    says: Vec<Heard>,
}

impl Engine for Loudness {
    fn open(&self, _: Lang) -> Result<Box<dyn Hearing>> {
        let words = WORDS[self.0.fetch_add(1, SeqCst) % 2];
        Ok(Box::new(Meter { words, ready: false, second: vec![], at: 0, says: vec![] }))
    }
}

impl Hearing for Meter {
    fn push(&mut self, samples: &[f32]) -> Result<()> {
        self.second.extend(samples);
        while self.second.len() >= RATE {
            let peak = self.second.drain(..RATE).fold(0.0f32, |p, v| p.max(v.abs()));
            // -60, -40 and -10 dB.
            let level = [0.001, 0.01, 0.3].iter().filter(|l| peak >= **l).count();
            let start = self.at as f64;
            self.says.push(Heard::Final(self.words[level].into(), Span { start, end: start + 1.0 }));
            self.at += 1;
        }
        Ok(())
    }

    fn poll(&mut self) -> Vec<Heard> {
        let ready = (!std::mem::replace(&mut self.ready, true)).then_some(Heard::Ready);
        ready.into_iter().chain(std::mem::take(&mut self.says)).collect()
    }

    fn finish(self: Box<Self>) -> Vec<Heard> {
        self.says
    }
}

fn main() -> Result<()> {
    for device in [Device::Microphone, Device::SystemSound] {
        println!("{device:?}: {:?}", access(device));
    }
    for m in microphones() {
        println!("{} {}\n    {}", if m.is_default { "*" } else { " " }, m.name, m.id);
    }
    let mut args = std::env::args().skip(1);
    let Some(what) = args.next() else { return Ok(()) };
    let secs: u64 = args.next().context("how many seconds?")?.parse()?;
    let mic = args.next();
    let input = match what.as_str() {
        "call" => Input::Call { mic },
        "room" => Input::Room { mic },
        _ => bail!("call or room?"),
    };
    let session = Session::start(input, Lang::ZhTw, Arc::new(Loudness::default()))?;
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(secs) {
        if let Ok(event) = session.events().recv_timeout(Duration::from_millis(100)) {
            tell(t, &event);
        }
    }
    let stopping = Instant::now();
    let rest = session.stop();
    println!("stopped in {:.1} s", stopping.elapsed().as_secs_f64());
    rest.iter().for_each(|e| tell(t, e));
    println!("the devices should be let go now; this ends in 10 seconds");
    std::thread::sleep(Duration::from_secs(10));
    Ok(())
}

fn tell(t: Instant, event: &Event) {
    let now = t.elapsed().as_secs_f64();
    match event {
        Event::Final { speaker, text, span } => println!("{now:7.1}  {speaker:?} {:.0}-{:.0} s: {text}", span.start, span.end),
        other => println!("{now:7.1}  {other:?}"),
    }
}
