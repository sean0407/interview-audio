//! What any engine has to do: the stand-in (contract.rs) and Apple's (apple.rs).

use std::sync::Arc;
use std::time::{Duration, Instant};

use interview_audio::{Engine, Heard, Hearing, Lang};

const ZH: Lang = Lang::ZhTw;
const EN: Lang = Lang::EnUs;

/// Polls until `Ready`, without giving it any sound. While it downloads it
/// says so at least every `gap`.
#[track_caller]
fn ready_before_any_sound(h: &mut dyn Hearing, load: Duration, gap: Duration) {
    let (mut last, mut downloading) = (Instant::now(), false);
    loop {
        let t = Instant::now();
        let heard = h.poll();
        assert!(t.elapsed() < Duration::from_secs(1), "poll waited");
        if heard.contains(&Heard::Ready) {
            return;
        }
        assert!(!heard.iter().any(|h| matches!(h, Heard::Failed(_))), "{heard:?}");
        if heard.contains(&Heard::Downloading) {
            assert!(!downloading || last.elapsed() <= gap, "silent for {:?} while downloading", last.elapsed());
            (last, downloading) = (Instant::now(), true);
        }
        let limit = if downloading { gap } else { load };
        assert!(last.elapsed() <= limit, "neither Ready before any sound nor Downloading for {limit:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `介面` `Hearing`: `Ready` needs no sound, push takes 10 seconds at once and
/// 2 minutes of them one after the other, push and poll don't wait, dropping returns at once, finish takes at most 4
/// seconds, silence makes no words.
pub fn hearing_contract(engine: Arc<dyn Engine>) {
    hearing_contract_with(engine, Duration::from_secs(11));
}

/// `gap`: how long `Downloading` may stay away, with room for a busy computer.
pub fn hearing_contract_with(engine: Arc<dyn Engine>, gap: Duration) {
    let ten_seconds = vec![0.0; 480_000];
    for lang in [ZH, EN] {
        let mut h = engine.open(lang).expect("open");
        ready_before_any_sound(&mut *h, engine.load_timeout(), gap);
        let t = Instant::now();
        h.push(&ten_seconds).expect("10 seconds at once");
        assert!(t.elapsed() < Duration::from_secs(3), "push waited {:?}", t.elapsed());
        let t = Instant::now();
        drop(h);
        assert!(t.elapsed() < Duration::from_secs(1), "dropping took {:?}", t.elapsed());

        let mut h = engine.open(lang).expect("open");
        ready_before_any_sound(&mut *h, engine.load_timeout(), gap);
        for i in 0..12 {
            let t = Instant::now();
            h.push(&ten_seconds).unwrap_or_else(|e| panic!("2 minutes of backlog, piece {i}: {e}"));
            assert!(t.elapsed() < Duration::from_secs(3), "push waited {:?}", t.elapsed());
        }
        drop(h);

        let mut h = engine.open(lang).expect("open");
        let t = Instant::now();
        let mut heard = h.poll();
        assert!(t.elapsed() < Duration::from_secs(1), "poll waited");
        let t = Instant::now();
        for _ in 0..300 {
            h.push(&[0.0; 4800]).expect("30 seconds in small pieces");
        }
        assert!(t.elapsed() < Duration::from_secs(3), "push waited {:?}", t.elapsed());
        heard.extend(h.poll());
        let t = Instant::now();
        heard.extend(h.finish());
        assert!(t.elapsed() < Duration::from_secs(5), "finish took {:?}", t.elapsed());
        let words = heard.iter().find(|h| matches!(h, Heard::Final(t, _) if !t.trim().is_empty()));
        assert!(words.is_none(), "words out of silence: {words:?}");
    }
}

/// Nothing of 2 minutes that come all at once is lost. `speech` is that long,
/// with talk in every 10 seconds of it.
#[track_caller]
pub fn hearing_keeps_a_backlog(engine: Arc<dyn Engine>, lang: Lang, speech: &[f32]) {
    let mut h = engine.open(lang).expect("open");
    ready_before_any_sound(&mut *h, engine.load_timeout(), Duration::from_secs(11));
    for piece in speech.chunks(480_000) {
        h.push(piece).unwrap_or_else(|e| panic!("2 minutes of backlog: {e}"));
    }
    // A real engine takes a while to write it all down: until it has got to
    // the end, or has said nothing for 5 seconds.
    let (mut heard, mut last) = (vec![], Instant::now());
    while !heard.iter().any(|h| matches!(h, Heard::Final(_, s) if s.end > 110.0)) && last.elapsed() < Duration::from_secs(5) {
        let more = h.poll();
        if !more.is_empty() {
            (heard, last) = ([heard, more].concat(), Instant::now());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    heard.extend(h.finish());
    for block in 0..12 {
        let (a, b) = (block as f64 * 10.0, (block + 1) as f64 * 10.0);
        let any = heard.iter().any(|h| matches!(h, Heard::Final(t, s) if !t.trim().is_empty() && s.start < b && s.end > a));
        assert!(any, "words lost: none from {a} to {b} seconds");
    }
}
