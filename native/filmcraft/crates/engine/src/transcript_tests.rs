use std::sync::Arc;

use serde_json::json;

use crate::Session;
use filmcraft_project::{ItemId, Transcript, Word};
use filmcraft_speech::FixedTranscriber;
use filmcraft_time::Tick;

/// The demo project with a fake transcriber whose transcript fits the first A1 clip's media:
/// "Hello um world." (Speaker 1), a 1.2 s pause, "Second speaker here." (Speaker 2).
fn session() -> (Session, ItemId, Tick) {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    let a = &q.audio_tracks[0].items[0];
    let (item, sin) = (a.item, a.source_in);
    let sec = |x: f64| sin + Tick::from_seconds_f64(x);
    let mut t = Transcript { language: "en".into(), ..Default::default() };
    for (text, a, b, sp) in
        [("Hello", 0.2, 0.5, 0), ("um", 0.6, 0.9, 0), ("world.", 1.0, 1.4, 0), ("Second", 2.6, 3.0, 1), ("speaker", 3.0, 3.5, 1), ("here.", 3.5, 4.0, 1)]
    {
        let mut w = Word::new(text, sec(a), sec(b));
        w.speaker = Some(sp);
        t.words.push(w);
    }
    t.normalize();
    s.transcriber = Some(Arc::new(FixedTranscriber { transcript: t, id: "fixed".into() }));
    let start = a_start(&s);
    (s, item, start)
}

fn a_start(s: &Session) -> Tick {
    s.active_sequence().unwrap().audio_tracks[0].items[0].start
}

fn words(s: &mut Session) -> Vec<String> {
    let r = s.execute("transcript.inspect", json!({})).unwrap();
    r["words"].as_array().unwrap().iter().map(|w| w["text"].as_str().unwrap().to_string()).collect()
}

#[test]
fn generate_inspect_search_and_rename() {
    let (mut s, item, start) = session();
    assert!(s.execute("transcript.select", json!({"from": 0})).is_err(), "disabled before transcribing");
    let r = s.execute("transcript.generate", json!({"items": [item.0]})).unwrap();
    assert_eq!(r["items"][0]["words"], 6, "{r}");
    assert_eq!(r["items"][0]["source"], "fixed");
    assert_eq!(s.project.transcripts[&item].words.len(), 6);

    let r = s.execute("transcript.inspect", json!({})).unwrap();
    assert_eq!(words(&mut s), ["Hello", "um", "world.", "Second", "speaker", "here."]);
    assert_eq!(r["words"][0]["start"].as_i64().unwrap(), (start + Tick::from_seconds_f64(0.2)).0, "mapped to sequence time");
    assert_eq!(r["paragraphs"].as_array().unwrap().len(), 2, "speaker change splits paragraphs: {}", r["paragraphs"]);
    assert_eq!(r["speakers"], json!(["Speaker 1", "Speaker 2"]));

    let r = s.execute("transcript.search", json!({"query": "second spea"})).unwrap();
    assert_eq!(r["matches"], json!([{"from": 3, "to": 4, "start": r["matches"][0]["start"], "end": r["matches"][0]["end"]}]));

    s.execute("transcript.renameSpeaker", json!({"speaker": "Speaker 2", "name": "Ann"})).unwrap();
    let r = s.execute("transcript.inspect", json!({})).unwrap();
    assert_eq!(r["words"][3]["speaker"], "Ann");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.transcripts[&item].speakers[1].name, "Speaker 2");
    s.execute("transcript.renameSpeaker", json!({"speaker": 0, "item": item.0, "name": "Bo"})).unwrap();
    assert_eq!(s.project.transcripts[&item].speakers[0].name, "Bo");
    assert!(s.execute("transcript.renameSpeaker", json!({"speaker": "Nobody", "name": "X"})).is_err());

    // transcribing is one undo step
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.transcripts.is_empty());
}

#[test]
fn select_extract_and_lift_by_words() {
    let (mut s, item, _) = session();
    s.execute("transcript.generate", json!({"items": [item.0]})).unwrap();
    let rate = s.sequence_rate();
    let before = s.active_sequence().unwrap().duration();

    let r = s.execute("transcript.select", json!({"from": 3, "to": 5})).unwrap();
    let (a, b) = (Tick(r["start"].as_i64().unwrap()), Tick(r["end"].as_i64().unwrap()));
    let q = s.active_sequence().unwrap();
    assert_eq!(q.mark_in, Some(a));
    assert_eq!(q.mark_out, Some(b - rate.frame_duration()), "Out is the last frame inside");
    assert_eq!(rate.snap(a), a, "frame aligned");
    assert_eq!(s.playhead(), a);

    // Extract "um": the sequence gets shorter by the word's frames and the word is gone
    let r = s.execute("transcript.extract", json!({"from": 1})).unwrap();
    let cut = Tick(r["end"].as_i64().unwrap()) - Tick(r["start"].as_i64().unwrap());
    assert!(cut > Tick::ZERO);
    assert_eq!(s.active_sequence().unwrap().duration(), before - cut);
    assert!(!words(&mut s).contains(&"um".to_string()), "{:?}", words(&mut s));
    s.active_sequence().unwrap().check().unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.active_sequence().unwrap().duration(), before);

    // Lift leaves a gap: same duration, word gone
    s.execute("transcript.lift", json!({"from": 1, "to": 1})).unwrap();
    assert_eq!(s.active_sequence().unwrap().duration(), before);
    assert_eq!(words(&mut s), ["Hello", "world.", "Second", "speaker", "here."]);
    assert!(s.execute("transcript.extract", json!({"from": 99})).is_err());
}

#[test]
fn remove_fillers_pauses_and_create_captions() {
    let (mut s, item, _) = session();
    s.execute("transcript.generate", json!({"items": [item.0]})).unwrap();
    let before = s.active_sequence().unwrap().duration();
    let r = s.execute("transcript.removeFillers", json!({})).unwrap();
    assert_eq!(r["removed"], 1, "{r}");
    assert!(!words(&mut s).contains(&"um".to_string()));
    let r = s.execute("transcript.removePauses", json!({"minSeconds": 1.0, "keepSeconds": 0.1})).unwrap();
    assert_eq!(r["removed"], 1, "{r}");
    let after = s.active_sequence().unwrap().duration();
    assert!(after < before - Tick::from_seconds_f64(1.0), "the pause and the filler are gone");
    assert_eq!(words(&mut s).len(), 5);
    s.active_sequence().unwrap().check().unwrap();

    let r = s.execute("transcript.createCaptions", json!({"maxChars": 32})).unwrap();
    assert_eq!(r["captions"], 2, "one caption per speaker: {r}");
    let q = s.active_sequence().unwrap();
    let tr = &q.caption_tracks[0];
    assert_eq!(tr.captions[0].text, "Hello world.");
    assert_eq!(tr.captions[1].speaker.as_deref(), Some("Speaker 2"));
    q.check().unwrap();
}

#[test]
fn set_delete_and_models() {
    let (mut s, item, _) = session();
    let t = json!({"language": "en", "words": [
        {"text": "b", "start": 2000, "end": 3000, "speaker": 1},
        {"text": "a", "start": 0, "end": 1000},
    ]});
    let r = s.execute("transcript.set", json!({"item": item.0, "transcript": t})).unwrap();
    assert_eq!(r["words"], 2);
    let tr = &s.project.transcripts[&item];
    assert_eq!(tr.words[0].text, "a", "normalized: sorted");
    assert_eq!(tr.speakers.len(), 2, "missing speaker labels added");
    assert_eq!(tr.source, "imported");
    assert!(s.execute("transcript.set", json!({"item": 999_999, "transcript": {}})).is_err());
    assert!(s.execute("transcript.set", json!({"item": item.0, "transcript": {"words": 3}})).is_err());

    // survives save/load
    let bytes = filmcraft_format::encode(&s.project, true);
    let back = filmcraft_format::decode(&bytes).unwrap();
    assert_eq!(back.project.transcripts[&item].words.len(), 2);

    s.execute("transcript.delete", json!({"items": [item.0]})).unwrap();
    assert!(s.project.transcripts.is_empty());
    assert!(s.execute("transcript.delete", json!({})).is_err());

    let m = s.execute("transcript.models", json!({})).unwrap();
    assert_eq!(m["available"], filmcraft_speech::available());
    assert!(m["models"].as_array().unwrap().iter().any(|x| x["id"] == "whisper-base"));
}

#[test]
fn generate_without_a_transcriber() {
    let (mut s, item, _) = session();
    s.transcriber = None;
    let e = s.execute("transcript.generate", json!({"items": [item.0], "model": "nope"})).unwrap_err().to_string();
    // a build without speech-to-text says that first: the command is disabled (#97)
    let why = if filmcraft_speech::available() { "unknown speech model" } else { "not available in this build" };
    assert!(e.contains(why), "{e}");
    if !filmcraft_speech::available() {
        assert!(!s.is_enabled("sequence.transcribe"), "Transcribe Sequence follows transcript.generate");
        let e = s.execute("transcript.generate", json!({"items": [item.0]})).unwrap_err().to_string();
        assert!(e.contains("whisper") && e.contains("not available"), "{e}");
        #[cfg(not(feature = "speech-download"))]
        assert!(s.execute("transcript.downloadModel", json!({})).unwrap_err().to_string().contains("not available"));
    }
    // defaults to the media of the open sequence's audio clips
    s.transcriber = Some(Arc::new(FixedTranscriber { transcript: Transcript::default(), id: "empty".into() }));
    assert!(s.is_enabled("sequence.transcribe"), "an installed recogniser enables Transcribe Sequence");
    let r = s.execute("transcript.generate", json!({})).unwrap();
    assert!(r["items"].as_array().unwrap().len() >= 2, "{r}");
}

#[cfg(windows)]
#[test]
fn windows_local_model_paths() {
    use std::time::{Duration, Instant};
    use std::{path::PathBuf, process::Command};

    // Each child has its own environment and OnceLock, without touching the live user profile.
    const MODE: &str = "VOD_SCOUT_MODEL_PATH_TEST_MODE";
    const ROOT: &str = "VOD_SCOUT_MODEL_PATH_TEST_ROOT";
    let Ok(mode) = std::env::var(MODE) else {
        let temp = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let portable = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
        let portable_exe = portable.path().join("model-paths.exe");
        std::fs::hard_link(&exe, &portable_exe).unwrap();
        std::fs::write(portable.path().join(crate::autosave::PORTABLE_MARKER), "").unwrap();
        for mode in ["default", "env", "hosted", "portable", "missing-appdata"] {
            let appdata = temp.path().join(mode);
            let executable = if mode == "portable" { &portable_exe } else { &exe };
            let output = Command::new(executable)
                .args(["--exact", "transcript_tests::windows_local_model_paths", "--nocapture"])
                .env(MODE, mode)
                .env(ROOT, &appdata)
                .env("APPDATA", if mode == "missing-appdata" { PathBuf::new() } else { appdata.clone() })
                .env("FILMCRAFT_DATA_DIR", if matches!(mode, "env" | "hosted") { appdata.join("explicit") } else { PathBuf::new() })
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains("1 passed"), "{mode}: {stdout}\n{}", String::from_utf8_lossy(&output.stderr));
        }
        return;
    };

    let appdata = PathBuf::from(std::env::var_os(ROOT).unwrap());
    let legacy_data = appdata.join("FilmCraft");
    let legacy_models = legacy_data.join("models");
    let (data, models) = match mode.as_str() {
        "default" => (Some(legacy_data), Some(appdata.join("VOD Scout").join("models"))),
        "env" => (Some(appdata.join("explicit")), Some(appdata.join("explicit").join("models"))),
        "hosted" => {
            let hosted = appdata.join("launcher-profile");
            crate::autosave::set_data_dir_override(hosted.clone()).unwrap();
            (Some(hosted.clone()), Some(hosted.join("models")))
        }
        "missing-appdata" => (None, None),
        "portable" => {
            let data = std::env::current_exe().unwrap().parent().unwrap().join("data");
            (Some(data.clone()), Some(data.join("models")))
        }
        _ => panic!("unexpected test mode: {mode}"),
    };
    assert_eq!(crate::autosave::default_data_dir(), data);

    // A size-matching local voice file makes the package's missing bytes differ without weights.
    use filmcraft_tts::catalog;
    let file = &catalog::FILES[0];
    let put_voice_file = |root: &std::path::Path| {
        let dir = catalog::package_dir(root);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::File::create(dir.join(file.name)).unwrap().set_len(file.size).unwrap();
    };
    if mode == "default" {
        put_voice_file(&legacy_models);
    }

    let (mut s, item, _) = session();
    s.transcriber = None;
    s.execute("prefs.set", json!({"key": "mediaAnalysis.whisperModel", "value": "whisper-tiny"})).unwrap();
    let catalogue = s.execute("transcript.models", json!({})).unwrap();
    assert_eq!(catalogue["dir"], json!(models.as_ref().map(|p| p.to_string_lossy())));

    if cfg!(feature = "whisper") {
        let error = s.execute("transcript.generate", json!({"items": [item.0]})).unwrap_err().to_string();
        let expected = models.as_ref().map_or_else(
            || "no data directory for speech models".into(),
            |dir| format!("the speech model `whisper-tiny` is not downloaded in {}", dir.display()),
        );
        assert!(error.contains(&expected), "{error}");
        let job_id = s.execute("transcript.generateSource", json!({"item": item.0})).unwrap()["job"].as_u64().unwrap();
        let job = s.jobs.iter().find(|j| j.id == job_id).unwrap().clone();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !job.progress.finished.load(std::sync::atomic::Ordering::Relaxed) {
            crate::transcript::poll_source(&mut s);
            assert!(Instant::now() < deadline, "source transcription job did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
        let result = job.result.lock().unwrap();
        assert_eq!(result.as_ref().unwrap().as_ref().unwrap_err(), &expected);
    }
    assert_eq!(s.execute("tts.voices", json!({})).unwrap()["package"]["missingBytes"], json!(catalog::size()));
    if let Some(models) = models {
        assert!(!models.exists(), "checks must not create the models folder");
        put_voice_file(&models);
        assert_eq!(s.execute("tts.voices", json!({})).unwrap()["package"]["missingBytes"], json!(catalog::size() - file.size));
    }
    if mode == "default" {
        assert_eq!(std::fs::metadata(catalog::package_dir(&legacy_models).join(file.name)).unwrap().len(), file.size);
    } else {
        assert!(!legacy_models.exists());
    }
}
