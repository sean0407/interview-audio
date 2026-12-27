//! The speech model on Windows: X-ASR (Chinese, English, and both in one
//! sentence), run by sherpa-onnx in this process. local.rs is what is around
//! it. Which files it takes, and from where, is in bench/windows/README.md.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use ferrous_opencc::{OpenCC, config::BuiltinConfig};
use sha2::{Digest, Sha256};
use sherpa_onnx::{OnlineRecognizer, OnlineRecognizerConfig, OnlineStream};

use crate::local::{Local, Model, Stream, Words};
use crate::{Engine, Lang, Result, Span, Why};

const RATE: i32 = 48000;
/// The model's files and their SHA-256. sherpa-onnx takes half a list of tokens
/// for a whole one, and may end the app over others.
const FILES: [(&str, &str); 4] = [
    ("tokens.txt", "b818a60878b9aae978cbb8ad594acbd403d76d1af2e31ef4197c84e2dbdba27c"),
    ("encoder.int8.onnx", "908596dcc137a73b95be908ca55e88caa1b3dbbe8027c171615f4b0609c5eb1e"),
    ("decoder.onnx", "a1cbc9eac2d5e3fb6617a218c67ad6daaa7f4e0fd225f08b2c22ab0413c8c257"),
    ("joiner.int8.onnx", "aedb7fa697b2ab43f20499826fff7c997eea7d67db77be97769aeeeb726e63b3"),
];
/// So many seconds without a word end a sentence that has no full stop. The
/// microphone's sentences then wait for the other side, see `told` in echo.rs.
const PAUSE: f32 = 0.7;
/// After a long silence the model misses the first words: it begins anew each
/// time it has heard none for so many seconds,
const SILENCE: f32 = 4.0;
/// and hears the last ones again, in case somebody has just begun.
const AGAIN: usize = 2 * RATE as usize;
/// Talk without any pause or full stop is cut after so many seconds.
const LONGEST: f32 = 30.0;
/// The model writes a word down only once it has heard a bit more.
const TAIL: usize = RATE as usize;

/// The model on this computer. It is looked for in the folder `speech-model`
/// beside the app's own program, and never fetched: without it a side says
/// [`Why::NoModel`].
pub fn local() -> Arc<dyn Engine> {
    let beside = std::env::current_exe().ok().and_then(|p| p.canonicalize().ok()).map(|p| p.with_file_name("speech-model"));
    Local::new(true, move || load(beside.as_deref().ok_or(Why::NoModel)?))
}

/// The same with the model in this folder.
pub fn local_from(folder: impl Into<PathBuf>) -> Arc<dyn Engine> {
    let folder = folder.into();
    Local::new(true, move || load(&folder))
}

/// Every time it is loaded, once for an app: a file can go bad later too.
fn check(folder: &Path) -> Result<Vec<PathBuf>, Why> {
    let paths = FILES.map(|(name, _)| folder.join(name));
    if !paths.iter().all(|p| p.is_file()) {
        return Err(Why::NoModel);
    }
    for (path, (name, sha256)) in paths.iter().zip(FILES) {
        let own = hash(path).map_err(|e| Why::Failed(format!("the speech model's {name} can't be read: {e}")))?;
        if own != sha256 {
            return Err(Why::Failed(format!("the speech model's {name} is incomplete, or another one")));
        }
    }
    Ok(paths.into())
}

fn hash(path: &Path) -> std::io::Result<String> {
    let (mut file, mut sum, mut some) = (std::fs::File::open(path)?, Sha256::new(), vec![0; 1 << 20]);
    loop {
        match file.read(&mut some)? {
            0 => return Ok(sum.finalize().iter().map(|b| format!("{b:02x}")).collect()),
            n => sum.update(&some[..n]),
        }
    }
}

/// It writes the characters of mainland China. Only the characters change: what
/// was said stays, "數據" is not made "資料".
fn taiwan() -> Result<OpenCC, Why> {
    OpenCC::from_config(BuiltinConfig::S2tw).map_err(|e| Why::Failed(format!("the characters of Taiwan: {e}")))
}

fn load(folder: &Path) -> Result<Arc<dyn Model>, Why> {
    // sherpa-onnx takes UTF-8.
    let name = |p: PathBuf| p.into_os_string().into_string().map_err(|_| Why::Failed("the speech model's folder has a name that can't be read".into()));
    let mut paths = check(folder)?.into_iter().map(name);
    let mut next = || paths.next().transpose();
    let mut c = OnlineRecognizerConfig::default();
    c.model_config.tokens = next()?;
    c.model_config.transducer.encoder = next()?;
    c.model_config.transducer.decoder = next()?;
    c.model_config.transducer.joiner = next()?;
    c.model_config.num_threads = 2;
    // What it has written it never takes back: `Talk` and `words_stay` rely on it.
    c.decoding_method = Some("greedy_search".into());
    c.enable_endpoint = true;
    c.rule1_min_trailing_silence = SILENCE;
    c.rule2_min_trailing_silence = PAUSE;
    c.rule3_min_utterance_length = LONGEST;
    let model = OnlineRecognizer::create(&c).ok_or_else(|| Why::Failed("the speech model doesn't load".into()))?;
    Ok(Arc::new(XAsr(Arc::new(Loaded { model, taiwan: taiwan()? }))))
}

struct Loaded {
    model: OnlineRecognizer,
    taiwan: OpenCC,
}

struct XAsr(Arc<Loaded>);

impl Model for XAsr {
    /// It hears by itself which language it is.
    fn stream(&self, _: Lang) -> Result<Box<dyn Stream>> {
        Ok(Box::new(Talk { sound: self.0.model.create_stream(), with: self.0.clone(), settled: 0, until: 0.0, heard: 0, since: 0, recent: vec![] }))
    }
}

struct Talk {
    sound: OnlineStream,
    with: Arc<Loaded>,
    /// Bytes of the model's present text that are settled already.
    settled: usize,
    /// Where the last sentence ended, in seconds.
    until: f64,
    /// Samples so far, and how many before the present `sound` began.
    heard: usize,
    since: usize,
    /// The last [`AGAIN`] samples.
    recent: Vec<f32>,
}

impl Stream for Talk {
    fn hear(&mut self, samples: &[f32]) -> Result<Vec<Words>> {
        self.heard += samples.len();
        self.recent.extend(samples);
        self.recent.drain(..self.recent.len().saturating_sub(AGAIN));
        self.sound.accept_waveform(RATE, samples);
        self.write()
    }

    fn end(&mut self) -> Result<Vec<Words>> {
        self.sound.accept_waveform(RATE, &vec![0.0; TAIL]);
        self.sound.input_finished();
        let mut said = self.write()?;
        said.extend(self.look(true)?);
        Ok(said)
    }
}

impl Talk {
    fn write(&mut self) -> Result<Vec<Words>> {
        let with = self.with.clone();
        let mut said = vec![];
        while with.model.is_ready(&self.sound) {
            with.model.decode(&self.sound);
            if with.model.is_endpoint(&self.sound) {
                let words = self.look(true)?;
                if words.is_empty() && self.settled == 0 {
                    self.begin_anew();
                } else {
                    with.model.reset(&self.sound);
                }
                self.settled = 0;
                said.extend(words);
            }
        }
        said.extend(self.look(false)?);
        Ok(said)
    }

    fn begin_anew(&mut self) {
        self.sound = self.with.model.create_stream();
        self.since = self.heard - self.recent.len();
        self.sound.accept_waveform(RATE, &self.recent);
    }

    /// What the model has written since the last sentence.
    fn look(&mut self, over: bool) -> Result<Vec<Words>> {
        let r = self.with.model.get_result(&self.sound).context("the speech model gave nothing")?;
        let (start, heard) = (self.since as f64 / RATE as f64 + r.start_time.unwrap_or(0.0) as f64, self.heard as f64 / RATE as f64);
        let times: Vec<f64> = r.timestamps.unwrap_or_default().iter().map(|t| start + *t as f64).collect();
        let (cuts, settled) = crate::sentences::cut(&r.text, &r.tokens, self.settled, over);
        self.settled = settled;
        let mut said = vec![];
        for s in cuts {
            let (start, end) = crate::sentences::span(&s, &times, self.until, heard);
            if s.settled {
                self.until = end;
            }
            said.push(Words { text: self.with.taiwan.convert(s.text), span: Span { start, end }, settled: s.settled });
        }
        Ok(said)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_characters_change_not_the_words() {
        let t = taiwan().unwrap();
        for (said, written) in [
            ("数据、对象、程序、支持、项目、软件、网络、视频、信息、质量、默认、鼠标", "數據、對象、程序、支持、項目、軟件、網絡、視頻、信息、質量、默認、鼠標"),
            ("里面的头发很干净，皇后在后面，为什么群众说着着急", "裡面的頭髮很乾淨，皇后在後面，為什麼群眾說著著急"),
            ("资料库用 PostgreSQL 3.5，A B test 跑 Node.js", "資料庫用 PostgreSQL 3.5，A B test 跑 Node.js"),
        ] {
            assert_eq!(t.convert(said), written);
        }
        // What is in Taiwan's characters already, with every term there is.
        for line in include_str!("../bench/windows/clips.tsv").lines().filter(|l| !l.starts_with('#')) {
            let text = line.split('\t').nth(2).unwrap();
            assert_eq!(t.convert(text), text);
        }
    }

    /// How long it takes to look at the whole model. The workflow has one.
    #[test]
    fn the_model_is_checked_in_no_time() {
        let Some(folder) = std::env::var_os("SPEECH_MODEL").map(PathBuf::from) else { return };
        for _ in 0..3 {
            let t = std::time::Instant::now();
            assert!(check(&folder).is_ok());
            let took = t.elapsed();
            println!("checking the model took {took:?}");
            assert!(took.as_secs() < 5, "{took:?}");
        }
    }
}
