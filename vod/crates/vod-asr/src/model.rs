//! The loaded model on ONNX Runtime: one session per worker, so stretches of a recording are
//! recognised side by side. Each session gets its share of the CPU's threads; the threads do not
//! spin while idle, so workers waiting for audio leave the cores to the editor.

use crate::ctc::{Piece, Utterance, greedy, tag, token_text};
use crate::fbank::Fbank;
use crate::{AsrError, ModelInfo};
use ort::session::Session;
use ort::value::{Tensor, TensorElementType};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

struct SenseVoiceMeta {
    lfr_m: usize,
    lfr_n: usize,
    /// Added before scaling (the negated mean).
    shift: Vec<f32>,
    scale: Vec<f32>,
    languages: Vec<(&'static str, i32)>,
    with_itn: i32,
}

pub struct Recognizer {
    sessions: Vec<Mutex<Session>>,
    /// Where the next run starts looking for a free session.
    next: AtomicUsize,
    meta: SenseVoiceMeta,
    fbank: Fbank,
    tokens: Vec<String>,
    blank: usize,
    /// The model wants 64-bit lengths.
    long_lengths: bool,
    /// Input names in the model's order.
    inputs: Vec<String>,
    output: String,
    pub id: &'static str,
}

fn err(e: impl std::fmt::Display) -> AsrError {
    AsrError::Model(e.to_string())
}

/// One ONNX Runtime environment for the process.
fn environment() -> Result<&'static ort::environment::Environment, AsrError> {
    static ENV: OnceLock<Result<ort::environment::Environment, String>> = OnceLock::new();
    ENV.get_or_init(|| ort::init().with_name("vod-asr").build().map_err(|e| e.to_string())).as_ref().map_err(|e| AsrError::Model(e.clone()))
}

fn floats(session: &Session, key: &str) -> Result<Vec<f32>, AsrError> {
    let meta = session.metadata().map_err(err)?;
    let text = meta.custom(key).ok_or_else(|| AsrError::Model(format!("model metadata lacks `{key}`")))?;
    text.split(',').map(|v| v.trim().parse::<f32>().map_err(|_| AsrError::Model(format!("bad `{key}` in model metadata")))).collect()
}

fn int(session: &Session, key: &str, default: Option<i64>) -> Result<i64, AsrError> {
    let meta = session.metadata().map_err(err)?;
    match meta.custom(key) {
        Some(v) => v.trim().parse().map_err(|_| AsrError::Model(format!("bad `{key}` in model metadata"))),
        None => default.ok_or_else(|| AsrError::Model(format!("model metadata lacks `{key}`"))),
    }
}

fn read_tokens(path: &Path) -> Result<Vec<String>, AsrError> {
    let text = std::fs::read_to_string(path).map_err(|e| AsrError::Model(format!("{}: {e}", path.display())))?;
    let mut tokens = Vec::new();
    for line in text.lines() {
        let Some((sym, id)) = line.rsplit_once(' ') else { continue };
        let Ok(id) = id.trim().parse::<usize>() else { continue };
        if id >= tokens.len() {
            tokens.resize(id + 1, String::new());
        }
        tokens[id] = sym.to_string();
    }
    if tokens.is_empty() {
        return Err(AsrError::Model("tokens.txt is empty".into()));
    }
    Ok(tokens)
}

/// A CPU session on `threads` threads. The int8 model gains nothing on DirectML, and a graphics
/// driver fault there would take the whole application down hours into a recording.
fn open(model: &[u8], threads: usize) -> Result<Session, AsrError> {
    let builder = Session::builder(environment()?).map_err(err)?;
    let builder = builder.with_intra_threads(threads).map_err(err)?;
    let builder = builder.with_inter_threads(1).map_err(err)?;
    let mut builder = builder.with_intra_op_spinning(false).map_err(err)?;
    builder.commit_from_memory(model).map_err(err)
}

/// Workers that suit this computer: one per four hardware threads, at most three (each session
/// holds a few hundred megabytes).
pub fn default_workers() -> usize {
    let threads = std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get);
    (threads / 4).clamp(1, 3)
}

impl Recognizer {
    /// Load `model` from `models_dir` with a session for each of `workers` (at least one).
    pub fn load(models_dir: &Path, model: &ModelInfo, workers: usize) -> Result<Recognizer, AsrError> {
        if !model.installed(models_dir) {
            return Err(AsrError::NotInstalled(model.id.into()));
        }
        let dir = model.dir(models_dir);
        let path = dir.join(model.model_file);
        let bytes = std::fs::read(&path).map_err(|e| AsrError::Model(format!("{}: {e}", path.display())))?;
        let workers = workers.max(1);
        let threads = (std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get) / workers).max(1);
        let sessions = (0..workers).map(|_| open(&bytes, threads)).collect::<Result<Vec<_>, _>>()?;
        drop(bytes);
        let session = sessions.first().ok_or_else(|| AsrError::Model("no session".into()))?;
        let tokens = read_tokens(&dir.join("tokens.txt"))?;
        let long_lengths = session.inputs().get(1).and_then(|i| i.dtype().tensor_type()) == Some(TensorElementType::Int64);
        let inputs: Vec<String> = session.inputs().iter().map(|i| i.name().to_string()).collect();
        let output = session.outputs().first().map(|o| o.name().to_string()).ok_or_else(|| AsrError::Model("model has no outputs".into()))?;
        let lang = |k: &str| int(session, k, None).map(|v| v as i32);
        let meta = SenseVoiceMeta {
            lfr_m: int(session, "lfr_window_size", Some(7))? as usize,
            lfr_n: int(session, "lfr_window_shift", Some(6))? as usize,
            shift: floats(session, "neg_mean")?,
            scale: floats(session, "inv_stddev")?,
            languages: vec![
                ("auto", lang("lang_auto")?),
                ("zh", lang("lang_zh")?),
                ("en", lang("lang_en")?),
                ("yue", lang("lang_yue")?),
                ("ja", lang("lang_ja")?),
                ("ko", lang("lang_ko")?),
            ],
            with_itn: int(session, "with_itn", Some(14))? as i32,
        };
        let blank = int(session, "blank_id", Some(0))? as usize;
        Ok(Recognizer {
            sessions: sessions.into_iter().map(Mutex::new).collect(),
            next: AtomicUsize::new(0),
            meta,
            fbank: Fbank::new(80, 20.0),
            tokens,
            blank,
            long_lengths,
            inputs,
            output,
            id: model.id,
        })
    }

    /// How many stretches can be recognised at once.
    pub fn workers(&self) -> usize {
        self.sessions.len()
    }

    fn lengths(&self, n: usize) -> Result<ort::session::SessionInputValue<'static>, AsrError> {
        Ok(if self.long_lengths {
            Tensor::from_array((vec![1i64], vec![n as i64])).map_err(err)?.into()
        } else {
            Tensor::from_array((vec![1i64], vec![n as i32])).map_err(err)?.into()
        })
    }

    /// Recognise `audio` (16 kHz mono, at most a few tens of seconds). `language` is `auto` or a
    /// code the model knows (`zh`, `en`, `yue`, `ja`, `ko`).
    pub fn recognize(&self, audio: &[f32], language: &str) -> Result<Utterance, AsrError> {
        let (frames, feats) = self.fbank.compute(audio);
        if frames == 0 {
            return Ok(Utterance::default());
        }
        self.sense_voice(&self.meta, frames, self.fbank.bins(), &feats, language)
    }

    /// Run with `values` in the model's input order.
    fn run(&self, values: Vec<ort::session::SessionInputValue<'static>>) -> Result<(Vec<i64>, Vec<f32>), AsrError> {
        if values.len() != self.inputs.len() {
            return Err(AsrError::Model(format!("model takes {} inputs, expected {}", self.inputs.len(), values.len())));
        }
        let inputs: Vec<(String, ort::session::SessionInputValue<'static>)> = self.inputs.iter().cloned().zip(values).collect();
        let mut session = self.session();
        let outputs = session.run(inputs).map_err(err)?;
        let value = outputs.get(&self.output).ok_or_else(|| AsrError::Model("model returned no logits".into()))?;
        let (shape, data) = value.try_extract_tensor::<f32>().map_err(err)?;
        Ok((shape.to_vec(), data.to_vec()))
    }

    /// A free session, else the one this run is next in line for.
    fn session(&self) -> std::sync::MutexGuard<'_, Session> {
        let n = self.sessions.len().max(1);
        let start = self.next.fetch_add(1, Ordering::Relaxed);
        for k in 0..n {
            if let Some(Ok(guard)) = self.sessions.get((start + k) % n).map(Mutex::try_lock) {
                return guard;
            }
        }
        // every session is busy: wait for this run's own (sessions is never empty)
        let i = start % n;
        self.sessions[i].lock().unwrap_or_else(|e| e.into_inner())
    }

    fn decode(&self, shape: &[i64], logits: &[f32]) -> Vec<(usize, usize)> {
        let (frames, vocab) = match shape {
            [_, t, v] => (*t as usize, *v as usize),
            _ => return Vec::new(),
        };
        greedy(logits, frames, vocab, self.blank)
    }

    fn sense_voice(&self, m: &SenseVoiceMeta, frames: usize, bins: usize, feats: &[f32], language: &str) -> Result<Utterance, AsrError> {
        // low frame rate: stack lfr_m frames every lfr_n, the first frame repeated on the left
        let left = (m.lfr_m - 1) / 2;
        let out_frames = frames.div_ceil(m.lfr_n);
        let dim = bins * m.lfr_m;
        let mut x = Vec::with_capacity(out_frames * dim);
        for i in 0..out_frames {
            for k in 0..m.lfr_m {
                let src = (i * m.lfr_n + k).saturating_sub(left).min(frames - 1);
                x.extend_from_slice(&feats[src * bins..(src + 1) * bins]);
            }
        }
        if m.shift.len() == dim && m.scale.len() == dim {
            for row in x.chunks_mut(dim) {
                for ((v, s), c) in row.iter_mut().zip(&m.shift).zip(&m.scale) {
                    *v = (*v + s) * c;
                }
            }
        }
        let lang = m.languages.iter().find(|(code, _)| *code == language).or(m.languages.first()).map_or(0, |(_, id)| *id);
        let inputs = vec![
            Tensor::from_array((vec![1i64, out_frames as i64, dim as i64], x)).map_err(err)?.into(),
            self.lengths(out_frames)?,
            Tensor::from_array((vec![1i64], vec![lang])).map_err(err)?.into(),
            Tensor::from_array((vec![1i64], vec![m.with_itn])).map_err(err)?.into(),
        ];
        let (shape, logits) = self.run(inputs)?;
        let ids = self.decode(&shape, &logits);
        let mut u = Utterance::default();
        let frame_ms = (10 * m.lfr_n) as i64;
        for (n, (id, frame)) in ids.into_iter().enumerate() {
            let token = self.tokens.get(id).map_or("", String::as_str);
            if n < 4 && frame < 4 {
                let t = tag(token);
                match n {
                    0 => u.language = t.filter(|t| t != "nospeech"),
                    1 => u.emotion = t.filter(|t| !matches!(t.as_str(), "neutral" | "emo_unknown")),
                    2 => u.event = t.filter(|t| t != "speech"),
                    _ => {}
                }
                continue;
            }
            if let Some(text) = token_text(token) {
                u.pieces.push(Piece { text, ms: (frame.saturating_sub(4)) as i64 * frame_ms });
            }
        }
        Ok(u)
    }
}
