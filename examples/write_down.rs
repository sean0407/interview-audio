//! What this computer's engine makes of the sounds of bench/windows:
//! `cargo run --example write_down -- FOLDER TO.tsv`, on Windows with
//! `--features local` and the folder of the model as a third argument. FOLDER
//! has list.tsv; what is written is explained in measure.py.

#[cfg(not(any(target_os = "macos", all(windows, feature = "local"))))]
fn main() {
    eprintln!("no recognition here");
    std::process::exit(1);
}

#[cfg(any(target_os = "macos", all(windows, feature = "local")))]
fn main() -> interview_audio::Result<()> {
    own::run()
}

#[cfg(any(target_os = "macos", all(windows, feature = "local")))]
mod own {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use anyhow::{Context, anyhow, bail, ensure};
    use interview_audio::{Engine, Heard, Lang, Result, engine};

    const RATE: usize = 48000;

    pub fn run() -> Result<()> {
        let mut args = std::env::args().skip(1);
        let (Some(folder), Some(to)) = (args.next(), args.next()) else { bail!("which folder, and where to?") };
        #[cfg(target_os = "macos")]
        let engine = engine::apple();
        #[cfg(windows)]
        let engine = engine::local_from(args.next().context("where is the model?")?);
        let folder = Path::new(&folder);
        let list = std::fs::read_to_string(folder.join("list.tsv"))?;
        let clips: Vec<&str> = list.lines().collect();
        // Two sides talk at the same time, as in a call and in measure.py.
        let side = |of: usize| clips.iter().skip(of).step_by(2).map(|line| write_down(&*engine, folder, line)).collect::<Result<Vec<_>>>();
        let (one, other) = std::thread::scope(|s| {
            let one = s.spawn(|| side(0));
            (side(1), one.join())
        });
        let mut table = [one?, other.map_err(|_| anyhow!("one side broke down"))??].concat();
        table.sort();
        Ok(std::fs::write(to, table.concat())?)
    }

    fn write_down(engine: &dyn Engine, folder: &Path, line: &str) -> Result<String> {
        let f: Vec<&str> = line.split('\t').collect();
        let [wav, lang, _, begin, end, _] = f[..] else { bail!("list.tsv: {line}") };
        let samples = sound(&folder.join(wav)).with_context(|| wav.to_string())?;
        let lang = if lang == "zh-TW" { Lang::ZhTw } else { Lang::EnUs };
        let (text, first, last) = hear(engine, &samples, lang).with_context(|| wav.to_string())?;
        let since = |t: Option<f64>, of: &str| t.map_or("none".into(), |t| format!("{:.2}", t - of.parse::<f64>().unwrap_or(0.0)));
        let (first, late) = (since(first, begin), since(last, end));
        eprintln!("{wav}: {text}");
        // Its computing isn't measured.
        Ok(format!("{wav}\t{first}\t{late}\tnone\t{:.2}\t{text}\t{text}\n", samples.len() as f64 / RATE as f64))
    }

    /// 16 bits, 48 kHz, mono, as `measure.py make` writes it.
    fn sound(path: &Path) -> Result<Vec<f32>> {
        let b = std::fs::read(path)?;
        ensure!(b.len() > 44 && &b[36..40] == b"data" && b[22] == 1 && b[24..28] == 48000u32.to_le_bytes() && b[34] == 16, "not such a file");
        Ok(b[44..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect())
    }

    /// At the speed of talk. The text, and when it first and last changed.
    fn hear(engine: &dyn Engine, samples: &[f32], lang: Lang) -> Result<(String, Option<f64>, Option<f64>)> {
        let mut h = engine.open(lang)?;
        let t = Instant::now();
        while !words(&h.poll(), &mut Text::default())? {
            ensure!(t.elapsed() < Duration::from_secs(600), "its model doesn't load");
            std::thread::sleep(Duration::from_millis(20));
        }
        let (mut text, mut before, mut when, start) = (Text::default(), String::new(), None, Instant::now());
        for (i, some) in samples.chunks(RATE / 10).enumerate() {
            let due = Duration::from_millis(100 * (i as u64 + 1));
            // Looks all the time, so that a word counts from when it is there.
            while start.elapsed() < due {
                look(&h.poll(), &mut text, &mut before, &mut when, start)?;
                std::thread::sleep(Duration::from_millis(5));
            }
            h.push(some)?;
        }
        look(&h.finish(), &mut text, &mut before, &mut when, start)?;
        Ok((before, when.map(|w| w.0), when.map(|w| w.1)))
    }

    #[derive(Default)]
    struct Text {
        settled: String,
        open: String,
    }

    fn look(heard: &[Heard], text: &mut Text, before: &mut String, when: &mut Option<(f64, f64)>, start: Instant) -> Result<()> {
        words(heard, text)?;
        let now = format!("{} {}", text.settled, text.open).split_whitespace().collect::<Vec<_>>().join(" ");
        // A mark or a space that comes later doesn't count.
        let letters = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>();
        if letters(&now) != letters(before) {
            let now = start.elapsed().as_secs_f64();
            *when = Some((when.map_or(now, |w| w.0), now));
        }
        *before = now;
        Ok(())
    }

    /// Whether it is ready.
    fn words(heard: &[Heard], text: &mut Text) -> Result<bool> {
        let mut ready = false;
        for h in heard {
            match h {
                Heard::Ready => ready = true,
                Heard::Downloading => {}
                Heard::Partial(t, _) => text.open = t.clone(),
                Heard::Final(t, _) => {
                    text.settled += &format!(" {t}");
                    text.open.clear();
                }
                Heard::Failed(why) => bail!("{why:?}"),
            }
        }
        Ok(ready)
    }
}
