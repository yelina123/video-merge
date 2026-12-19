//! FFprobe 封装：容错解析视频 / WAV / 成片流信息。

use anyhow::{anyhow, Result};
use serde_json::Value;
use std::path::Path;
use std::process::Command;

use crate::util::{find_binary, no_window};

#[derive(Debug, Clone, Default)]
pub struct VideoProbe {
    pub frames: u64,
    pub width: u32,
    pub height: u32,
    pub pix_fmt: String,
    pub color_range: String,
    pub color_space: String,
    pub color_transfer: String,
    pub color_primaries: String,
    pub avg_frame_rate: String,
    pub duration: f64,
    pub codec: String,
    pub profile: String,
    pub nb_frames_raw: String,
}

#[derive(Debug, Clone, Default)]
pub struct AudioProbe {
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub bits: u32,
    pub bits_raw: String,
    pub duration: f64,
    pub channel_layout: String,
}

/// 通用：运行 ffprobe 并解析 JSON，失败时返回清晰中文错误。
fn ffprobe_json(extra: &[String], path: &Path) -> Result<Value> {
    let mut cmd = Command::new(find_binary("ffprobe"));
    no_window(&mut cmd);
    cmd.arg("-v").arg("error")
        .arg("-of").arg("json")
        .args(extra)
        .arg(path);
    let out = cmd.output().map_err(|e| anyhow!("无法启动 ffprobe: {}", e))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(anyhow!("ffprobe 失败: {}", if err.is_empty() { "未知原因" } else { &err }));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(&text).map_err(|e| anyhow!("ffprobe JSON 解析失败: {}", e))
}

fn get_u64(v: &Value, key: &str) -> u64 {
    v.get(key)
        .and_then(|x| x.as_str())
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(|| v.get(key).and_then(|x| x.as_u64()))
        .unwrap_or(0)
}

fn get_f64(v: &Value, key: &str) -> f64 {
    v.get(key)
        .and_then(|x| x.as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| v.get(key).and_then(|x| x.as_f64()))
        .unwrap_or(0.0)
}

fn get_str(v: &Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

/// 探测视频流。使用 -count_frames 获取精确帧数。
pub fn probe_video(path: &Path) -> Result<VideoProbe> {
    let args: Vec<String> = vec![
        "-select_streams".into(), "v:0".into(),
        "-count_frames".into(),
        "-show_entries".into(),
        "stream=codec_name,profile,width,height,pix_fmt,color_range,color_space,color_transfer,color_primaries,avg_frame_rate,r_frame_rate,duration,nb_frames,nb_read_frames".into(),
    ];
    let json = ffprobe_json(&args, path)?;
    let s = json.get("streams").and_then(|x| x.as_array())
        .and_then(|a| a.first())
        .ok_or_else(|| anyhow!("未找到视频流: {}", path.display()))?;

    let frames = get_u64(s, "nb_read_frames");
    let frames = if frames > 0 { frames } else { get_u64(s, "nb_frames") };
    Ok(VideoProbe {
        frames,
        width: get_u64(s, "width") as u32,
        height: get_u64(s, "height") as u32,
        pix_fmt: get_str(s, "pix_fmt"),
        color_range: get_str(s, "color_range"),
        color_space: get_str(s, "color_space"),
        color_transfer: get_str(s, "color_transfer"),
        color_primaries: get_str(s, "color_primaries"),
        avg_frame_rate: get_str(s, "avg_frame_rate"),
        duration: get_f64(s, "duration"),
        codec: get_str(s, "codec_name"),
        profile: get_str(s, "profile"),
        nb_frames_raw: get_str(s, "nb_frames"),
    })
}

/// 探测音频流（WAV 或成片音轨）。
pub fn probe_audio(path: &Path) -> Result<AudioProbe> {
    let args: Vec<String> = vec![
        "-select_streams".into(), "a:0".into(),
        "-show_entries".into(),
        "stream=codec_name,sample_rate,channels,channel_layout,bits_per_sample,bits_per_raw_sample,duration".into(),
    ];
    let json = ffprobe_json(&args, path)?;
    let s = json.get("streams").and_then(|x| x.as_array())
        .and_then(|a| a.first())
        .ok_or_else(|| anyhow!("未找到音频流: {}", path.display()))?;
    Ok(AudioProbe {
        codec: get_str(s, "codec_name"),
        sample_rate: get_u64(s, "sample_rate") as u32,
        channels: get_u64(s, "channels") as u32,
        bits: get_u64(s, "bits_per_sample") as u32,
        bits_raw: get_str(s, "bits_per_raw_sample"),
        duration: get_f64(s, "duration"),
        channel_layout: get_str(s, "channel_layout"),
    })
}

/// 探测容器中所有流，用于最终校验（数量、类型、规格）。
pub fn probe_all(path: &Path) -> Result<Value> {
    let args: Vec<String> = vec![
        "-count_frames".into(),
        "-show_entries".into(),
        "stream=index,codec_type,codec_name,profile,width,height,pix_fmt,color_range,color_space,color_transfer,color_primaries,avg_frame_rate,r_frame_rate,bits_per_sample,bits_per_raw_sample,sample_rate,channels,channel_layout,duration,nb_frames,nb_read_frames:format=duration,size,format_name".into(),
    ];
    ffprobe_json(&args, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_helpers() {
        let v: Value = serde_json::from_str(r#"{"n":"12","f":"1.5","s":"x","a":7}"#).unwrap();
        assert_eq!(get_u64(&v, "n"), 12);
        assert_eq!(get_u64(&v, "a"), 7);
        assert_eq!(get_f64(&v, "f"), 1.5);
        assert_eq!(get_str(&v, "s"), "x");
        assert_eq!(get_u64(&v, "missing"), 0);
    }
}
