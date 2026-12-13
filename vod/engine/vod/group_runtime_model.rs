//! Model installation, device probing and command state for local group diarization.

use super::{Device, EXE, Result, Runtime, WorkDir, cancelled, candidates, discover, download_file, publish_model, verify_file, verify_runtime};
use super::{MODEL_BYTES, MODEL_FILE, MODEL_HASH, MODEL_RELEASE_PATH, PACKAGE, PACKAGE_BYTES, PACKAGE_HASH, RELEASE, REVISION, VERSION};
use super::{RUNTIME_SUPPORTED, install};
use crate::commands::{CommandSpec, bad};
use crate::{Job, JobKind, Session};
use filmcraft_export::{Progress, Report};
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use vod_store::Store;

const DEVICE_KEY: &str = Store::GROUP_DEVICE_SETTING;
const DEVICE: &str = "vod.group.model.device";
const DEVICE_PROBE_REQUIRED: &str = "Test the selected recognition GPU again before saving.";
const RUNTIME_KEY: &str = "group.model.runtime";
const MODEL_SOURCE: &str =
    "https://huggingface.co/nvidia/Nemotron-3-Diarization/blob/52a432672732425e4c19765b9fec9b5810e6f4ba/Nemotron-3-Diarization.q8_0.gguf";
const MODEL_LICENSE: &str = "https://openmdw.ai/license/1-1";
const RUNTIME_LICENSE: &str = "https://github.com/NVIDIA/NeMo-Speech.cpp/blob/abb0523d8c9cd47737ebf0f6cbe389e5537ff0f8/LICENSE";
const DOWNLOAD_JOB: &str = "Nemotron model download";
const IMPORT_JOB: &str = "Nemotron model import";
const RUNTIME_JOB: &str = "Nemotron runtime installation";
const INSTALL_RUNTIME: &str = "vod.group.model.runtime.install";
const INSTALLING: &str = "Installing the runtime…";
const PROBE_JOB: &str = "Nemotron runtime check";

const VERIFYING: &str = "Verifying recognition files…";
const DETECTING: &str = "Detecting Vulkan adapters…";
const TESTING: &str = "Testing Vulkan adapter…";

fn phase(progress: Option<&Progress>, message: &str) {
    if let Some(progress) = progress {
        *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = message.into();
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Configuration {
    root: PathBuf,
    exe: PathBuf,
    device: Option<String>,
}

fn setting(db: &Store, key: &str) -> Option<String> {
    db.setting(key).ok().flatten().and_then(|v| v.as_str().map(str::to_owned))
}

impl Configuration {
    fn read(db: &Store) -> Result<Self> {
        let root = super::super::asr::models_dir(db)?.join("nemotron-3");
        let exe = setting(db, RUNTIME_KEY).map(PathBuf::from).unwrap_or_else(|| root.join(PACKAGE).join("bin").join(EXE));
        Ok(Self { root, exe, device: setting(db, DEVICE_KEY) })
    }

    fn weights(&self) -> PathBuf {
        self.root.join(MODEL_FILE)
    }

    fn runtime(&self, device: Device) -> Runtime {
        Runtime { exe: self.exe.clone(), weights: self.weights(), dir: self.root.clone(), device }
    }
}

/// A package directory without its bin files is incomplete. An absent package needs installation.
fn runtime_exists(exe: &Path) -> bool {
    exe.parent().is_some_and(|bin| {
        bin.try_exists().unwrap_or(true)
            || (bin.file_name().is_some_and(|name| name.eq_ignore_ascii_case("bin"))
                && bin.parent().is_some_and(|package| package.try_exists().unwrap_or(true)))
    })
}

#[derive(Clone, Default)]
struct Snapshot {
    weight_check: Option<Result<()>>,
    runtime_check: Option<Result<()>>,
    device_error: Option<String>,
    devices: Vec<Device>,
    selected: Option<String>,
    verified: Option<Device>,
}

static CACHE: Mutex<Option<(Configuration, Snapshot)>> = Mutex::new(None);
// An OK can use this probe only for the same model, runtime and requested GPU. Normal recognition
// continues to use the saved configuration, even while a selection is being tested.
static DEVICE_PROBE: Mutex<Option<(Configuration, Snapshot)>> = Mutex::new(None);
// Downloads and staged-file checks run concurrently. Publishing files, applying settings and
// inspecting the installed pair are serialized so every snapshot describes a consistent setup.
static VERIFICATION: Mutex<()> = Mutex::new(());

fn verification() -> MutexGuard<'static, ()> {
    VERIFICATION.lock().unwrap_or_else(|e| e.into_inner())
}

fn remember(config: &Configuration, snapshot: Snapshot) {
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((config.clone(), snapshot));
}

fn forget(root: &Path) {
    for cache in [&CACHE, &DEVICE_PROBE] {
        let mut cached = cache.lock().unwrap_or_else(|e| e.into_inner());
        if cached.as_ref().is_some_and(|(key, _)| key.root == root) {
            *cached = None;
        }
    }
}

fn cached<T>(config: &Configuration, get: impl Fn(&Snapshot) -> T) -> Option<T> {
    [&CACHE, &DEVICE_PROBE]
        .into_iter()
        .find_map(|cache| cache.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|(key, _)| key == config).map(|(_, snapshot)| get(snapshot)))
}

pub(super) fn publish_runtime(root: &Path, progress: &Progress, publish: impl FnOnce() -> Result<()>) -> Result<()> {
    let _verification = verification();
    cancelled(Some(progress))?;
    forget(root);
    publish()
}

fn inspect(config: &Configuration, progress: Option<&Progress>) -> Result<Snapshot> {
    fs::create_dir_all(&config.root).map_err(|e| e.to_string())?;
    cancelled(progress)?;
    phase(progress, VERIFYING);
    let mut result = Snapshot {
        weight_check: config.weights().try_exists().unwrap_or(true).then(|| verify_file(&config.weights(), Some(MODEL_BYTES), MODEL_HASH, progress)),
        runtime_check: runtime_exists(&config.exe).then(|| verify_runtime(&config.exe, progress)),
        selected: config.device.clone(),
        ..Snapshot::default()
    };
    cancelled(progress)?;
    if !matches!(result.runtime_check, Some(Ok(()))) {
        return Ok(result);
    }
    phase(progress, DETECTING);
    result.devices = match discover(&config.exe, &config.root, progress) {
        Ok(devices) => devices,
        Err(error) => {
            cancelled(progress)?;
            result.device_error = Some(error);
            return Ok(result);
        }
    };
    let devices = match candidates(&result.devices, config.device.as_deref()) {
        Ok(devices) => devices,
        Err(error) => {
            result.device_error = Some(error);
            return Ok(result);
        }
    };
    if !matches!(result.weight_check, Some(Ok(()))) {
        return Ok(result);
    }
    for device in devices {
        phase(progress, TESTING);
        match config.runtime(device.clone()).test_device(progress) {
            Ok(()) => {
                result.selected = Some(device.key.clone());
                result.verified = Some(device);
                result.device_error = None;
                break;
            }
            Err(error) => {
                cancelled(progress)?;
                if let Some(record) = result.devices.iter_mut().find(|r| r.key == device.key) {
                    record.error = Some(error.clone());
                }
                result.device_error = Some(format!("{}: {error}", device.name));
            }
        }
    }
    Ok(result)
}

pub(super) fn prepare(s: &Session) -> Result<Runtime> {
    let _verification = verification();
    let db = s.vod_db()?;
    let config = Configuration::read(&db)?;
    let verified = cached(&config, |snapshot| snapshot.verified.clone()).flatten();
    if let Some(device) = verified {
        let files = verify_file(&config.weights(), Some(MODEL_BYTES), MODEL_HASH, None).and_then(|()| verify_runtime(&config.exe, None));
        if let Err(error) = files {
            forget(&config.root);
            return Err(error);
        }
        return Ok(config.runtime(device));
    }
    let snapshot = inspect(&config, None)?;
    remember(&config, snapshot.clone());
    if let Some(error) = snapshot
        .weight_check
        .as_ref()
        .and_then(|r| r.as_ref().err())
        .or_else(|| snapshot.runtime_check.as_ref().and_then(|r| r.as_ref().err()))
        .or(snapshot.device_error.as_ref())
    {
        return Err(error.clone());
    }
    if snapshot.weight_check.is_none() {
        return Err("The Nemotron model is not installed".into());
    }
    if snapshot.runtime_check.is_none() {
        return Err("The NeMo-Speech.cpp runtime is not installed".into());
    }
    let device = snapshot.verified.ok_or("A tested Vulkan adapter is required for group diarization")?;
    Ok(config.runtime(device))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lane {
    Weights,
    Runtime,
    Probe,
}

fn lane(label: &str) -> Option<Lane> {
    match label {
        DOWNLOAD_JOB | IMPORT_JOB => Some(Lane::Weights),
        RUNTIME_JOB => Some(Lane::Runtime),
        PROBE_JOB => Some(Lane::Probe),
        _ => None,
    }
}

fn active(s: &Session, wanted: Lane) -> Option<&Job> {
    s.jobs.iter().rev().find(|job| lane(&job.label) == Some(wanted) && !job.progress.finished.load(Acquire))
}

fn job_phase(job: Option<&Job>) -> String {
    job.map(|job| job.progress.status.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap_or_default()
}

fn status(s: &mut Session, _: &Value) -> crate::Result<Value> {
    let cmd = "vod.group.model.status";
    let probe = active(s, Lane::Probe);
    let weight_job = active(s, Lane::Weights);
    let runtime_job = active(s, Lane::Runtime).or(probe);
    let weight_phase = job_phase(weight_job);
    let runtime_phase = job_phase(runtime_job);
    let gpu_phase = [&runtime_phase, &weight_phase].into_iter().map(String::as_str).find(|phase| matches!(*phase, DETECTING | TESTING));
    let db = s.vod_db().map_err(|e| bad(cmd, e))?;
    let config = Configuration::read(&db);
    let (found, error) = match &config {
        Ok(config) => (cached(config, Snapshot::clone), None),
        Err(message) => (None, Some(message.clone())),
    };
    let weights = config.as_ref().ok().map(Configuration::weights);
    let weight_exists = weights.as_ref().is_some_and(|p| p.is_file());
    let exe = config.as_ref().ok().map(|config| &config.exe);
    let runtime_exists = exe.is_some_and(|exe| runtime_exists(exe));
    let weight_check = found.as_ref().and_then(|p| p.weight_check.as_ref());
    let runtime_check = found.as_ref().and_then(|p| p.runtime_check.as_ref());
    let weight_error = weight_check.and_then(|r| r.as_ref().err()).filter(|_| weight_exists && weight_job.is_none()).or(error.as_ref());
    let runtime_error = runtime_check.and_then(|r| r.as_ref().err()).filter(|_| runtime_exists && runtime_job.is_none()).or(error.as_ref());
    let state = |exists: bool, check: Option<&Result<()>>, job_status: Option<&'static str>| {
        if let Some(status) = job_status {
            return status;
        }
        if !exists {
            return "missing";
        }
        match check {
            Some(Ok(())) => "ready",
            Some(Err(_)) => "invalid",
            None => "unchecked",
        }
    };
    let fallback_device;
    let configured = match &config {
        Ok(config) => config.device.as_deref(),
        Err(_) => {
            fallback_device = setting(&db, DEVICE_KEY);
            fallback_device.as_deref()
        }
    };
    let selected = found.as_ref().and_then(|snapshot| snapshot.selected.as_deref()).or(configured);
    let verified = found.as_ref().and_then(|snapshot| snapshot.verified.as_ref());
    let device_error = found.as_ref().and_then(|snapshot| snapshot.device_error.as_ref());
    let weight_status = state(
        weight_exists,
        weight_check,
        weight_job.map(|job| match (weight_phase.is_empty(), job.label.as_str()) {
            (false, _) => "checking",
            (true, IMPORT_JOB) => "importing",
            _ => "downloading",
        }),
    );
    let runtime_status = if error.is_some() || !RUNTIME_SUPPORTED {
        "unavailable"
    } else {
        let job_status = runtime_job
            .map(|job| if job.label == RUNTIME_JOB && !matches!(runtime_phase.as_str(), VERIFYING | DETECTING | TESTING) { "installing" } else { "checking" });
        state(runtime_exists, runtime_check, job_status)
    };
    let gpu_status = if runtime_status == "unavailable" {
        "unavailable"
    } else if gpu_phase.is_some() {
        "checking"
    } else if runtime_status == "installing" || !runtime_exists || runtime_status == "invalid" {
        "waitingForRuntime"
    } else if runtime_job.is_some() {
        "unchecked"
    } else if weight_status == "missing" || weight_status == "invalid" || weight_job.is_some() {
        "waitingForModel"
    } else if device_error.is_some() {
        "unavailable"
    } else if verified.is_some() && weight_status == "ready" && runtime_status == "ready" {
        "ready"
    } else {
        "unchecked"
    };
    let devices: Vec<_> = found
        .iter()
        .flat_map(|p| &p.devices)
        .map(|device| {
            json!({
                "key": device.key, "backend": device.backend, "name": device.name, "type": device.kind,
                "memoryFree": device.memory_free, "memoryTotal": device.memory_total,
                "compatible": verified.is_some_and(|v| v.key == device.key), "error": device.error,
            })
        })
        .collect();
    Ok(json!({
        "weights": {
            "status": weight_status, "error": weight_error,
            "path": weights, "size": MODEL_BYTES, "sha256": MODEL_HASH, "source": MODEL_SOURCE,
            "license": "OpenMDW-1.1", "licenseUrl": MODEL_LICENSE, "job": weight_job.map(|j| j.id),
        },
        "runtime": {
            "status": runtime_status, "error": runtime_error,
            "phase": (runtime_phase == VERIFYING).then_some(runtime_phase.as_str()),
            "path": exe, "version": VERSION, "revision": REVISION, "sha256": PACKAGE_HASH, "source": RELEASE,
            "size": PACKAGE_BYTES, "license": "Apache-2.0", "licenseUrl": RUNTIME_LICENSE,
            "microsoftLicenseUrl": "https://visualstudio.microsoft.com/license-terms/vs2022-cruntime/", "job": runtime_job.map(|j| j.id),
        },
        "devices": devices, "configuredDevice": configured, "selectedDevice": selected,
        "probeJob": probe.map(|j| j.id),
        "gpu": { "status": gpu_status, "phase": gpu_phase, "error": device_error.filter(|_| gpu_status == "unavailable") },
        "ready": gpu_status == "ready",
    }))
}

fn available(s: &Session, cmd: &str, wanted: Lane) -> crate::Result<()> {
    let busy = active(s, Lane::Probe).is_some()
        || (wanted != Lane::Runtime && active(s, Lane::Weights).is_some())
        || (wanted != Lane::Weights && active(s, Lane::Runtime).is_some());
    if busy { Err(bad(cmd, "A Nemotron setup job is already running")) } else { Ok(()) }
}

fn job(s: &mut Session, cmd: &str, label: &'static str, task: impl FnOnce(&Progress) -> Result<()> + Send + 'static) -> crate::Result<Value> {
    available(s, cmd, lane(label).ok_or_else(|| bad(cmd, "Unknown Nemotron setup job"))?)?;
    let id = s.jobs.iter().map(|job| job.id).max().unwrap_or(0) + 1;
    let job = Job::new(id, label.into(), JobKind::Other);
    let progress = job.progress.clone();
    let result = job.result.clone();
    let worker = move || {
        let outcome = task(&progress);
        if let Err(error) = &outcome {
            *progress.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(error.clone());
        }
        *result.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome.map(|()| Report::default()));
        progress.finished.store(true, Release);
    };
    let worker = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), worker);
    std::thread::Builder::new().name("vod-nemotron-setup".into()).spawn(worker).map_err(|e| bad(cmd, e.to_string()))?;
    s.jobs.push(job);
    Ok(json!({"job": id}))
}

fn check(config: &Configuration, progress: &Progress) -> Result<()> {
    let snapshot = inspect(config, Some(progress))?;
    cancelled(Some(progress))?;
    remember(config, snapshot);
    Ok(())
}

fn check_current(db: &Store, progress: &Progress) -> Result<()> {
    phase(Some(progress), VERIFYING);
    let _verification = verification();
    check(&Configuration::read(db)?, progress)
}

fn recheck(s: &mut Session, _: &Value) -> crate::Result<Value> {
    let cmd = "vod.group.model.recheck";
    let db = s.vod_db().map_err(|e| bad(cmd, e))?;
    job(s, cmd, PROBE_JOB, move |p| check_current(&db, p))
}

const RUNTIME_FOLDER_ERROR: &str = "Choose the extracted NeMo-Speech.cpp runtime folder containing bin/nemo-speech.exe.";

fn choose_runtime_path(path: &Path) -> Option<PathBuf> {
    if path.file_name().is_some_and(|name| name.eq_ignore_ascii_case(EXE)) && path.is_file() {
        return Some(path.to_owned());
    }
    let in_bin = path.join("bin").join(EXE);
    if in_bin.is_file() {
        return Some(in_bin);
    }
    let beside = path.join(EXE);
    beside.is_file().then_some(beside)
}

fn runtime(s: &mut Session, p: &Value) -> crate::Result<Value> {
    let cmd = "vod.group.model.runtime";
    let db = s.vod_db().map_err(|e| bad(cmd, e))?;
    let Some(value) = p.get("path").filter(|value| !value.is_null()) else {
        let mut config = Configuration::read(&db).map_err(|e| bad(cmd, e))?;
        config.exe = config.root.join(PACKAGE).join("bin").join(EXE);
        return job(s, cmd, PROBE_JOB, move |progress| {
            let _verification = verification();
            let snapshot = inspect(&config, Some(progress))?;
            cancelled(Some(progress))?;
            db.set_setting(RUNTIME_KEY, &Value::Null).map_err(|e| e.to_string())?;
            remember(&config, snapshot);
            Ok(())
        });
    };
    let path = value.as_str().filter(|path| !path.trim().is_empty()).map(Path::new).ok_or_else(|| bad(cmd, RUNTIME_FOLDER_ERROR))?;
    if !path.is_absolute() {
        return Err(bad(cmd, "The NeMo-Speech.cpp release path must be absolute"));
    }
    let exe = choose_runtime_path(path).ok_or_else(|| bad(cmd, RUNTIME_FOLDER_ERROR))?;
    let mut config = Configuration::read(&db).map_err(|e| bad(cmd, e))?;
    config.exe = exe;
    job(s, cmd, PROBE_JOB, move |progress| {
        let _verification = verification();
        let snapshot = inspect(&config, Some(progress))?;
        snapshot.runtime_check.as_ref().ok_or(RUNTIME_FOLDER_ERROR)?.as_ref().map_err(String::clone)?;
        cancelled(Some(progress))?;
        db.set_setting(RUNTIME_KEY, &json!(config.exe)).map_err(|e| e.to_string())?;
        remember(&config, snapshot);
        Ok(())
    })
}

fn install_runtime(s: &mut Session, p: &Value) -> crate::Result<Value> {
    if !RUNTIME_SUPPORTED {
        return Err(bad(INSTALL_RUNTIME, "The pinned Vulkan release requires Windows x86-64"));
    }
    if p["acceptMicrosoftLicense"] != true {
        return Err(bad(INSTALL_RUNTIME, "Accept the Microsoft Visual C++ runtime license to install the bundled runtime"));
    }
    let db = s.vod_db().map_err(|e| bad(INSTALL_RUNTIME, e))?;
    let before = Configuration::read(&db).map_err(|e| bad(INSTALL_RUNTIME, e))?;
    job(s, INSTALL_RUNTIME, RUNTIME_JOB, move |progress| {
        phase(Some(progress), INSTALLING);
        install::install(&before.root, progress)?;
        let _verification = verification();
        cancelled(Some(progress))?;
        if Configuration::read(&db)? != before {
            return Err("The recognition setup changed during installation. Check the current runtime folder".into());
        }
        let config = Configuration { exe: before.root.join(PACKAGE).join("bin").join(EXE), ..before };
        let snapshot = inspect(&config, Some(progress))?;
        cancelled(Some(progress))?;
        db.set_setting(RUNTIME_KEY, &Value::Null).map_err(|e| e.to_string())?;
        remember(&config, snapshot);
        Ok(())
    })
}

fn device(s: &mut Session, p: &Value) -> crate::Result<Value> {
    available(s, DEVICE, Lane::Probe)?;
    let db = s.vod_db().map_err(|e| bad(DEVICE, e))?;
    let mut config = Configuration::read(&db).map_err(|e| bad(DEVICE, e))?;
    let key = p["key"].as_str().filter(|key| !key.is_empty());
    if p["validate"] == true {
        config.device = key.map(str::to_owned);
        let probe = DEVICE_PROBE.lock().unwrap_or_else(|e| e.into_inner());
        if probe.as_ref().is_none_or(|(checked, _)| checked != &config) {
            return Err(bad(DEVICE, DEVICE_PROBE_REQUIRED));
        }
        return Ok(json!({}));
    }
    if let Some(key) = key
        && cached(&config, |snapshot| snapshot.devices.iter().any(|device| device.key == key)) != Some(true)
    {
        return Err(bad(DEVICE, "Choose an adapter from the current Vulkan device list"));
    }
    config.device = key.map(str::to_owned);
    job(s, DEVICE, PROBE_JOB, move |progress| {
        let _verification = verification();
        let snapshot = inspect(&config, Some(progress))?;
        cancelled(Some(progress))?;
        if snapshot.verified.is_none() {
            let reason = snapshot
                .device_error
                .or_else(|| snapshot.weight_check.and_then(std::result::Result::err))
                .or_else(|| snapshot.runtime_check.and_then(std::result::Result::err));
            return Err(reason.unwrap_or_else(|| "Verify the recognition model and runtime before testing a GPU.".into()));
        }
        *DEVICE_PROBE.lock().unwrap_or_else(|e| e.into_inner()) = Some((config, snapshot));
        Ok(())
    })
}

fn stage(config: &Configuration, progress: &Progress, fetch: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
    cancelled(Some(progress))?;
    fs::create_dir_all(&config.root).map_err(|e| e.to_string())?;
    let work = WorkDir::new(&config.root)?;
    let path = work.join(MODEL_FILE);
    let mut output = OpenOptions::new().write(true).create_new(true).open(&path).map_err(|e| e.to_string())?;
    progress.total.store(MODEL_BYTES, Relaxed);
    progress.done.store(0, Relaxed);
    fetch(&mut output)?;
    cancelled(Some(progress))?;
    output.sync_all().map_err(|e| e.to_string())?;
    drop(output);
    phase(Some(progress), VERIFYING);
    verify_file(&path, Some(MODEL_BYTES), MODEL_HASH, Some(progress))?;
    let _verification = verification();
    cancelled(Some(progress))?;
    publish_model(&path, config.weights())?;
    forget(&config.root);
    Ok(())
}

fn copy_model(mut source: File, output: &mut File, progress: &Progress) -> Result<()> {
    let mut buffer = vec![0; 128 * 1024];
    let mut bytes = 0;
    loop {
        cancelled(Some(progress))?;
        let n = source.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        bytes += n as u64;
        if bytes > MODEL_BYTES {
            return Err("The Nemotron model exceeds the expected file size".into());
        }
        output.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
        progress.done.store(bytes, Relaxed);
    }
    Ok(())
}

fn import(s: &mut Session, p: &Value) -> crate::Result<Value> {
    let cmd = "vod.group.model.import";
    let path =
        p["path"].as_str().map(PathBuf::from).filter(|path| path.is_absolute()).ok_or_else(|| bad(cmd, "Choose an absolute path to the Q8_0 GGUF file"))?;
    let db = s.vod_db().map_err(|e| bad(cmd, e))?;
    let config = Configuration::read(&db).map_err(|e| bad(cmd, e))?;
    job(s, cmd, IMPORT_JOB, move |progress| {
        stage(&config, progress, |file| {
            let source = File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            copy_model(source, file, progress)
        })?;
        check_current(&db, progress)
    })
}

fn download(s: &mut Session, p: &Value) -> crate::Result<Value> {
    let cmd = "vod.group.model.download";
    let db = s.vod_db().map_err(|e| bad(cmd, e))?;
    let config = Configuration::read(&db).map_err(|e| bad(cmd, e))?;
    let mirror = p["mirror"].as_bool().unwrap_or(true);
    job(s, cmd, DOWNLOAD_JOB, move |progress| {
        let client = vod_asr::http_download::model_client(Duration::from_secs(15), Duration::from_secs(600)).map_err(|e| e.to_string())?;
        let official = format!("https://huggingface.co/{MODEL_RELEASE_PATH}");
        let domestic = "https://www.modelscope.cn/models/nv-community/Nemotron-3-Diarization/resolve/c84cb4607c00aed484a7f97723f52811196d75ac/Nemotron-3-Diarization.q8_0.gguf";
        let hugging_face = ("Hugging Face", official.as_str(), false);
        let modelscope = ("ModelScope", domestic, true);
        let [preferred, alternate] = if mirror { [modelscope, hugging_face] } else { [hugging_face, modelscope] };
        let attempt = |(source, url, serial)| {
            cancelled(Some(progress))?;
            phase(Some(progress), "");
            stage(&config, progress, |file| download_file(&client, url, MODEL_BYTES, file, progress, serial)).map_err(|error| format!("{source}: {error}"))
        };
        let Err(first) = attempt(preferred) else { return check_current(&db, progress) };
        if let Err(second) = attempt(alternate) {
            cancelled(Some(progress))?;
            return Err(format!("{first}; {second}"));
        }
        check_current(&db, progress)
    })
}

pub(super) fn commands() -> Vec<CommandSpec> {
    use super::super::spec;
    vec![
        spec("vod.group.model.status", "Group Recognition Model Status", "{}", status, false),
        spec("vod.group.model.download", "Download Group Recognition Model", r#"{"mirror":bool?}"#, download, false),
        spec("vod.group.model.import", "Import Group Recognition Model", r#"{"path":str}"#, import, false),
        spec("vod.group.model.runtime", "Choose Group Recognition Runtime", r#"{"path":str?}"#, runtime, false),
        spec(INSTALL_RUNTIME, "Install Group Recognition Runtime", r#"{"acceptMicrosoftLicense":bool}"#, install_runtime, false),
        spec(DEVICE, "Test Group Recognition Device", r#"{"key":str?,"validate":bool?}"#, device, false),
        spec("vod.group.model.recheck", "Recheck Group Recognition Runtime", "{}", recheck, false),
    ]
}
