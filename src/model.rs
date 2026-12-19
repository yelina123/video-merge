//! 不可变任务清单的数据结构。

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaKind {
    Video,
    Photo,
}

impl MediaKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            MediaKind::Video => "video",
            MediaKind::Photo => "photo",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioInfo {
    /// 视频内音轨的编码（通常为 aac）；记录在原报告中，不强制无损
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub bits: u32,
    pub duration: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaItem {
    /// DJI 末尾四位序号（数值）
    pub seq: u32,
    pub kind: MediaKind,
    pub name: String,
    pub path: PathBuf,
    /// 音频源：视频文件自身的内置音轨（照片为 None）
    pub audio_src: Option<PathBuf>,
    pub audio_info: Option<AudioInfo>,
    /// 源视频帧数（照片固定 60）
    pub source_frames: u64,
    /// 目标帧数（经 1001/1000 换算）
    pub target_frames: u64,
    /// 本槽位采样数
    pub slot_samples: u64,
    /// 时间线起始帧（含）
    pub start_frame: u64,
    /// 时间线结束帧（不含）
    pub end_frame: u64,
    /// 起始秒
    pub start_sec: f64,
    /// 结束秒
    pub end_sec: f64,
    /// 是否置顶
    pub pinned: bool,
}

impl MediaItem {
    pub fn slot_seconds(&self) -> f64 {
        self.target_frames as f64 / crate::config::FPS as f64
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub main_dir: PathBuf,
    pub pinned_path: Option<PathBuf>,
    pub output_dir: PathBuf,
    pub items: Vec<MediaItem>,
    pub total_frames: u64,
    pub total_seconds: f64,
    pub total_samples: u64,
    pub video_count: usize,
    pub photo_count: usize,
}

impl Manifest {
    pub fn summary(&self) -> String {
        format!(
            "{} 段视频、{} 张照片、{} 帧、预计 {}",
            self.video_count,
            self.photo_count,
            self.total_frames,
            crate::config::fmt_hms(self.total_seconds)
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EncoderKind {
    Qsv,
    X264,
    /// 仅在 CI/无 libx264 的 Linux 上用于端到端流程验证
    OpenH264,
}

impl EncoderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            EncoderKind::Qsv => "h264_qsv",
            EncoderKind::X264 => "libx264",
            EncoderKind::OpenH264 => "libopenh264",
        }
    }
}
