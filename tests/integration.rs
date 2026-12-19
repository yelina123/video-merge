//! 集成测试：用小型合成素材验证扫描规则与端到端流水线（不依赖真实 DJI 素材）。

use dji_video_merge::pipeline::{self, Msg, RunOptions};
use dji_video_merge::scan::{build_manifest, parse_dji_name};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::Duration;

fn run(cmd: &str, args: &[&str]) {
    let out = Command::new(cmd).args(args).output().unwrap();
    assert!(out.status.success(), "{} failed: {}", cmd, String::from_utf8_lossy(&out.stderr));
}

fn make_video(path: &Path, seconds: f64) {
    let dur = format!("{}", seconds);
    run("ffmpeg", &[
        "-y", "-hide_banner", "-loglevel", "error",
        "-f", "lavfi", "-i", &format!("testsrc=duration={}:size=320x180:rate=30000/1001", dur),
        "-c:v", "libopenh264", "-b:v", "400k", "-pix_fmt", "yuv420p",
        path.to_str().unwrap(),
    ]);
}

fn make_wav(path: &Path) {
    run("ffmpeg", &[
        "-y", "-hide_banner", "-loglevel", "error",
        "-f", "lavfi", "-i", "sine=frequency=440:duration=1",
        "-ac", "2", "-ar", "48000", "-c:a", "pcm_s16le",
        path.to_str().unwrap(),
    ]);
}

fn make_photo(path: &Path) {
    run("ffmpeg", &[
        "-y", "-hide_banner", "-loglevel", "error",
        "-f", "lavfi", "-i", "color=c=red:s=640x360",
        "-frames:v", "1", path.to_str().unwrap(),
    ]);
}

fn ffprobe_audio(path: &Path) -> serde_json::Value {
    let out = Command::new("ffprobe").args([
        "-v", "error", "-select_streams", "a:0",
        "-show_entries", "stream=codec_name,sample_rate,channels,bits_per_raw_sample,bits_per_sample,duration",
        "-of", "json",
    ]).arg(path).output().unwrap();
    assert!(out.status.success(), "ffprobe failed: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

fn json_num(v: &serde_json::Value, k: &str) -> u64 {
    v.get(k).and_then(|x| x.as_str()).and_then(|x| x.parse::<u64>().ok())
        .or_else(|| v.get(k).and_then(|x| x.as_u64()))
        .unwrap_or(0)
}

fn temp_dir(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("dji_{}_{}", tag, std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

#[test]
fn scan_numeric_order_skip_and_delete() {
    let base = temp_dir("scan_order");
    let main = base.join("main");
    let out = base.join("out");
    fs::create_dir_all(&main).unwrap();
    fs::create_dir_all(&out).unwrap();

    // 0001 视频、0002 照片、0003 视频；0004 故意不存在（缺失编号跳过）
    make_video(&main.join("DJI_20261210100000_0001_D.MP4"), 1.0);
    make_wav(&main.join("DJI_20261210100000_0001_D.WAV"));
    make_photo(&main.join("DJI_20261210100000_0002_D.JPG"));
    make_video(&main.join("DJI_20261210100000_0003_D.MP4"), 1.0);
    make_wav(&main.join("DJI_20261210100000_0003_D.WAV"));

    let m = build_manifest(&main, None, &out).unwrap();
    assert_eq!(m.items.len(), 3);
    assert_eq!(m.items.iter().map(|x| x.seq).collect::<Vec<_>>(), vec![1, 2, 3]);
    assert_eq!(m.items[1].target_frames, 60);
    assert!(m.items.iter().all(|x| x.seq != 4));

    // 模拟用户删除 0003 后重新扫描：清单应立即变化，不补回已删文件
    fs::remove_file(main.join("DJI_20261210100000_0003_D.MP4")).unwrap();
    fs::remove_file(main.join("DJI_20261210100000_0003_D.WAV")).unwrap();
    let m2 = build_manifest(&main, None, &out).unwrap();
    assert_eq!(m2.items.len(), 2);
    assert_eq!(m2.items.iter().map(|x| x.seq).collect::<Vec<_>>(), vec![1, 2]);

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn scan_pinned_first_and_dedup_error() {
    let base = temp_dir("scan_pin");
    let main = base.join("main");
    let out = base.join("out");
    fs::create_dir_all(&main).unwrap();
    fs::create_dir_all(&out).unwrap();

    let pinned = main.join("DJI_20261210100000_0034_D.MP4");
    make_video(&pinned, 1.0);
    make_wav(&main.join("DJI_20261210100000_0034_D.WAV"));
    make_video(&main.join("DJI_20261210100000_0001_D.MP4"), 1.0);
    make_wav(&main.join("DJI_20261210100000_0001_D.WAV"));

    // 置顶来自主目录之外
    let external = base.join("external");
    fs::create_dir_all(&external).unwrap();
    let pin_ext = external.join("DJI_20261210100000_0099_D.MP4");
    make_video(&pin_ext, 1.0);
    make_wav(&external.join("DJI_20261210100000_0099_D.WAV"));

    let m = build_manifest(&main, Some(&pin_ext), &out).unwrap();
    assert_eq!(m.items.len(), 3);
    assert!(m.items[0].pinned);
    assert_eq!(m.items[0].seq, 99);
    assert_eq!(m.items[1].seq, 1);
    assert_eq!(m.items[2].seq, 34);

    // 置顶视频也在主目录 → 必须报错
    let e = build_manifest(&main, Some(&pinned), &out).unwrap_err().to_string();
    assert!(e.contains("重复选择"), "unexpected error: {}", e);

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn parse_name_variants() {
    assert_eq!(parse_dji_name("DJI_20261210151051_0034_D.MP4"), Some((34, "mp4".into())));
    assert_eq!(parse_dji_name("DJI_20261210151051_0004_D.JPG"), Some((4, "jpg".into())));
    assert_eq!(parse_dji_name("dji_20261210151051_0010_d.jpeg"), Some((10, "jpeg".into())));
    assert_eq!(parse_dji_name("DJI_20261210151051_0034_D.LRF"), None);
    assert_eq!(parse_dji_name("DJI_20261210151051_0034_D.WAV"), None);
}

#[test]
fn e2e_synthetic_pipeline() {
    let base = temp_dir("e2e");
    let main = base.join("main");
    let out = base.join("out");
    fs::create_dir_all(&main).unwrap();
    fs::create_dir_all(&out).unwrap();

    make_video(&main.join("DJI_20261210100000_0001_D.MP4"), 1.0);
    make_wav(&main.join("DJI_20261210100000_0001_D.WAV"));
    make_photo(&main.join("DJI_20261210100000_0002_D.JPG"));
    make_video(&main.join("DJI_20261210100000_0003_D.MP4"), 1.0);
    make_wav(&main.join("DJI_20261210100000_0003_D.WAV"));

    let (tx, rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    pipeline::spawn(
        RunOptions { main_dir: main, pinned: None, output_dir: out.clone() },
        tx,
        cancel,
    );

    loop {
        let msg = rx.recv_timeout(Duration::from_secs(240)).expect("pipeline timeout");
        match msg {
            Msg::Finished { result: Ok(r) } => {
                assert!(r.mkv.is_file(), "mkv missing");
                assert!(r.mp4.is_file(), "mp4 missing");
                assert!(r.report.is_file(), "report missing");
                assert!(r.mkv.metadata().unwrap().len() > 1000);

                // 实测两个成品的音频规格，对应 B 站 Hi-Res 三条硬指标
                for (label, path, want) in [
                    ("MKV/FLAC", &r.mkv, "flac"),
                    ("MP4/ALAC", &r.mp4, "alac"),
                ] {
                    let j = ffprobe_audio(path);
                    let s = &j["streams"][0];
                    let codec = s["codec_name"].as_str().unwrap_or("");
                    let sr = json_num(s, "sample_rate");
                    let ch = json_num(s, "channels");
                    let bpr = s["bits_per_raw_sample"].as_str().unwrap_or("");
                    println!("{} audio: codec={}, {}Hz, {}ch, bits_per_raw_sample={}", label, codec, sr, ch, bpr);
                    assert_eq!(codec, want);
                    assert_eq!(sr, 48000);
                    assert_eq!(ch, 2);
                    assert_eq!(bpr, "24");
                }
                println!("E2E OK: {:?}, {:?}", r.mkv, r.mp4);
                break;
            }
            Msg::Finished { result: Err(e) } => panic!("pipeline failed: {}", e),
            Msg::Cancelled => panic!("pipeline unexpectedly cancelled"),
            _ => {}
        }
    }

    let _ = fs::remove_dir_all(&base);
}
