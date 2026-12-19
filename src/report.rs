//! 生成制作报告（TXT + JSON）。

use anyhow::Result;
use std::fs;
use std::path::Path;

use crate::model::Manifest;

pub fn write_report(
    path: &Path,
    manifest: &Manifest,
    mkv: &Path,
    mp4: &Path,
    enc: &str,
    notes_mkv: &[String],
    notes_mp4: &[String],
) -> Result<()> {
    let mut lines = Vec::new();
    lines.push("DJI 素材自动成片 - 制作报告".to_string());
    lines.push(format!("生成时间：{}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S")));
    lines.push(format!("主素材目录：{}", manifest.main_dir.display()));
    lines.push(format!("置顶视频：{}", manifest.pinned_path.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "无".into())));
    lines.push(format!("输出目录：{}", manifest.output_dir.display()));
    lines.push(format!("编码器：{}", enc));
    lines.push("".to_string());
    lines.push("固定配方：1080p H.264 · 30fps · 照片 2.00s · 淡入/淡出 0.30s · FLAC 24bit/48kHz".to_string());
    lines.push("".to_string());
    lines.push(format!("汇总：{}", manifest.summary()));
    lines.push(format!("总采样数：{}", manifest.total_samples));
    lines.push("".to_string());
    lines.push("时间线顺序：".to_string());
    lines.push(format!("{:<5} {:<6} {:<7} {:<8} {:<8} {:<8} {:<12}", "序号", "类型", "置顶", "起始帧", "结束帧", "帧数", "文件名"));
    for it in &manifest.items {
        lines.push(format!(
            "{:<5} {:<6} {:<7} {:<8} {:<8} {:<8} {:<12}",
            it.seq,
            it.kind.as_str(),
            if it.pinned { "是" } else { "" },
            it.start_frame,
            it.end_frame,
            it.target_frames,
            it.name
        ));
    }
    lines.push("".to_string());
    lines.push("输出文件：".to_string());
    lines.push(format!("主成片：{}", mkv.display()));
    lines.push(format!("上传备用：{}", mp4.display()));
    lines.push("".to_string());
    lines.push("主成片校验：".to_string());
    for n in notes_mkv {
        lines.push(format!("  - {}", n));
    }
    lines.push("备用成片校验：".to_string());
    for n in notes_mp4 {
        lines.push(format!("  - {}", n));
    }
    lines.push("".to_string());
    lines.push("音源：取自各视频文件自身的内置音轨（通常为 AAC 有损）。强制转为 24bit/48kHz 无损容器（FLAC/ALAC），仅为满足 B 站 Hi-Res 格式门槛、避免平台二次压缩音频，并非真实无损音质提升。投稿时请手动勾选 Hi-Res 无损音质。".to_string());

    fs::write(path, lines.join("\n"))?;

    let json_path = path.with_extension("json");
    let obj = serde_json::json!({
        "time": chrono::Local::now().to_rfc3339(),
        "main_dir": manifest.main_dir,
        "pinned": manifest.pinned_path,
        "output_dir": manifest.output_dir,
        "encoder": enc,
        "summary": manifest.summary(),
        "total_frames": manifest.total_frames,
        "total_seconds": manifest.total_seconds,
        "total_samples": manifest.total_samples,
        "items": manifest.items,
        "mkv": mkv,
        "mp4": mp4,
        "verify_mkv": notes_mkv,
        "verify_mp4": notes_mp4,
    });
    fs::write(json_path, serde_json::to_string_pretty(&obj)?)?;
    Ok(())
}
