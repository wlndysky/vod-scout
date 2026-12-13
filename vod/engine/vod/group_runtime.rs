//! Local Nemotron diarization using the pinned Windows Vulkan release.

use filmcraft_export::Progress;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, File, Metadata};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant, SystemTime};

#[path = "group_runtime_install.rs"]
mod install;
#[path = "group_runtime_model.rs"]
mod model;

pub(super) fn commands() -> Vec<crate::commands::CommandSpec> {
    model::commands()
}

pub(super) fn prepare(s: &crate::Session) -> Result<Runtime> {
    model::prepare(s)
}

include!("../../.build/runtime/pin.rs");
const RUNTIME_SUPPORTED: bool = cfg!(all(windows, target_arch = "x86_64"));
const MODEL_HASH: &str = "08456d9e22cd9a323c0364d98375f3746d6e68507ebb705cd46438c534c7a3a1";
const PRESET: &str = "v3-offline";
const EXE: &str = "nemo-speech.exe";
const MODEL_FILE: &str = "Nemotron-3-Diarization.q8_0.gguf";
const MODEL_BYTES: u64 = 107_012_128;
const MODEL_REVISION: &str = "52a432672732425e4c19765b9fec9b5810e6f4ba";
const MODEL_RELEASE_PATH: &str = "nvidia/Nemotron-3-Diarization/resolve/52a432672732425e4c19765b9fec9b5810e6f4ba/Nemotron-3-Diarization.q8_0.gguf";

// SHA-256 of the bin files in the release ZIP, including distributed Microsoft runtimes.
const BINARIES: &[(&str, &str)] = &[
    ("concrt140.dll", "2405355f0a58067b258f8df33c327e3a3d716eaac5a3a5aebb757842d85bd376"),
    ("ggml-base.dll", "e562f4a876e9a5f7fb4be2b7a4643c10d9722aeeeb9d50617a9ff55775236d86"),
    ("ggml-cpu.dll", "746e1fd9be940eff0e5c8cfac25ef776d0b8dcc940163322c473271d68b49920"),
    ("ggml-vulkan.dll", "42a7f1022906af101ea48e7ba09929d05524006fe975c7cd6f1f5d99702fedac"),
    ("ggml.dll", "80fd10215614900e10d27088ca8d9fa3fdf764f5bae728eec8d75b4ce087114c"),
    ("llama-common.dll", "a3a9b903f0bdfa893dfc3fb2f1d721d3f84b4687dba859423c954037601b8a66"),
    ("llama.dll", "01207570fa0eaa1d3412023bcddbcc32b4af45e289b84410fe06acde367c1d4e"),
    ("msvcp140.dll", "0f885b509a685d2bbfa652fed26b5fb31d88fbdab0a978c641d1c7b8aa460aa9"),
    ("msvcp140_1.dll", "bfad5aef4c63a669e3c140655cdfdf395b6c979b400a447bd5dcb65ed8826c3d"),
    ("msvcp140_2.dll", "3ea06f0ee098b4823cb79599df3780e7f23cce52c19aac31d2a0d47efe33a5e9"),
    ("msvcp140_atomic_wait.dll", "640b2aefced484d0368eea5bdd06addd0658a3a70a49256e560d6923b404a479"),
    ("msvcp140_codecvt_ids.dll", "f2069a52880ec885ee7f0511186100eb7fada0411a2b4948fafea7735b878a18"),
    (EXE, "f2b71b531a9b639ebb80e7e6009769bd363baf0a2905c16afd5019cd3a5d3c29"),
    ("nemo_speech_asr.dll", "99d77e340256ccf1e31a718378c0213508a2174c884e145bae17658db33ad395"),
    ("nemo_speech_asr_c.dll", "2163b60b7c432196fb17ad4a315f03ebb3d649890d2b5433f643c3c1910ea4cd"),
    ("nemo_speech_nmt.dll", "13b14071e92d218bcea731295e180659facc935e178f19dd309951ff2d192d0b"),
    ("nemo_speech_nmt_c.dll", "c118f454550b83544f639af2eead0f7088e9a06a38f44f0318ff6ef5ade21c23"),
    ("nemo_speech_speechlm.dll", "efb60e12f93476dd7e19bde8d23a8d7e7ef7963739717e4ec38266e001f8d201"),
    ("nemo_speech_tts.dll", "d054b34818126a8350793a02bd6da6fbaaef220e2d78f36d4e3b221b9c757c63"),
    ("vcomp140.dll", "55aba23cdcd6484fbb06f4155b8ca75adfce7a881f10afd0c49457165e677164"),
    ("vcruntime140.dll", "d5e4d9a3e835fa679450145d6a7d94e36573a509317111904d9b3712c30d9066"),
    ("vcruntime140_1.dll", "1f2d41c4aa5db0bc33ebf7b66d72943a817d7ce6cbe880502a9403823633093f"),
];

type Result<T, E = String> = std::result::Result<T, E>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: SystemTime,
    created: SystemTime,
}

impl FileStamp {
    fn new(meta: &Metadata) -> Option<Self> {
        Some(Self { len: meta.len(), modified: meta.modified().ok()?, created: meta.created().ok()? })
    }
}

struct VerifiedFile {
    path: PathBuf,
    stamp: FileStamp,
    hash: &'static str,
}

static VERIFIED_FILES: Mutex<Vec<VerifiedFile>> = Mutex::new(Vec::new());

fn verify_file(path: &Path, size: Option<u64>, hash: &'static str, progress: Option<&Progress>) -> Result<()> {
    cancelled(progress)?;
    let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || size.is_some_and(|size| meta.len() != size) {
        return Err(format!("Unexpected size or file type for {}", path.display()));
    }
    let stamp = FileStamp::new(&meta);
    if let Some(stamp) = &stamp
        && VERIFIED_FILES.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|entry| entry.path == path && &entry.stamp == stamp && entry.hash == hash)
    {
        return Ok(());
    }
    let mut digest = Sha256::new();
    let mut buffer = [0; 32 * 1024];
    loop {
        cancelled(progress)?;
        let n = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    if format!("{:x}", digest.finalize()) != hash {
        return Err(format!("SHA-256 mismatch for {}", path.display()));
    }
    if let Some(stamp) = stamp {
        let mut files = VERIFIED_FILES.lock().unwrap_or_else(|e| e.into_inner());
        files.retain(|entry| entry.path != path);
        files.push(VerifiedFile { path: path.into(), stamp, hash });
    }
    Ok(())
}

fn publish_model(staged: &Path, destination: PathBuf) -> Result<()> {
    fs::rename(staged, &destination).map_err(|e| e.to_string())?;
    // The verified stamp follows the file after rename. A changed stamp still triggers rehashing.
    let mut files = VERIFIED_FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.retain(|entry| entry.path != destination);
    if let Some(entry) = files.iter_mut().find(|entry| entry.path == staged) {
        entry.path = destination;
    }
    Ok(())
}

fn verify_runtime(exe: &Path, progress: Option<&Progress>) -> Result<()> {
    if !RUNTIME_SUPPORTED {
        return Err("The pinned Vulkan release requires Windows x86-64".into());
    }
    let bin = exe.parent().ok_or("Missing NeMo-Speech.cpp bin directory")?;
    for (name, hash) in BINARIES {
        verify_file(&bin.join(name), None, hash, progress)?;
    }
    Ok(())
}

#[derive(Clone, Debug)]
struct Device {
    key: String,
    backend: String,
    name: String,
    kind: String,
    memory_free: Option<u64>,
    memory_total: Option<u64>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct Doctor {
    version: String,
    accelerator_available: bool,
    accelerator_compiled: bool,
    driver_runtime_compatible: bool,
    features: Features,
    devices: Vec<DoctorDevice>,
}

#[derive(Deserialize)]
struct Features {
    backend_vulkan: bool,
    diarization: bool,
}

#[derive(Deserialize)]
struct DoctorDevice {
    index: u32,
    name: String,
    description: String,
    #[serde(rename = "type")]
    kind: String,
    memory_free: Option<u64>,
    memory_total: Option<u64>,
}

fn devices_from_doctor(doctor: Doctor) -> Result<Vec<Device>> {
    if doctor.version != VERSION || !doctor.accelerator_compiled || !doctor.features.backend_vulkan || !doctor.features.diarization {
        return Err("NeMo-Speech.cpp does not expose the pinned Vulkan diarization capability".into());
    }
    if !doctor.accelerator_available || !doctor.driver_runtime_compatible {
        return Err("NeMo-Speech.cpp could not initialize a compatible Vulkan driver".into());
    }
    let mut devices: Vec<Device> = doctor
        .devices
        .into_iter()
        .filter_map(|found| {
            // The release's Vulkan device names encode the Vulkan ordinal. Doctor's index is the
            // registry ordinal. They coincide in the pinned Vulkan-only build and are checked here.
            let ordinal = found.name.strip_prefix("Vulkan")?.parse::<u32>().ok()?;
            let error = if ordinal != found.index {
                Some("The runtime reported inconsistent Vulkan adapter ordinals".into())
            } else if found.kind != "gpu" && found.kind != "integrated-gpu" {
                Some("The runtime did not report this adapter as a Vulkan GPU".into())
            } else {
                None
            };
            Some(Device {
                key: format!("vulkan:{}:{}", found.kind, found.description),
                backend: format!("vulkan:{ordinal}"),
                name: found.description,
                kind: found.kind,
                memory_free: found.memory_free,
                memory_total: found.memory_total,
                error,
            })
        })
        .collect();
    let mut duplicates = Vec::new();
    for (i, device) in devices.iter().enumerate() {
        if devices.iter().skip(i + 1).any(|other| other.key == device.key || other.backend == device.backend) {
            duplicates.push((device.key.clone(), device.backend.clone()));
        }
    }
    for device in &mut devices {
        if duplicates.iter().any(|(key, backend)| *key == device.key || *backend == device.backend) {
            device.error = Some("The Vulkan adapter identity is ambiguous".into());
        }
    }
    Ok(devices)
}

fn selected_device<'a>(devices: &'a [Device], key: &str) -> Result<&'a Device> {
    let device = devices.iter().find(|d| d.key == key).ok_or("The selected Vulkan adapter is no longer available")?;
    if let Some(error) = &device.error {
        return Err(error.clone());
    }
    Ok(device)
}

fn candidates(devices: &[Device], selected: Option<&str>) -> Result<Vec<Device>> {
    if let Some(selected) = selected {
        return Ok(vec![selected_device(devices, selected)?.clone()]);
    }
    let mut discrete: Vec<_> = devices.iter().filter(|d| d.kind == "gpu" && d.error.is_none()).cloned().collect();
    discrete.sort_by(|a, b| b.memory_total.cmp(&a.memory_total).then_with(|| a.key.cmp(&b.key)));
    if discrete.is_empty() {
        return Err("No compatible discrete Vulkan GPU found. Choose an available adapter to test it explicitly".into());
    }
    Ok(discrete)
}

struct WorkDir(PathBuf);

impl WorkDir {
    fn new(root: &Path) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let seq = NEXT.fetch_add(1, Relaxed);
        let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_err(|e| e.to_string())?.as_nanos();
        let dir = root.join(format!(".nemo-{}-{nanos}-{seq}", std::process::id()));
        fs::create_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Self(dir))
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn ascii_model_alias(weights: &Path) -> Result<Option<WorkDir>> {
    let ascii = |path: &Path| path.to_str().is_some_and(str::is_ascii);
    if ascii(weights) {
        return Ok(None);
    }
    // The pinned CLI opens the GGUF using UTF-8 bytes from Windows' ANSI argv.
    // A hard link supplies an unambiguous ASCII filename without copying the model.
    let temp = std::env::temp_dir();
    for parent in weights.ancestors().skip(1).chain(std::iter::once(temp.as_path())).filter(|path| ascii(path)) {
        if let Ok(work) = WorkDir::new(parent)
            && fs::hard_link(weights, work.join(MODEL_FILE)).is_ok()
        {
            return Ok(Some(work));
        }
    }
    Err("This NeMo-Speech.cpp release needs an ASCII model path. Choose a speech-model folder with an ASCII path or a writable ASCII parent on the same drive"
        .into())
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn cancelled(progress: Option<&Progress>) -> Result<()> {
    if progress.is_some_and(|p| p.cancel.load(Relaxed)) { Err("Cancelled".into()) } else { Ok(()) }
}

fn download_file(client: &reqwest::blocking::Client, url: &str, bytes: u64, output: &mut File, progress: &Progress, serial: bool) -> Result<()> {
    use vod_asr::http_download;
    let transfer = if serial { http_download::download_file_serial } else { http_download::download_file };
    let result = transfer(client, url, bytes, output, &mut |done| {
        progress.done.store(done, Relaxed);
        !progress.cancel.load(Relaxed)
    });
    cancelled(Some(progress))?;
    result.map_err(|e| e.to_string())
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path).and_then(|f| f.take(limit + 1).read_to_end(&mut bytes)).map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.len() as u64 > limit {
        return Err(format!("NeMo-Speech.cpp result exceeded {limit} bytes"));
    }
    Ok(bytes)
}

fn execute(
    exe: &Path,
    work: &WorkDir,
    arguments: &[&std::ffi::OsStr],
    progress: Option<&Progress>,
    timeout: Option<(Duration, &'static str)>,
) -> Result<PathBuf> {
    cancelled(progress)?;
    let stdout = work.join("stdout.txt");
    let stderr = work.join("stderr.txt");
    let mut command = Command::new(exe);
    command
        .args(arguments)
        .current_dir(exe.parent().ok_or("Missing runtime directory")?)
        .stdin(Stdio::null())
        .stdout(File::create(&stdout).map_err(|e| e.to_string())?)
        .stderr(File::create(&stderr).map_err(|e| e.to_string())?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = Running(command.spawn().map_err(|e| format!("Starting NeMo-Speech.cpp: {e}"))?);
    let start = Instant::now();
    loop {
        cancelled(progress)?;
        if let Some(status) = child.0.try_wait().map_err(|e| e.to_string())? {
            if status.success() {
                return Ok(stdout);
            }
            let mut detail = String::new();
            if let Ok(file) = File::open(stderr) {
                let mut bytes = Vec::new();
                let _ = file.take(4096).read_to_end(&mut bytes);
                detail = String::from_utf8_lossy(&bytes).trim().to_owned();
            }
            return Err(format!("NeMo-Speech.cpp exited with {status}: {detail}"));
        }
        if let Some((limit, error)) = timeout
            && start.elapsed() >= limit
        {
            return Err(error.into());
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn discover(exe: &Path, dir: &Path, progress: Option<&Progress>) -> Result<Vec<Device>> {
    let work = WorkDir::new(dir)?;
    let timeout = (Duration::from_secs(15), "Vulkan adapter detection timed out after 15 seconds");
    let stdout = execute(exe, &work, &["doctor".as_ref(), "--json".as_ref()], progress, Some(timeout))?;
    let bytes = read_bounded(&stdout, 128 * 1024)?;
    let doctor = serde_json::from_slice(&bytes).map_err(|e| format!("Invalid NeMo-Speech.cpp device report: {e}"))?;
    devices_from_doctor(doctor)
}

/// The pinned offline V3 model subsamples centered 10 ms mel frames by eight.
/// The CLI ends active segments at the end of the last model frame. The Vulkan
/// frontend includes one extra sample in its frame-count calculation.
pub(super) fn is_padded_end(end_ms: i64, duration_samples: i64) -> bool {
    const FRAME_MS: i64 = 80;
    const FRAME_SAMPLES: i64 = FRAME_MS * (super::asr::RATE as i64 / 1000);
    let last_frame_end = |samples| (samples / FRAME_SAMPLES + 1) * FRAME_MS;
    // The CLI also refines speech boundaries on the 10 ms mel grid. Its last
    // partial hop can end before the corresponding 80 ms encoder boundary.
    let hop_samples = FRAME_SAMPLES / 8;
    let mel_end = (duration_samples / hop_samples + 1) * 10;
    end_ms == mel_end || end_ms == last_frame_end(duration_samples) || end_ms == last_frame_end(duration_samples + 1)
}

#[derive(Debug)]
pub(super) struct Turn {
    pub start_ms: i64,
    pub end_ms: i64,
    pub label: String,
}

#[derive(Deserialize)]
struct Intervals {
    segments: Vec<Segment>,
}

#[derive(Deserialize)]
struct Segment {
    start: f64,
    end: f64,
    speaker: u32,
}

fn intervals(bytes: &[u8]) -> Result<Vec<Turn>> {
    let report: Intervals = serde_json::from_slice(bytes).map_err(|e| format!("Invalid NeMo-Speech.cpp interval output: {e}"))?;
    let mut turns = Vec::with_capacity(report.segments.len());
    for segment in report.segments {
        let time_ms = |time: f64| (time * 1000.0).round();
        let start = time_ms(segment.start);
        let end = time_ms(segment.end);
        if segment.start < 0.0 || !start.is_finite() || !end.is_finite() || end <= start || end >= i64::MAX as f64 || segment.speaker == 0 {
            return Err("Invalid NeMo-Speech.cpp speaker interval".into());
        }
        turns.push(Turn { start_ms: start as i64, end_ms: end as i64, label: format!("{:02}", segment.speaker) });
    }
    Ok(turns)
}

pub(super) struct Runtime {
    exe: PathBuf,
    weights: PathBuf,
    dir: PathBuf,
    device: Device,
}

impl Runtime {
    pub(super) fn recipe(&self) -> Value {
        json!({
            "model": "nemotron-3-diarization-q8_0", "model_sha256": MODEL_HASH,
            "model_revision": MODEL_REVISION, "runtime": "NeMo-Speech.cpp", "runtime_version": VERSION,
            "runtime_revision": REVISION, "runtime_sha256": PACKAGE_HASH, "preset": PRESET,
            "backend": "vulkan", "device": self.device.key,
        })
    }

    pub(super) fn diarize(&self, wav: &Path, progress: &Progress) -> Result<Vec<Turn>> {
        let wav = std::path::absolute(wav).map_err(|e| e.to_string())?;
        if !wav.is_file() {
            return Err("The input WAV could not be opened".into());
        }
        // The adapter identity is stable across checks, but the Vulkan ordinal may have changed.
        let devices = discover(&self.exe, &self.dir, Some(progress))?;
        let device = selected_device(&devices, &self.device.key)?;
        self.run(&wav, &device.backend, Some(progress), None)
    }

    fn run(&self, wav: &Path, backend: &str, progress: Option<&Progress>, timeout: Option<(Duration, &'static str)>) -> Result<Vec<Turn>> {
        cancelled(progress)?;
        let alias = ascii_model_alias(&self.weights)?;
        let aliased_weights = alias.as_ref().map(|dir| dir.join(MODEL_FILE));
        let weights = aliased_weights.as_deref().unwrap_or(&self.weights);
        let work = WorkDir::new(&self.dir)?;
        let output = work.join("intervals.json");
        execute(
            &self.exe,
            &work,
            &[
                "diarize".as_ref(),
                wav.as_os_str(),
                "--model".as_ref(),
                weights.as_os_str(),
                "--device".as_ref(),
                backend.as_ref(),
                "--preset".as_ref(),
                PRESET.as_ref(),
                "--format".as_ref(),
                "json".as_ref(),
                "--output".as_ref(),
                output.as_os_str(),
            ],
            progress,
            timeout,
        )?;
        cancelled(progress)?;
        let turns = intervals(&read_bounded(&output, 64 * 1024 * 1024)?)?;
        cancelled(progress)?;
        Ok(turns)
    }

    fn test_device(&self, progress: Option<&Progress>) -> Result<()> {
        let work = WorkDir::new(&self.dir)?;
        let wav = work.join("probe.wav");
        let mut file = File::create(&wav).map_err(|e| e.to_string())?;
        // A one-second local mono PCM WAV exercises the pinned model and requested adapter.
        const PCM_BYTES: u32 = 32_000;
        file.write_all(b"RIFF")
            .and_then(|_| file.write_all(&(36 + PCM_BYTES).to_le_bytes()))
            .and_then(|_| file.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data"))
            .and_then(|_| file.write_all(&PCM_BYTES.to_le_bytes()))
            .and_then(|_| file.set_len(44 + u64::from(PCM_BYTES)))
            .map_err(|e| e.to_string())?;
        drop(file);
        let timeout = (Duration::from_secs(30), "Vulkan adapter test timed out after 30 seconds");
        self.run(&wav, &self.device.backend, progress, Some(timeout)).map(|_| ())
    }
}
