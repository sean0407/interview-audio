//! PROBE: how long a new thread takes to begin, and what holds it up.
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::channel;
use std::thread::{sleep, spawn};
use std::time::{Duration, Instant};

const MS: fn(u64) -> Duration = Duration::from_millis;

fn told(what: &str, n: usize, mut f: impl FnMut() -> Duration) {
    let mut all: Vec<f64> = (0..n).map(|_| f().as_secs_f64() * 1000.0).collect();
    all.sort_by(f64::total_cmp);
    println!("PROBE {what}: median {:.2} ms, 90% {:.2}, longest {:.2}", all[n / 2], all[n * 9 / 10], all[n - 1]);
}

fn begins() -> Duration {
    let (tx, rx) = channel();
    let t = Instant::now();
    spawn(move || tx.send(Instant::now()).unwrap());
    rx.recv().unwrap() - t
}

fn burn(for_: Duration) {
    let t = Instant::now();
    while t.elapsed() < for_ {
        std::hint::spin_loop();
    }
}

struct Slow;

impl Drop for Slow {
    fn drop(&mut self) {
        sleep(MS(1000));
    }
}

thread_local! {
    static SLOW: RefCell<Option<Slow>> = const { RefCell::new(None) };
}

#[test]
fn threads() {
    println!("PROBE {} processors", std::thread::available_parallelism().unwrap());
    told("idle, a new thread begins after", 50, begins);
    for (n, naps) in [(4, false), (8, false), (16, false), (32, false), (8, true), (32, true)] {
        let on = Arc::new(AtomicBool::new(true));
        let all: Vec<_> = (0..n)
            .map(|_| {
                let on = on.clone();
                spawn(move || {
                    while on.load(SeqCst) {
                        burn(MS(5));
                        if naps {
                            sleep(MS(1));
                        }
                    }
                })
            })
            .collect();
        sleep(MS(500));
        let how = if naps { "that nap" } else { "" };
        told(&format!("{n} busy threads {how}, a new thread begins after"), 15, begins);
        told(&format!("{n} busy threads {how}, sleep 5 ms takes"), 50, || {
            let t = Instant::now();
            sleep(MS(5));
            t.elapsed()
        });
        on.store(false, SeqCst);
        all.into_iter().for_each(|t| t.join().unwrap());
    }
    // Something of a thread's own that takes a second to be dropped, as the thread ends.
    spawn(|| SLOW.with_borrow_mut(|s| *s = Some(Slow)));
    sleep(MS(100));
    told("while another thread's own values are dropped for 1 s, a new thread begins after", 1, begins);
}
