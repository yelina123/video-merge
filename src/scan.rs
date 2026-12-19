//! 扫描主目录、解析 DJI 命名、数值排序、置顶去重、音轨探测、生成不可变 Manifest。
//! 音频源为视频文件自身的内置音轨（AAC 等），不再强制外部 WAV。

use anyhow::{anyhow, Result};
use regex::Regex;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config;
use crate::model::{AudioInfo, Manifest, MediaItem, MediaKind};
use crate::probe::{probe_audio, probe_video};

/// 解析 DJI 文件名，返回 (末尾四位序号, 扩展名小写)。
/// 例：DJI_20261210151051_0034_D.MP4 -> (34, "mp4")
pub fn parse_dji_name(name: &str) -> Option<(u32, String)> {
    let re = Regex::new(r"(?i)^DJI_(\d{14})_(\d{4})_[A-Z]\.(mp4|jpg|jpeg)$").ok()?;
    let caps = re.captures(name)?;
    let seq = caps.get(2)?.as_str().parse::<u32>().ok()?;
    let ext = caps.get(3)?.as_str().to_ascii_lowercase();
    Some((seq, ext))
}

fn is_media_ext(ext: Option<&std::ffi::OsStr>) -> bool {
    ext.and_then(|e| e.to_str())
        .map(|e| matches!(e.to_ascii_lowercase().as_str(), "mp4" | "jpg" | "jpeg"))
        .unwrap_or(false)
}

/// 探测视频内音轨信息（不强制无损，仅记录）。无音轨则报错。
fn check_video_audio(path: &Path, label: &str) -> Result<AudioInfo> {
    let p = probe_audio(path)
        .map_err(|e| anyhow!("视频 {} 无法读取内置音轨：{}", label, e))?;
    if p.codec.is_empty() {
        return Err(anyhow!("视频 {} 没有内置音频轨道，无法作为音源", label));
    }
    Ok(AudioInfo {
        codec: p.codec,
        sample_rate: p.sample_rate,
        channels: p.channels,
        bits: p.bits,
        duration: p.duration,
    })
}

/// 规范化路径用于去重比较；失败则退回原路径。
fn norm(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// 扫描并生成 Manifest。所有错误都是明确中文，直接展示给用户。
pub fn build_manifest(
    main_dir: &Path,
    pinned: Option<&Path>,
    output_dir: &Path,
) -> Result<Manifest> {
    if !main_dir.is_dir() {
        return Err(anyhow!("主素材文件夹不存在或不是目录：{}", main_dir.display()));
    }
    if let Some(p) = pinned {
        if !p.is_file() {
            return Err(anyhow!("置顶视频不存在或不是文件：{}", p.display()));
        }
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if ext != "mp4" {
            return Err(anyhow!("置顶视频必须是 MP4 文件：{}", p.display()));
        }
        let vp = probe_video(p)
            .map_err(|e| anyhow!("置顶视频无法读取：{}（{}）", p.display(), e))?;
        if vp.frames == 0 {
            return Err(anyhow!("置顶视频帧数为 0：{}", p.display()));
        }
    }

    // 输出目录不能位于主目录内部
    let main_norm = norm(main_dir);
    let out_norm = norm(output_dir);
    if out_norm.starts_with(&main_norm) {
        return Err(anyhow!("输出文件夹不能放在主素材文件夹内部：{}", output_dir.display()));
    }

    // 扫描直接子文件
    let mut entries: Vec<PathBuf> = Vec::new();
    for e in fs::read_dir(main_dir).map_err(|e| anyhow!("无法读取主素材文件夹：{}", e))? {
        let e = e.map_err(|e| anyhow!("读取目录项失败：{}", e))?;
        let p = e.path();
        if !p.is_file() {
            continue;
        }
        if !is_media_ext(p.extension()) {
            continue; // .LRF / .WAV / 其他一律忽略
        }
        entries.push(p);
    }

    let mut seq_seen: HashSet<u32> = HashSet::new();
    let mut parsed: Vec<(u32, MediaKind, PathBuf)> = Vec::new();
    let pinned_norm = pinned.map(norm);

    for p in &entries {
        let name = p.file_name().and_then(|x| x.to_str()).unwrap_or("");
        let (seq, ext) = parse_dji_name(name)
            .ok_or_else(|| anyhow!("主目录中有不合命名规则的主媒体：{}", p.display()))?;
        if !seq_seen.insert(seq) {
            return Err(anyhow!("主目录中存在重复序号 {:04}：{}", seq, p.display()));
        }
        if let Some(pn) = &pinned_norm {
            if norm(p) == *pn {
                return Err(anyhow!(
                    "置顶视频也在主素材文件夹中，请勿重复选择：{}",
                    p.display()
                ));
            }
        }
        let kind = if ext == "mp4" { MediaKind::Video } else { MediaKind::Photo };
        parsed.push((seq, kind, p.clone()));
    }

    // 按序号数值升序合并视频与照片（缺失编号直接跳过，不补空位）
    parsed.sort_by_key(|x| x.0);

    let mut items: Vec<MediaItem> = Vec::new();

    // 置顶项排在最前
    if let Some(p) = pinned {
        let name = p.file_name().and_then(|x| x.to_str()).unwrap_or("").to_string();
        let (seq, _) = parse_dji_name(&name).unwrap_or((0, "mp4".into()));
        let vp = probe_video(p)?;
        if vp.frames == 0 {
            return Err(anyhow!("置顶视频帧数为 0：{}", p.display()));
        }
        let ai = check_video_audio(p, &name)?;
        let tf = config::target_frames(vp.frames);
        items.push(MediaItem {
            seq,
            kind: MediaKind::Video,
            name,
            path: p.to_path_buf(),
            audio_src: Some(p.to_path_buf()),
            audio_info: Some(ai),
            source_frames: vp.frames,
            target_frames: tf,
            slot_samples: config::slot_samples(tf),
            start_frame: 0,
            end_frame: tf,
            start_sec: 0.0,
            end_sec: tf as f64 / config::FPS as f64,
            pinned: true,
        });
    }

    for (seq, kind, path) in parsed {
        let name = path.file_name().and_then(|x| x.to_str()).unwrap_or("").to_string();
        let (audio_src, audio_info, src_frames, tf) = match kind {
            MediaKind::Video => {
                let vp = probe_video(&path)
                    .map_err(|e| anyhow!("视频 {} 无法探测：{}", name, e))?;
                if vp.frames == 0 {
                    return Err(anyhow!("视频帧数为 0：{}", name));
                }
                let ai = check_video_audio(&path, &name)?;
                let tf = config::target_frames(vp.frames);
                (Some(path.clone()), Some(ai), vp.frames, tf)
            }
            MediaKind::Photo => {
                (None, None, config::PHOTO_FRAMES, config::PHOTO_FRAMES)
            }
        };
        items.push(MediaItem {
            seq,
            kind,
            name,
            path,
            audio_src,
            audio_info,
            source_frames: src_frames,
            target_frames: tf,
            slot_samples: config::slot_samples(tf),
            start_frame: 0,
            end_frame: tf,
            start_sec: 0.0,
            end_sec: 0.0,
            pinned: false,
        });
    }

    // 计算时间线帧位置
    let mut cursor = 0u64;
    for it in &mut items {
        it.start_frame = cursor;
        cursor += it.target_frames;
        it.end_frame = cursor;
        it.start_sec = it.start_frame as f64 / config::FPS as f64;
        it.end_sec = it.end_frame as f64 / config::FPS as f64;
    }

    let total_frames = cursor;
    let total_samples = config::slot_samples(total_frames);
    let video_count = items.iter().filter(|x| x.kind == MediaKind::Video).count();
    let photo_count = items.iter().filter(|x| x.kind == MediaKind::Photo).count();

    Ok(Manifest {
        main_dir: main_dir.to_path_buf(),
        pinned_path: pinned.map(|p| p.to_path_buf()),
        output_dir: output_dir.to_path_buf(),
        items,
        total_frames,
        total_seconds: total_frames as f64 / config::FPS as f64,
        total_samples,
        video_count,
        photo_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dji_parse() {
        assert_eq!(parse_dji_name("DJI_20261210151051_0034_D.MP4"), Some((34, "mp4".into())));
        assert_eq!(parse_dji_name("dji_20261210151051_0004_d.jpg"), Some((4, "jpg".into())));
        assert_eq!(parse_dji_name("DJI_20261210151051_0010_D.JPEG"), Some((10, "jpeg".into())));
        assert_eq!(parse_dji_name("DJI_20261210151051_0034_D.LRF"), None);
        assert_eq!(parse_dji_name("random.mp4"), None);
    }
}
