//! What of the loudspeakers gets through to the microphone's side, with both
//! sides' times a little apart, as devices have them.

use super::*;

const SECS: usize = 14;

fn noise(x: &mut u32) -> f32 {
    *x = x.wrapping_mul(1664525).wrapping_add(1013904223);
    *x as i32 as f32 / i32::MAX as f32
}

/// Syllables of noise, each as long and as loud as it happens to be.
fn talk(secs: usize, loud: f32, seed: u32) -> Vec<f32> {
    let (mut x, mut y, mut out) = (seed, seed ^ 0x5555, vec![]);
    while out.len() < secs * RATE as usize {
        let len = (RATE as f32 * (0.18 + 0.09 * noise(&mut y))) as usize;
        let peak = loud * (0.6 + 0.4 * noise(&mut y));
        out.extend((0..len).map(|i| noise(&mut x) * peak * (std::f32::consts::PI * i as f32 / len as f32).sin()));
    }
    out.truncate(secs * RATE as usize);
    out
}

/// `s` as loud as `gain`, so many milliseconds later; earlier below 0.
fn moved(s: &[f32], gain: f32, ms: i64) -> Vec<f32> {
    let by = ms * RATE as i64 / 1000;
    (0..s.len() as i64).map(|i| usize::try_from(i - by).ok().and_then(|i| s.get(i)).map_or(0.0, |v| v * gain)).collect()
}

fn add(to: &mut [f32], at: usize, s: &[f32]) {
    to[at * RATE as usize..].iter_mut().zip(s).for_each(|(t, v)| *t += v);
}

/// What the microphone's side is given.
fn fed(theirs: &[f32], mine: &[f32]) -> Vec<f32> {
    let shared = Shared {
        out: Outbox::default(),
        want: Mutex::new((0, Lang::ZhTw)),
        ending: OnceLock::new(),
        theirs: Mutex::new(Theirs::new(Lang::ZhTw)),
        live: Live::default(),
    };
    let (sinks, mut from): (Vec<_>, Vec<_>) = [Speaker::Theirs, Speaker::Mine]
        .map(|speaker| {
            let (to, from) = sync_channel(10_000);
            (Sink { speaker, to: Some(to), cut: Arc::default(), patient: false }, from)
        })
        .into_iter()
        .unzip();
    let mut sinks = sinks;
    play(&shared, &mut sinks, theirs, mine, None);
    drop(sinks);
    let got: Vec<f32> = from.pop().unwrap().iter().flatten().collect();
    assert_eq!(from.pop().unwrap().iter().flatten().collect::<Vec<f32>>(), theirs, "their side stays as it is");
    assert_eq!(got.len(), mine.len(), "nothing is left behind, nothing moves");
    assert!(got.iter().zip(mine).all(|(g, m)| *g == 0.0 || g == m), "changed, not silenced");
    got
}

/// How much of it isn't silent, from second `from` to `to`.
fn part(s: &[f32], from: usize, to: usize) -> f64 {
    let s = &s[from * RATE as usize..to * RATE as usize];
    s.chunks(FRAME).filter(|f| f.iter().any(|v| *v != 0.0)).count() as f64 / (s.len() / FRAME) as f64
}

/// They talk for 9 seconds, then the person.
#[test]
fn an_echo_is_found_wherever_the_devices_times_put_it() {
    let mut wrong = vec![];
    for ms in [-100, -80, -60, -40, -20, -10, 0, 20, 100, 200, 300] {
        for seed in 1..6 {
            let mut theirs = talk(SECS, 0.2, seed);
            theirs[9 * RATE as usize..].fill(0.0);
            let mut mine = moved(&theirs, 0.3, ms);
            add(&mut mine, 0, &talk(SECS, 0.0005, seed + 100));
            add(&mut mine, 10, &talk(4, 0.1, seed + 200));
            let got = fed(&theirs, &mine);
            let (echo, own) = (part(&got, 4, 9), part(&got, 10, 14));
            if echo > 0.01 || own < 0.95 {
                wrong.push(format!("{ms} ms, {seed}: {echo:.3} of the echo, {own:.3} of the voice"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Two people who talk at the same time, with headphones.
#[test]
fn headphones_silence_nothing() {
    for seed in 1..40 {
        let theirs = talk(40, 0.2, seed);
        let mut mine = talk(40, 0.0005, seed + 100);
        for i in 0..10 {
            add(&mut mine, i * 4, &talk(1 + seed as usize % 4, 0.1, seed * 50 + i as u32));
        }
        assert!(fed(&theirs, &mine) == mine, "{seed}");
    }
}

/// Mostly faint, with short peaks: how loud the echo gets is told by those.
#[test]
fn the_peaks_of_an_echo_are_left_out_too() {
    let uneven = |t: f64| {
        let loud = (t * 7.3).sin() * (t * 17.9).sin() * (t * 4.1).cos();
        (0.3 * loud.powi(2) * (t * 1300.0).sin()) as f32
    };
    let theirs: Vec<f32> = (0..SECS * RATE as usize).map(|i| uneven(i as f64 / RATE)).collect();
    let mine = moved(&theirs, 0.4, 40);
    let got = fed(&theirs, &mine);
    let passed = part(&got, 4, 14);
    assert!(passed < 0.01, "{passed:.3} of it passes");
}

/// Without an echo the microphone's side waits for nothing: a language that is
/// asked for right at the beginning finds the same sound on both sides.
#[test]
fn without_an_echo_nothing_waits() {
    let shared = Shared { out: Outbox::default(), want: Mutex::new((0, Lang::ZhTw)), ending: OnceLock::new(), theirs: Mutex::new(Theirs::new(Lang::ZhTw)), live: Live::default() };
    let (to, from) = sync_channel(10);
    let mut feed = Feed::new(&shared, vec![Sink { speaker: Speaker::Mine, to: Some(to), cut: Arc::default(), patient: false }]);
    for _ in 0..3 {
        feed.give(vec![(Speaker::Theirs, vec![0.1; FRAME]), (Speaker::Mine, vec![0.2; FRAME])]);
        assert_eq!(from.try_iter().count(), 1);
    }
}
