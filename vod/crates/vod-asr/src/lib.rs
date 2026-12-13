//! Local speech recognition for VOD Scout.
//!
//! - [`catalogue`]: the downloadable model, pinned by revision and SHA-256: SenseVoice-Small
//!   (int8), light enough for any computer, strong on Chinese, and it tags laughter, applause and
//!   emotion. Weights are never bundled.
//! - [`Recognizer`]: the loaded model on ONNX Runtime, on the CPU, with a session per worker so
//!   stretches of a recording are recognised in parallel.
//! - [`segment`]: cuts long audio into speech regions the models take in one pass.
//! - [`lines`]: turns recognised pieces into subtitle lines.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

mod ctc;
mod fbank;
pub mod http_download;
mod model;
pub mod segment;

pub use ctc::{Line, Piece, Utterance, lines};
pub use model::{Recognizer, default_workers};

use craft_asr::transcribe::models::ModelFile;
use craft_asr::{Consent, ModelManifest, Transport, TransportError, download_with};
use reqwest::blocking::Client;
use serde::Serialize;
use std::cell::{Cell, RefCell};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Every model takes 16 kHz mono samples in −1..1.
pub const SAMPLE_RATE: usize = 16_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AsrError {
    NotInstalled(String),
    Model(String),
    Cancelled,
}

impl std::fmt::Display for AsrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AsrError::NotInstalled(id) => write!(f, "the speech model `{id}` is not downloaded"),
            AsrError::Model(e) => write!(f, "speech model: {e}"),
            AsrError::Cancelled => write!(f, "cancelled"),
        }
    }
}

impl std::error::Error for AsrError {}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: &'static str,
    pub name: &'static str,
    /// Folder under the models directory.
    pub folder: &'static str,
    pub model_file: &'static str,
    pub license: &'static str,
    pub license_url: &'static str,
    pub source: &'static str,
    #[serde(skip)]
    revision: &'static str,
    #[serde(skip)]
    pub files: &'static [ModelFile],
    #[serde(skip)]
    pub mirror: &'static [ModelFile],
}

impl ModelInfo {
    pub fn size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
    pub fn dir(&self, models_dir: &Path) -> PathBuf {
        models_dir.join(self.folder)
    }
    /// Every file is present with its pinned size (the downloader checked the hash).
    pub fn installed(&self, models_dir: &Path) -> bool {
        let dir = self.dir(models_dir);
        self.files.iter().all(|f| std::fs::metadata(dir.join(f.name)).is_ok_and(|m| m.len() == f.size))
    }
}

const SV_REPO: &str = "csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17";

macro_rules! sense_voice_files {
    ($base:literal) => {
        [
            ModelFile {
                name: "model.int8.onnx",
                url: concat!($base, "/model.int8.onnx"),
                sha256: "c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51",
                size: 239_233_841,
            },
            ModelFile {
                name: "tokens.txt",
                url: concat!($base, "/tokens.txt"),
                sha256: "f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc",
                size: 315_894,
            },
        ]
    };
}

const SV_FILES: [ModelFile; 2] =
    sense_voice_files!("https://huggingface.co/csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17/resolve/2365baeacb507f821a0c8120fcee3d484dba7a07");
const SV_MIRROR: [ModelFile; 2] = sense_voice_files!(
    "https://www.modelscope.cn/models/pengzhendong/sherpa-onnx-sense-voice-zh-en-ja-ko-yue/resolve/73eca47697f980daa3d16112404174b6b950b514"
);

const CATALOGUE: [ModelInfo; 1] = [ModelInfo {
    id: "sense-voice-int8",
    name: "SenseVoice Small",
    folder: "sense-voice",
    model_file: "model.int8.onnx",
    license: "FunASR Model License",
    license_url: "https://github.com/modelscope/FunASR/blob/main/MODEL_LICENSE",
    source: SV_REPO,
    revision: "2365baeacb507f821a0c8120fcee3d484dba7a07",
    files: &SV_FILES,
    mirror: &SV_MIRROR,
}];

pub fn catalogue() -> &'static [ModelInfo] {
    &CATALOGUE
}

pub fn find(id: &str) -> Option<&'static ModelInfo> {
    CATALOGUE.iter().find(|m| m.id == id)
}

/// The model in use unless the settings name another one.
pub fn recommended() -> &'static ModelInfo {
    &CATALOGUE[0]
}

/// Download the missing files of `model` into `models_dir`, each checked against its pinned
/// SHA-256 and size before it is renamed into place; `mirror` uses ModelScope instead of
/// huggingface.co. `progress(done, total, file)` returns `false` to cancel.
pub fn download(model: &ModelInfo, models_dir: &Path, mirror: bool, progress: &mut dyn FnMut(u64, u64, &str) -> bool) -> Result<(), String> {
    let manifest = ModelManifest {
        id: model.id.into(),
        name: model.name.into(),
        repo: model.source.into(),
        revision: model.revision.into(),
        license: model.license.into(),
        source_url: format!("https://huggingface.co/{}", model.source),
        files: model.files.iter().map(|f| craft_asr::ModelFile { name: f.name.into(), url: f.url.into(), sha256: f.sha256.into(), bytes: f.size }).collect(),
    };
    let mut consent = Consent::new();
    consent.accept(&manifest).map_err(|e| e.to_string())?;
    let total = model.size();
    if !progress(0, total, model.model_file) {
        return Err("stopped".into());
    }
    let dir = model.dir(models_dir);
    let transport = DownloadTransfer {
        http: http_download::model_client(Duration::from_secs(20), Duration::from_secs(60)).map_err(|e| e.to_string())?,
        files: model.files,
        mirror: if mirror { model.mirror } else { &[] },
        dir: &dir,
        total,
        verified: Cell::new(0),
        progress: RefCell::new(progress),
        stopped: Cell::new(false),
    };
    let result = download_with(&consent, &manifest, &dir, &transport, &mut |done, _| transport.verified.set(done));
    if transport.stopped.get() {
        return Err("stopped".into());
    }
    result.map_err(|e| e.to_string())?;
    transport.progress.into_inner()(total, total, model.model_file);
    Ok(())
}

type DownloadProgress<'a> = &'a mut dyn FnMut(u64, u64, &str) -> bool;

struct DownloadTransfer<'a> {
    http: Client,
    files: &'a [ModelFile],
    mirror: &'a [ModelFile],
    dir: &'a Path,
    total: u64,
    verified: Cell<u64>,
    progress: RefCell<DownloadProgress<'a>>,
    stopped: Cell<bool>,
}

impl Transport for DownloadTransfer<'_> {
    fn fetch(&self, url: &str, sink: &mut dyn Write) -> Result<(), TransportError> {
        let file = self.files.iter().find(|f| f.url == url).ok_or_else(|| TransportError::new("unknown model file"))?;
        let mirror = self.mirror.iter().find(|f| f.name == file.name);
        let done = self.verified.get();
        let mut progress = self.progress.borrow_mut();
        let mut report = |received| {
            let keep_going = progress(done + received, self.total, file.name);
            self.stopped.set(!keep_going);
            keep_going
        };
        if let Some(mirror) = mirror {
            http_download::stream_into(&self.http, mirror.url, file.size, sink, &mut report)
        } else {
            http_download::download_into(&self.http, url, file.size, self.dir, sink, &mut report)
        }
        .map_err(|e| TransportError::new(format!("{}: {e}", file.name)))
    }
}
