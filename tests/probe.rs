//! PROBE: how good this computer's clocks and threads are.
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

fn told(what: &str, mut f: impl FnMut() -> Duration) {
    let mut all: Vec<f64> = (0..100).map(|_| f().as_secs_f64() * 1000.0).collect();
    all.sort_by(f64::total_cmp);
    println!("PROBE {what}: median {:.2} ms, 90% {:.2}, longest {:.2}", all[50], all[90], all[99]);
}

#[test]
fn clocks() {
    println!("PROBE {} processors", std::thread::available_parallelism().unwrap());
    let timed = |f: &dyn Fn()| {
        let t = Instant::now();
        f();
        t.elapsed()
    };
    told("sleep 5 ms", || timed(&|| std::thread::sleep(Duration::from_millis(5))));
    let (_tx, rx) = channel::<()>();
    told("recv_timeout 20 ms", || timed(&|| drop(rx.recv_timeout(Duration::from_millis(20)))));
    told("spawn until it runs", || {
        let (tx, rx) = channel();
        let t = Instant::now();
        std::thread::spawn(move || tx.send(Instant::now()).unwrap());
        rx.recv().unwrap() - t
    });
    told("1 s of sound, summed", || {
        let v = vec![0.5f32; 48000];
        timed(&|| assert!(v.iter().map(|v| v * v).sum::<f32>() > 0.0))
    });
}
