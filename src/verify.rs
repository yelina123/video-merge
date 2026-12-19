//! 片段校验与最终成片自检。

use anyhow::{anyhow, Result};
use serde_json::Value;
use std::path::Path;
use std::process::Command;

use crate::config;
use crate::ffmpeg::{run_plain, tail_of_log};
use crate::model::{EncoderKind, Manifest, MediaItem};
use crate::probe::{probe_all, probe_video};
use crate::util::{find_binary, no_window};

/// 校验单个片段：规格、帧数、颜色标签。
pub fn verify_clip(path: &Path, item: &MediaItem, enc: EncoderKind) -> Result<()> {
    let p = probe_video(path)
        .map_err(|e| anyhow!("片段 {} 校验失败：{}", path.display(), e))?;
    let mut errs = Vec::new();
    if p.codec != "h264" {
        errs.push(format!("codec={}", p.codec));
    }
    let profile_ok = match enc {
        EncoderKind::OpenH264 => p.profile.eq_ignore_ascii_case("Constrained Baseline")
            || p.profile.eq_ignore_ascii_case("Baseline"),
        _ => p.profile.eq_ignore_ascii_case("High"),
    };
    if !profile_ok {
        errs.push(format!("profile={}", p.profile));
    }
    if p.width != config::OUT_W || p.height != config::OUT_H {
        errs.push(format!("尺寸={}x{}", p.width, p.height));
    }
    if p.pix_fmt != "yuv420p" {
        errs.push(format!("pix_fmt={}", p.pix_fmt));
    }
    if p.avg_frame_rate != "30/1" {
        errs.push(format!("fps={}", p.avg_frame_rate));
    }
    if p.frames != item.target_frames {
        errs.push(format!("帧数={} 期望={}", p.frames, item.target_frames));
    }
    if p.color_range != "tv" {
        errs.push(format!("color_range={}", p.color_range));
    }
    for (k, v) in [
        ("color_space", &p.color_space),
        ("color_transfer", &p.color_transfer),
        ("color_primaries", &p.color_primaries),
    ] {
        if !v.eq_ignore_ascii_case("bt709") {
            errs.push(format!("{}={}", k, v));
        }
    }
    if !errs.is_empty() {
        return Err(anyhow!("片段 {} 规格不符：{}", item.name, errs.join(", ")));
    }
    Ok(())
}

/// 读取视频流所有 packet 的 PTS，检查 0 起点、唯一、连续。
fn check_pts(path: &Path, expected_frames: u64) -> Result<Vec<String>> {
    let mut cmd = Command::new(find_binary("ffprobe"));
    no_window(&mut cmd);
    cmd.args([
        "-v", "error", "-select_streams", "v:0",
        "-show_entries", "packet=pts", "-of", "csv=p=0",
    ])
    .arg(path);
    let out = cmd.output().map_err(|e| anyhow!("无法读取 PTS：{}", e))?;
    if !out.status.success() {
        return Err(anyhow!("读取 PTS 失败：{}", String::from_utf8_lossy(&out.stderr)));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let pts: Vec<i64> = text.lines().filter_map(|l| l.trim().parse::<i64>().ok()).collect();
    let mut notes = Vec::new();
    if pts.len() as u64 != expected_frames {
        return Err(anyhow!("packet 数 {} 与总帧数 {} 不符", pts.len(), expected_frames));
    }
    notes.push(format!("视频 packet 数 = {}", pts.len()));
    if pts.first().copied().unwrap_or(-1) != 0 {
        return Err(anyhow!("首个 PTS 不为 0：{}", pts.first().copied().unwrap_or(-1)));
    }
    // 读取 time_base，按实际 timebase 计算期望步长
    let mut tbcmd = Command::new(find_binary("ffprobe"));
    no_window(&mut tbcmd);
    tbcmd.args(["-v", "error", "-select_streams", "v:0",
        "-show_entries", "stream=time_base", "-of", "csv=p=0"]).arg(path);
    let tbout = tbcmd.output().map_err(|e| anyhow!("无法读取 time_base：{}", e))?;
    let tb = String::from_utf8_lossy(&tbout.stdout).trim().to_string();
    let den = tb.split('/').nth(1).and_then(|x| x.parse::<i64>().ok()).unwrap_or(30000);
    let expected_step = den / 30;
    let mut bad = 0usize;
    let mut first_bad = String::new();
    for w in pts.windows(2) {
        let d = w[1] - w[0];
        if (d - expected_step).abs() > 1 {
            bad += 1;
            if first_bad.is_empty() {
                first_bad = format!("{}->{} (步长 {}, 期望 {})", w[0], w[1], d, expected_step);
            }
        }
    }
    if bad > 0 {
        return Err(anyhow!("PTS 不连续：{} 处步长异常（time_base={}, 首个异常 {}）", bad, tb, first_bad));
    }
    notes.push(format!("PTS 从 0 开始、唯一、连续（步长 {}/{}）", expected_step, den));
    Ok(notes)
}

/// 完整解码检查。
pub fn full_decode_check(path: &Path, log_path: &Path, cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>) -> Result<()> {
    let args: Vec<String> = vec![
        "-v".into(), "error".into(), "-xerror".into(),
        "-i".into(), path.to_string_lossy().into_owned(),
        "-map".into(), "0:v:0".into(), "-map".into(), "0:a:0".into(),
        "-f".into(), "null".into(), "-".into(),
    ];
    run_plain(&args, log_path, cancel).map_err(|e| {
        let tail = tail_of_log(log_path, 8);
        let detail = if tail.is_empty() { e.to_string() } else { tail };
        anyhow!("完整解码失败：{}", detail)
    })
}

/// 成片 PCM 解码哈希（用于比较 FLAC 与 ALAC 音频字节是否一致）。
pub fn pcm_hash(path: &Path) -> Result<String> {
    let mut cmd = Command::new(find_binary("ffmpeg"));
    no_window(&mut cmd);
    cmd.args([
        "-v", "error", "-i",
    ])
    .arg(path)
    .args([
        "-map", "0:a:0", "-f", "hash", "-hash", "sha256", "-",
    ]);
    let out = cmd.output().map_err(|e| anyhow!("无法计算 PCM 哈希：{}", e))?;
    if !out.status.success() {
        return Err(anyhow!("PCM 哈希失败：{}", String::from_utf8_lossy(&out.stderr)));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// 最终成片全面校验。expect_alac=true 表示 MP4 备用。
pub fn verify_final(
    path: &Path,
    manifest: &Manifest,
    expect_alac: bool,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    work_dir: &Path,
) -> Result<Vec<String>> {
    let mut notes = Vec::new();
    let json = probe_all(path)?;
    let streams = json.get("streams").and_then(|x| x.as_array())
        .ok_or_else(|| anyhow!("成片无 streams 字段"))?;
    if streams.len() != 2 {
        return Err(anyhow!("成片应有 1 视频 + 1 音频，实际 {} 条流", streams.len()));
    }
    let v = streams.iter().find(|s| s.get("codec_type").and_then(|x| x.as_str()) == Some("video"))
        .ok_or_else(|| anyhow!("缺少视频流"))?;
    let a = streams.iter().find(|s| s.get("codec_type").and_then(|x| x.as_str()) == Some("audio"))
        .ok_or_else(|| anyhow!("缺少音频流"))?;

    let g = |k: &str, s: &Value| s.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let num = |k: &str, s: &Value| -> u64 {
        s.get(k).and_then(|x| x.as_str()).and_then(|x| x.parse::<u64>().ok())
            .or_else(|| s.get(k).and_then(|x| x.as_u64()))
            .unwrap_or(0)
    };
    let video_errors = [
        ("codec", g("codec_name", v), "h264"),
        ("profile", g("profile", v), "High"),
        ("pix_fmt", g("pix_fmt", v), "yuv420p"),
        ("color_range", g("color_range", v), "tv"),
        ("color_space", g("color_space", v), "bt709"),
        ("color_transfer", g("color_transfer", v), "bt709"),
        ("color_primaries", g("color_primaries", v), "bt709"),
        ("avg_frame_rate", g("avg_frame_rate", v), "30/1"),
    ];
    for (k, got, want) in video_errors {
        if got != want {
            // OpenH264 兼容性：profile 允许 Baseline
            if k == "profile" && (got.eq_ignore_ascii_case("Baseline") || got.eq_ignore_ascii_case("Constrained Baseline")) {
                continue;
            }
            return Err(anyhow!("视频 {} 应为 {}，实际 {}", k, want, got));
        }
    }
    let w = num("width", v);
    let h = num("height", v);
    if w != config::OUT_W as u64 || h != config::OUT_H as u64 {
        return Err(anyhow!("视频尺寸应为 1920x1080，实际 {}x{}", w, h));
    }
    notes.push("视频流：h264/High/1920x1080/yuv420p/30fps/tv/bt709×3".to_string());

    let want_codec = if expect_alac { "alac" } else { "flac" };
    let ac = g("codec_name", a);
    if ac != want_codec {
        return Err(anyhow!("音频编码应为 {}，实际 {}", want_codec, ac));
    }
    let sr = num("sample_rate", a);
    let ch = num("channels", a);
    let bpr = g("bits_per_raw_sample", a);
    if sr != config::SAMPLE_RATE as u64 {
        return Err(anyhow!("采样率应为 48000，实际 {}", sr));
    }
    if ch != config::CHANNELS as u64 {
        return Err(anyhow!("声道数应为 2，实际 {}", ch));
    }
    if bpr != "24" {
        return Err(anyhow!("bits_per_raw_sample 应为 24，实际 {}", bpr));
    }
    notes.push(format!("音频流：{}/48000Hz/stereo/24bit", want_codec));

    let fmt_dur = json.get("format").and_then(|x| x.get("duration"))
        .and_then(|x| x.as_str()).and_then(|x| x.parse::<f64>().ok())
        .or_else(|| json.get("format").and_then(|x| x.get("duration")).and_then(|x| x.as_f64()))
        .unwrap_or(0.0);
    if (fmt_dur - manifest.total_seconds).abs() > 0.002 {
        return Err(anyhow!("容器时长 {:.6}s 与预期 {:.6}s 偏差超过 2ms", fmt_dur, manifest.total_seconds));
    }
    notes.push(format!("容器时长 = {:.6}s", fmt_dur));

    notes.extend(check_pts(path, manifest.total_frames)?);

    let log = work_dir.join(format!("decode_{}.log", if expect_alac { "mp4" } else { "mkv" }));
    full_decode_check(path, &log, cancel)?;
    notes.push("完整解码通过（无错误）".to_string());

    Ok(notes)
}
