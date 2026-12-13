//! Installation of the pinned NVIDIA runtime without publishing a partial package.

use super::{EXE, PACKAGE, PACKAGE_BYTES, PACKAGE_HASH, Result, WorkDir, cancelled, verify_runtime};
use filmcraft_export::Progress;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path};

static ARCHIVE: &[u8; PACKAGE_BYTES as usize] = include_bytes!("../../.build/runtime/nemo-speech.zip");
const LICENSE_DIR: &str = "share/licenses/nemo-speech";
const MICROSOFT_LICENSE: &str = "Microsoft-Visual-Cpp-Runtime-LICENSE.txt";

pub(super) fn install(root: &Path, progress: &Progress) -> Result<()> {
    cancelled(Some(progress))?;
    let package = root.join(PACKAGE);
    if verify_runtime(&package.join("bin").join(EXE), Some(progress)).is_ok()
        && ["LICENSE", "NOTICE", "THIRD_PARTY_NOTICES.md", MICROSOFT_LICENSE].iter().all(|name| package.join(LICENSE_DIR).join(name).is_file())
    {
        return Ok(());
    }
    install_archive(root, progress, ARCHIVE)
}

fn install_archive(root: &Path, progress: &Progress, archive: &[u8]) -> Result<()> {
    verify_archive(archive, progress)?;
    fs::create_dir_all(root).map_err(|e| e.to_string())?;
    let work = WorkDir::new(root)?;
    extract(archive, &work.0, progress)?;
    let package = work.join(PACKAGE);
    verify_runtime(&package.join("bin").join(EXE), Some(progress))?;
    fs::write(package.join(LICENSE_DIR).join(MICROSOFT_LICENSE), include_str!("../../Microsoft-Visual-Cpp-Runtime-LICENSE.txt")).map_err(|e| e.to_string())?;
    super::model::publish_runtime(root, progress, || publish(&package, &root.join(PACKAGE), work.0.with_extension("previous")))
}

fn verify_archive(archive: &[u8], progress: &Progress) -> Result<()> {
    if archive.len() as u64 != PACKAGE_BYTES {
        return Err("The runtime archive has an unexpected size".into());
    }
    let mut digest = Sha256::new();
    for chunk in archive.chunks(128 * 1024) {
        cancelled(Some(progress))?;
        digest.update(chunk);
    }
    if format!("{:x}", digest.finalize()) != PACKAGE_HASH {
        return Err("The runtime archive failed SHA-256 verification".into());
    }
    Ok(())
}

fn extract(source: &[u8], target: &Path, progress: &Progress) -> Result<()> {
    let mut archive = zip::ZipArchive::new(Cursor::new(source)).map_err(|e| e.to_string())?;
    let mut buffer = vec![0; 128 * 1024];
    for i in 0..archive.len() {
        cancelled(Some(progress))?;
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let path = entry.enclosed_name().ok_or("The runtime archive contains an unsafe path")?;
        let mut components = path.components();
        if components.next() != Some(Component::Normal(PACKAGE.as_ref())) || !components.all(|part| matches!(part, Component::Normal(_))) || entry.is_symlink()
        {
            return Err("The runtime archive contains an unsafe entry".into());
        }
        let path = target.join(path);
        if entry.is_dir() {
            fs::create_dir_all(path).map_err(|e| e.to_string())?;
            continue;
        }
        let parent = path.parent().ok_or("The runtime archive contains an unsafe entry")?;
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let mut output = OpenOptions::new().write(true).create_new(true).open(path).map_err(|e| e.to_string())?;
        loop {
            cancelled(Some(progress))?;
            let n = entry.read(&mut buffer).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            output.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn publish(staged: &Path, target: &Path, previous: std::path::PathBuf) -> Result<()> {
    let replacing = match fs::rename(target, &previous) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.to_string()),
    };
    if let Err(error) = fs::rename(staged, target) {
        if replacing && let Err(restore) = fs::rename(&previous, target) {
            return Err(format!(
                "Could not install the runtime ({error}) or restore the previous package ({restore}). The previous package is at {}",
                previous.display()
            ));
        }
        return Err(error.to_string());
    }
    if replacing && fs::remove_dir_all(&previous).is_err() {
        let _ = fs::remove_file(previous);
    }
    Ok(())
}
