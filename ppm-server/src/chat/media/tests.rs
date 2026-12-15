use super::*;

#[test]
fn sampling_preserves_seconds_until_capped_and_covers_both_ends() {
    let times = sample_times(35.413,40);
    assert_eq!(times.len(),36);
    for at in [8.0,18.0,30.0] {assert!(times.contains(&at));}
    let capped = sample_times(35.413,4);
    assert_eq!(capped.len(),4);
    assert_eq!(capped[0],0.0);
    assert!(capped[3]>35.0 && capped[3]<35.413);
    assert_eq!(sample_times(0.3,40),vec![0.0]);
}

#[test]
fn capability_requires_actual_selected_catalog_model() {
    let catalog=json!({"data":[{"model":"audio-model","inputModalities":["text","image","audio"]},{"model":"image-model","isDefault":true,"inputModalities":["image"]}]});
    assert!(model_audio(&catalog,"audio-model"));
    assert!(!model_audio(&catalog,"image-model"));
    assert!(!model_audio(&catalog,"unknown"));
    assert!(!model_audio(&catalog,""));
}

#[test]
fn attachment_paths_cannot_escape_uploads() {
    let home=tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join("uploads")).unwrap();
    let outside=home.path().join("secret.wav");
    std::fs::write(&outside,b"x").unwrap();
    assert!(source(home.path(),outside.to_str().unwrap()).is_err());
    let valid=home.path().join("uploads/voice.wav");
    std::fs::write(&valid,b"x").unwrap();
    assert!(source(home.path(),valid.to_str().unwrap()).is_ok());
}

/// Real decoder integration; run explicitly on the build Mac with ffmpeg installed.
#[tokio::test]
#[ignore = "requires ffmpeg and ffprobe"]
async fn real_video_splits_into_native_audio_and_timestamped_frames() {
    let home=tempfile::tempdir().unwrap();
    let uploads=home.path().join("uploads");std::fs::create_dir(&uploads).unwrap();
    let file=uploads.join("clip.mp4");
    let mut cmd=Command::new("ffmpeg");
    cmd.args(["-v","error","-f","lavfi","-i","color=c=red:s=64x64:d=2","-f","lavfi","-i","sine=frequency=440:duration=1","-af","apad","-t","2","-c:v","mpeg4","-c:a","aac"]).arg(&file);
    run(cmd).await.unwrap();
    let native=process::prepare(home.path(),&file,"ffmpeg","ffprobe",true,2).await.unwrap();
    assert_eq!(native.iter().filter(|x|x["type"]=="localAudio").count(),1);
    assert_eq!(native.iter().filter(|x|x["type"]=="localImage").count(),2);
    let fallback=process::prepare(home.path(),&file,"ffmpeg","ffprobe",false,1).await.unwrap();
    assert!(!fallback.iter().any(|x|x["type"]=="localAudio"));
    assert!(fallback[0]["text"].as_str().unwrap().contains("Frames only"));
}
