//! FFmpeg 命令构造、照片预处理、进度解析。所有子进程均用参数数组启动，不拼 shell 字符串。

use anyhow::{anyhow, Result};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::config;
use crate::model::{EncoderKind, MediaItem};
use crate::util::{find_binary, no_window};

/// 探测可用编码器：QSV 优先 → libx264 → libopenh264（仅兼容测试）。
pub fn detect_encoder() -> EncoderKind {
    let ffmpeg = find_binary("ffmpeg");

    let probe = |extra: &[&str]| -> bool {
        let mut cmd = Command::new(&ffmpeg);
        no_window(&mut cmd);
        cmd.args(["-y", "-hide_banner", "-loglevel", "error"])
            .args(extra)
            .arg("-f").arg("null").arg("-");
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
        cmd.status().map(|s| s.success()).unwrap_or(false)
    };

    if probe(&[
        "-init_hw_device", "qsv=hw",
        "-f", "lavfi", "-i", "color=c=black:s=64x64:d=0.1",
        "-c:v", "h264_qsv", "-global_quality", "18",
    ]) {
        return EncoderKind::Qsv;
    }
    if probe(&[
        "-f", "lavfi", "-i", "color=c=black:s=64x64:d=0.1",
        "-c:v", "libx264", "-preset", "ultrafast", "-crf", "30",
    ]) {
        return EncoderKind::X264;
    }
    EncoderKind::OpenH264
}

/// 把 DJI JPG/MPO 解码为 RGB、按 EXIF 方向摆正、LANCZOS 缩放到 1920x1080，保存无损 PNG。
pub fn preprocess_photo(src: &Path, work_dir: &Path, index: usize) -> Result<PathBuf> {
    use image::metadata::Orientation;
    use image::imageops::FilterType;
    use image::ImageDecoder;

    let mut decoder = image::ImageReader::open(src)
        .map_err(|e| anyhow!("无法打开照片 {}：{}", src.display(), e))?
        .with_guessed_format()
        .map_err(|e| anyhow!("无法识别照片格式 {}：{}", src.display(), e))?
        .into_decoder()
        .map_err(|e| anyhow!("无法创建照片解码器 {}：{}", src.display(), e))?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(decoder)
        .map_err(|e| anyhow!("无法解码照片 {}：{}", src.display(), e))?;
    img.apply_orientation(orientation);
    let img = img.to_rgb8();
    let resized = image::imageops::resize(&img, config::OUT_W, config::OUT_H, FilterType::Lanczos3);
    let out = work_dir.join(format!("photo_{:04}.png", index));
    resized.save(&out).map_err(|e| anyhow!("保存临时 PNG 失败：{}", e))?;
    Ok(out)
}

/// 编码器专属参数（视频流）。
fn encoder_args(enc: EncoderKind) -> Vec<&'static str> {
    match enc {
        EncoderKind::Qsv => vec![
            "-c:v", "h264_qsv", "-preset", "medium", "-global_quality", "18",
            "-profile:v", "high", "-g", "60", "-bf", "2",
        ],
        EncoderKind::X264 => vec![
            "-c:v", "libx264", "-preset", "fast", "-crf", "18",
            "-profile:v", "high", "-g", "60", "-bf", "2", "-pix_fmt", "yuv420p",
        ],
        EncoderKind::OpenH264 => vec![
            "-c:v", "libopenh264", "-profile:v", "578", "-b:v", "6M",
            "-g", "60", "-pix_fmt", "yuv420p",
        ],
    }
}

/// 颜色与容器标记参数（所有编码器共用）。
fn color_args() -> Vec<&'static str> {
    vec![
        "-colorspace", "bt709", "-color_primaries", "bt709",
        "-color_trc", "bt709", "-color_range", "tv",
        "-movflags", "+faststart", "-video_track_timescale", "30000",
    ]
}

/// 视频片段编码参数（不含 ffmpeg 可执行文件与输出路径）。
pub fn video_encode_args(item: &MediaItem, out: &Path, enc: EncoderKind) -> Vec<String> {
    let n = item.target_frames;
    let fade_out = format!("{:.3}", item.slot_seconds() - config::FADE);
    let mut vf = format!(
        "fps={}:round=near,trim=end_frame={},setpts=PTS-STARTPTS,\
scale={}:{}:flags=lanczos:in_range=tv:in_color_matrix=bt709:out_range=tv:out_color_matrix=bt709,\
format=yuv420p,setparams=range=limited:color_primaries=bt709:color_trc=bt709:colorspace=bt709,\
fade=t=in:st=0:d={:.3},fade=t=out:st={}:d={:.3}",
        config::FPS, n, config::OUT_W, config::OUT_H, config::FADE, fade_out, config::FADE
    );
    let mut v: Vec<String> = Vec::new();
    if enc == EncoderKind::Qsv {
        v.push("-init_hw_device".into());
        v.push("qsv=hw".into());
        vf.push_str(",hwupload");
    }
    v.push("-y".into());
    v.push("-hide_banner".into());
    v.push("-nostats".into());
    v.push("-loglevel".into());
    v.push("warning".into());
    v.push("-progress".into());
    v.push("pipe:1".into());
    v.push("-i".into());
    v.push(item.path.to_string_lossy().into_owned());
    v.push("-an".into());
    v.push("-sn".into());
    v.push("-dn".into());
    v.push("-map_metadata".into());
    v.push("-1".into());
    v.push("-map_chapters".into());
    v.push("-1".into());
    v.push("-vf".into());
    v.push(vf);
    v.push("-frames:v".into());
    v.push(n.to_string());
    for a in encoder_args(enc) {
        v.push(a.into());
    }
    for a in color_args() {
        v.push(a.into());
    }
    v.push(out.to_string_lossy().into_owned());
    v
}

/// 照片片段编码参数。
pub fn photo_encode_args(png: &Path, item: &MediaItem, out: &Path, enc: EncoderKind) -> Vec<String> {
    let fade_out = format!("{:.3}", config::PHOTO_SECONDS - config::FADE);
    let mut vf = format!(
        "scale={}:{}:flags=lanczos:in_range=pc:out_range=tv:in_color_matrix=bt709:out_color_matrix=bt709,\
format=yuv420p,setparams=range=limited:color_primaries=bt709:color_trc=bt709:colorspace=bt709,\
fade=t=in:st=0:d={:.3},fade=t=out:st={}:d={:.3}",
        config::OUT_W, config::OUT_H, config::FADE, fade_out, config::FADE
    );
    let mut v: Vec<String> = Vec::new();
    if enc == EncoderKind::Qsv {
        v.push("-init_hw_device".into());
        v.push("qsv=hw".into());
        vf.push_str(",hwupload");
    }
    v.push("-y".into());
    v.push("-hide_banner".into());
    v.push("-nostats".into());
    v.push("-loglevel".into());
    v.push("warning".into());
    v.push("-progress".into());
    v.push("pipe:1".into());
    v.push("-loop".into());
    v.push("1".into());
    v.push("-framerate".into());
    v.push(config::FPS.to_string());
    v.push("-i".into());
    v.push(png.to_string_lossy().into_owned());
    v.push("-an".into());
    v.push("-sn".into());
    v.push("-dn".into());
    v.push("-map_metadata".into());
    v.push("-1".into());
    v.push("-map_chapters".into());
    v.push("-1".into());
    v.push("-vf".into());
    v.push(vf);
    v.push("-frames:v".into());
    v.push(config::PHOTO_FRAMES.to_string());
    for a in encoder_args(enc) {
        v.push(a.into());
    }
    for a in color_args() {
        v.push(a.into());
    }
    let _ = item;
    v.push(out.to_string_lossy().into_owned());
    v
}

/// 生成音频母版 FLAC 的全部参数。
/// 视频段用视频文件自身的内置音轨（如 AAC），经 aformat 转 48k/stereo/dbl；
/// 照片段用 anullsrc 数字静音。每段裁尾/补零到精确采样数后淡入淡出，再 concat。
/// 目的：把音轨强制封装进 FLAC/ALAC 24bit 容器，满足 B 站 Hi-Res 格式门槛，避免平台二次压音频。
pub fn audio_flac_args(items: &[MediaItem], out: &Path) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    v.push("-y".into());
    v.push("-hide_banner".into());
    v.push("-nostats".into());
    v.push("-loglevel".into());
    v.push("warning".into());

    for it in items {
        match it.kind {
            crate::model::MediaKind::Video => {
                // 音频源就是视频文件本身，取其中音轨
                v.push("-i".into());
                v.push(it.path.to_string_lossy().into_owned());
            }
            crate::model::MediaKind::Photo => {
                v.push("-f".into());
                v.push("lavfi".into());
                v.push("-i".into());
                v.push(format!(
                    "anullsrc=channel_layout=stereo:sample_rate={}",
                    config::SAMPLE_RATE
                ));
            }
        }
    }

    let mut filters: Vec<String> = Vec::new();
    let mut labels: Vec<String> = Vec::new();
    for (i, it) in items.iter().enumerate() {
        let s = it.slot_samples;
        let d = it.slot_seconds();
        let fade_st = format!("{:.3}", d - config::FADE);
        filters.push(format!(
            "[{}:a:0]aformat=sample_fmts=dbl:sample_rates={}:channel_layouts=stereo,\
atrim=end_sample={},asetpts=PTS-STARTPTS,apad=whole_len={},atrim=end_sample={},\
afade=t=in:st=0:d={:.3},afade=t=out:st={}:d={:.3}[au{}]",
            i, config::SAMPLE_RATE, s, s, s, config::FADE, fade_st, config::FADE, i
        ));
        labels.push(format!("[au{}]", i));
    }
    let mut graph = filters.join(";");
    graph.push_str(&format!(
        ";{}concat=n={}:v=0:a=1[aout]",
        labels.join(""),
        items.len()
    ));

    v.push("-filter_complex".into());
    v.push(graph);
    v.push("-map".into());
    v.push("[aout]".into());
    v.push("-c:a".into());
    v.push("flac".into());
    v.push("-sample_fmt".into());
    v.push("s32".into());
    v.push("-compression_level".into());
    v.push("8".into());
    v.push("-ar".into());
    v.push(config::SAMPLE_RATE.to_string());
    v.push("-ac".into());
    v.push(config::CHANNELS.to_string());
    v.push("-map_metadata".into());
    v.push("-1".into());
    v.push(out.to_string_lossy().into_owned());
    v
}

/// FLAC 母版无损转 ALAC。
pub fn alac_args(flac: &Path, out: &Path) -> Vec<String> {
    vec![
        "-y".into(), "-hide_banner".into(), "-nostats".into(),
        "-loglevel".into(), "warning".into(),
        "-i".into(), flac.to_string_lossy().into_owned(),
        "-map".into(), "0:a:0".into(),
        "-c:a".into(), "alac".into(),
        "-sample_fmt".into(), "s32p".into(),
        "-ar".into(), config::SAMPLE_RATE.to_string(),
        "-ac".into(), config::CHANNELS.to_string(),
        "-map_metadata".into(), "-1".into(),
        out.to_string_lossy().into_owned(),
    ]
}

/// 生成 concat 清单文件内容（视频片段按时间线顺序）。
pub fn concat_list(clips: &[PathBuf]) -> String {
    let mut s = String::new();
    for p in clips {
        // 工作目录内文件名只含 ASCII 安全字符，直接用单引号包裹
        s.push_str(&format!("file '{}'\n", p.to_string_lossy().replace('\\', "/")));
    }
    s
}

/// 拼接 + 封装主成片（MKV / FLAC）。
pub fn mux_args(concat: &Path, audio: &Path, title: &str, out: &Path, mp4: bool) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    v.push("-y".into());
    v.push("-hide_banner".into());
    v.push("-nostats".into());
    v.push("-loglevel".into());
    v.push("warning".into());
    v.push("-f".into());
    v.push("concat".into());
    v.push("-safe".into());
    v.push("0".into());
    v.push("-i".into());
    v.push(concat.to_string_lossy().into_owned());
    v.push("-i".into());
    v.push(audio.to_string_lossy().into_owned());
    v.push("-map".into());
    v.push("0:v:0".into());
    v.push("-map".into());
    v.push("1:a:0".into());
    v.push("-c".into());
    v.push("copy".into());
    v.push("-map_metadata".into());
    v.push("-1".into());
    v.push("-map_chapters".into());
    v.push("-1".into());
    v.push("-metadata".into());
    v.push(format!("title={}", title));
    if mp4 {
        v.push("-movflags".into());
        v.push("+faststart".into());
        v.push("-video_track_timescale".into());
        v.push("30000".into());
    }
    v.push(out.to_string_lossy().into_owned());
    v
}

/// 启动 FFmpeg；stderr 写入独立日志，stdout 保留用于 -progress。
pub fn spawn(args: &[String], log_path: &Path) -> Result<Child> {
    let err = File::create(log_path)
        .map_err(|e| anyhow!("无法创建子进程日志 {}：{}", log_path.display(), e))?;
    let mut cmd = Command::new(find_binary("ffmpeg"));
    no_window(&mut cmd);
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::from(err));
    cmd.spawn().map_err(|e| anyhow!("无法启动 ffmpeg：{}", e))
}

/// 跨平台终止进程树（Windows 用 taskkill /T，Linux 用 kill）。
fn kill_process_tree(pid: u32) {
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill").arg("-9").arg(pid.to_string())
            .stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

/// 启动取消监视线程：一旦 cancel 置位就杀掉进程树。
fn spawn_cancel_watch(pid: u32, cancel: &Arc<AtomicBool>) -> Arc<AtomicBool> {
    let done = Arc::new(AtomicBool::new(false));
    let d = done.clone();
    let c = cancel.clone();
    thread::spawn(move || {
        while !d.load(Ordering::Relaxed) && !c.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(50));
        }
        if c.load(Ordering::Relaxed) {
            kill_process_tree(pid);
        }
    });
    done
}

/// 运行无进度输出的 FFmpeg 命令（音频母版、ALAC、封装、校验）。
pub fn run_plain(args: &[String], log_path: &Path, cancel: &Arc<AtomicBool>) -> Result<()> {
    let mut child = spawn(args, log_path)?;
    let done = spawn_cancel_watch(child.id(), cancel);
    if let Some(out) = child.stdout.take() {
        drop(out);
    }
    let status = child.wait().map_err(|e| anyhow!("等待 ffmpeg 失败：{}", e))?;
    done.store(true, Ordering::Relaxed);
    if !status.success() {
        let tail = tail_of_log(log_path, 12);
        return Err(anyhow!("ffmpeg 失败（退出码 {}）：{}", status.code().unwrap_or(-1), tail));
    }
    Ok(())
}

/// 运行带 -progress 的编码命令，边跑边回报已完成帧数。
pub fn run_with_progress<F>(
    args: &[String],
    log_path: &Path,
    cancel: &Arc<AtomicBool>,
    mut on_frame: F,
) -> Result<()>
where
    F: FnMut(u64),
{
    let mut child = spawn(args, log_path)?;
    let done = spawn_cancel_watch(child.id(), cancel);
    let stdout = child.stdout.take().ok_or_else(|| anyhow!("无法读取 ffmpeg 进度管道"))?;
    for line in BufReader::new(stdout).lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        if let Some(v) = line.strip_prefix("frame=") {
            if let Ok(n) = v.trim().parse::<u64>() {
                on_frame(n);
            }
        }
    }
    let status = child.wait().map_err(|e| anyhow!("等待 ffmpeg 失败：{}", e))?;
    done.store(true, Ordering::Relaxed);
    if !status.success() {
        let tail = tail_of_log(log_path, 12);
        return Err(anyhow!("编码失败（退出码 {}）：{}", status.code().unwrap_or(-1), tail));
    }
    Ok(())
}

/// 读取日志末尾若干行，用于错误提示。
pub fn tail_of_log(path: &Path, n: usize) -> String {
    std::fs::read_to_string(path)
        .map(|s| {
            s.lines()
                .rev()
                .take(n)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::MediaKind;

    fn item(seq: u32, kind: MediaKind, frames: u64) -> MediaItem {
        MediaItem {
            seq, kind, name: format!("x{:04}", seq), path: PathBuf::from("x.mp4"),
            audio_src: Some(PathBuf::from("x.mp4")), audio_info: None,
            source_frames: frames, target_frames: frames, slot_samples: frames * 1600,
            start_frame: 0, end_frame: frames, start_sec: 0.0,
            end_sec: frames as f64 / 30.0, pinned: false,
        }
    }

    #[test]
    fn video_args_contains_required_flags() {
        let it = item(1, MediaKind::Video, 3000);
        let a = video_encode_args(&it, Path::new("out.mp4"), EncoderKind::Qsv);
        let joined = a.join(" ");
        assert!(joined.contains("fps=30:round=near"));
        assert!(joined.contains("trim=end_frame=3000"));
        assert!(joined.contains("fade=t=in:st=0:d=0.300"));
        assert!(joined.contains("fade=t=out:st=99.700:d=0.300"));
        assert!(joined.contains("hwupload"));
        assert!(a.contains(&"-progress".to_string()));
        assert!(a.contains(&"pipe:1".to_string()));
    }

    #[test]
    fn photo_args_contains_conversion() {
        let it = item(2, MediaKind::Photo, 60);
        let a = photo_encode_args(Path::new("p.png"), &it, Path::new("o.mp4"), EncoderKind::X264);
        let joined = a.join(" ");
        assert!(joined.contains("in_range=pc:out_range=tv"));
        assert!(joined.contains("fade=t=out:st=1.700:d=0.300"));
        assert!(!joined.contains("hwupload"));
    }

    #[test]
    fn audio_graph_structure() {
        let items = vec![
            item(1, MediaKind::Video, 3000),
            item(2, MediaKind::Photo, 60),
        ];
        let a = audio_flac_args(&items, Path::new("m.flac"));
        let joined = a.join(" ");
        assert!(joined.contains("anullsrc=channel_layout=stereo:sample_rate=48000"));
        assert!(joined.contains("atrim=end_sample=4800000"));
        assert!(joined.contains("atrim=end_sample=96000"));
        assert!(joined.contains("concat=n=2:v=0:a=1[aout]"));
        assert!(joined.contains("-sample_fmt s32"));
    }

    #[test]
    fn concat_list_format() {
        let clips = vec![PathBuf::from("clip_0000.mp4"), PathBuf::from("clip_0001.mp4")];
        assert_eq!(concat_list(&clips), "file 'clip_0000.mp4'\nfile 'clip_0001.mp4'\n");
    }
}
