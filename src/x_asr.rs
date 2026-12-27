//! The speech model on Windows: X-ASR (Chinese, English, and both in one
//! sentence), run by sherpa-onnx in this process. local.rs is what is around
//! it. Which files it takes, and from where, is in bench/windows/README.md.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use ferrous_opencc::{OpenCC, config::BuiltinConfig};
use sherpa_onnx::{OnlineRecognizer, OnlineRecognizerConfig, OnlineStream};

use crate::local::{Local, Model, Stream, Words};
use crate::{Engine, Lang, Result, Span, Why};

const RATE: i32 = 48000;
/// The model's files and their sizes. sherpa-onnx takes half a list of tokens
/// for a whole one, and may end the app over others.
const FILES: [(&str, u64); 4] = [("tokens.txt", 58806), ("encoder.int8.onnx", 155278641), ("decoder.onnx", 11309084), ("joiner.int8.onnx", 2581422)];
/// So many seconds without a word end a sentence that has no full stop. The
/// microphone's sentences then wait another second for the echo.
const PAUSE: f32 = 0.7;
/// Talk without any pause or full stop is cut after so many seconds.
const LONGEST: f32 = 30.0;
/// The model writes a word down only once it has heard a bit more.
const TAIL: usize = RATE as usize;
/// About how long the sound of a token is; the model only tells its start.
const TOKEN: f64 = 0.2;

/// The model on this computer. It is looked for in the folder `speech-model`
/// beside the app's own program, and never fetched: without it a side says
/// [`Why::NoModel`].
pub fn local() -> Arc<dyn Engine> {
    let beside = std::env::current_exe().ok().and_then(|p| p.canonicalize().ok()).map(|p| p.with_file_name("speech-model"));
    Local::new(move || load(beside.as_deref().ok_or(Why::NoModel)?))
}

/// The same with the model in this folder.
pub fn local_from(folder: impl Into<PathBuf>) -> Arc<dyn Engine> {
    let folder = folder.into();
    Local::new(move || load(&folder))
}

fn load(folder: &Path) -> Result<Arc<dyn Model>, Why> {
    let whole = || Why::Failed(format!("the speech model in {} is incomplete, or another one", folder.display()));
    let mut paths = vec![];
    for (name, size) in FILES {
        let path = folder.join(name);
        let there = std::fs::metadata(&path).ok().filter(|m| m.is_file()).ok_or(Why::NoModel)?;
        if there.len() != size {
            return Err(whole());
        }
        // sherpa-onnx takes UTF-8.
        paths.push(Some(path.to_str().ok_or_else(|| Why::Failed("the speech model's folder has a name that can't be read".into()))?.to_string()));
    }
    let mut c = OnlineRecognizerConfig::default();
    let m = &mut c.model_config;
    [m.tokens, m.transducer.encoder, m.transducer.decoder, m.transducer.joiner] = paths.try_into().map_err(|_| whole())?;
    c.model_config.num_threads = 2;
    // What it has written it never takes back: `Talk` relies on it.
    c.decoding_method = Some("greedy_search".into());
    c.enable_endpoint = true;
    c.rule1_min_trailing_silence = 2.4;
    c.rule2_min_trailing_silence = PAUSE;
    c.rule3_min_utterance_length = LONGEST;
    let model = OnlineRecognizer::create(&c).ok_or_else(whole)?;
    // It writes the characters of mainland China.
    let taiwan = OpenCC::from_config(BuiltinConfig::S2twp).map_err(|e| Why::Failed(format!("the characters of Taiwan: {e}")))?;
    Ok(Arc::new(XAsr(Arc::new(Loaded { model, taiwan }))))
}

struct Loaded {
    model: OnlineRecognizer,
    taiwan: OpenCC,
}

struct XAsr(Arc<Loaded>);

impl Model for XAsr {
    /// It hears by itself which language it is.
    fn stream(&self, _: Lang) -> Result<Box<dyn Stream>> {
        Ok(Box::new(Talk { sound: self.0.model.create_stream(), with: self.0.clone(), settled: 0, heard: 0 }))
    }
}

struct Talk {
    sound: OnlineStream,
    with: Arc<Loaded>,
    /// Bytes of the model's present text that are settled already.
    settled: usize,
    /// Samples so far.
    heard: usize,
}

impl Stream for Talk {
    fn hear(&mut self, samples: &[f32]) -> Result<Vec<Words>> {
        self.heard += samples.len();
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
                said.extend(self.look(true)?);
                with.model.reset(&self.sound);
                self.settled = 0;
            }
        }
        said.extend(self.look(false)?);
        Ok(said)
    }

    /// What the model has written since the last sentence.
    fn look(&mut self, over: bool) -> Result<Vec<Words>> {
        let r = self.with.model.get_result(&self.sound).context("the speech model gave nothing")?;
        let (start, heard) = (r.start_time.unwrap_or(0.0) as f64, self.heard as f64 / RATE as f64);
        let times: Vec<f64> = r.timestamps.unwrap_or_default().iter().map(|t| start + *t as f64).collect();
        let (cuts, settled) = crate::sentences::cut(&r.text, &r.tokens, self.settled, over);
        self.settled = settled;
        Ok(cuts
            .into_iter()
            .map(|s| {
                let at = |i: usize| times.get(i).or(times.last()).copied().unwrap_or(start);
                let from = at(s.tokens.start).min(heard);
                let to = (at(s.tokens.end.max(1) - 1) + TOKEN).min(heard).max(from);
                Words { text: self.with.taiwan.convert(s.text), span: Span { start: from, end: to }, settled: s.settled }
            })
            .collect())
    }
}
