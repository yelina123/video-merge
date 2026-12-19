//! 后台制作流水线：扫描 → 音频母版 → 并发编码 → 拼接封装 → 校验 → 落盘。

use anyhow::{anyhow, Result};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;

use crate::config;
use crate::ffmpeg::{
    alac_args, audio_flac_args, concat_list, detect_encoder, mux_args, photo_encode_args,
    preprocess_photo, run_plain, run_with_progress, video_encode_args,
};
use crate::model::{EncoderKind, Manifest, MediaKind};
use crate::report::write_report;
use crate::scan::build_manifest;
use crate::util::{atomic_rename, make_work_dir, unique_output_path, LogBuf};
use crate::verify::{pcm_hash, verify_clip, verify_final};

#[derive(Debug, Clone)]
pub enum Msg {
    Stage { text: String, percent: f32 },
    Log { level: String, text: String },
    ManifestReady { summary: String, total_frames: u64, clip_count: usize },
    ClipProgress { idx: usize, frames: u64 },
    Finished { result: Result<PipelineResult, String> },
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub main_dir: PathBuf,
    pub pinned: Option<PathBuf>,
    pub output_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct PipelineResult {
    pub mkv: PathBuf,
    pub mp4: PathBuf,
    pub report: PathBuf,
    pub log_file: PathBuf,
    pub summary: String,
}

fn send_log(tx: &Sender<Msg>, log: &LogBuf, level: &str, text: &str) {
    log.push(level, text);
    let _ = tx.send(Msg::Log { level: level.to_string(), text: text.to_string() });
}

fn stage(tx: &Sender<Msg>, text: &str, percent: f32) {
    let _ = tx.send(Msg::Stage { text: text.to_string(), percent });
}

/// 启动后台制作线程，UI 线程立即返回。
pub fn spawn(opts: RunOptions, tx: Sender<Msg>, cancel: Arc<AtomicBool>) {
    thread::spawn(move || {
        let result = run(&opts, &tx, &cancel);
        match result {
            Ok(r) => {
                let _ = tx.send(Msg::Finished { result: Ok(r) });
            }
            Err(e) if e == "CANCELLED" => {
                let _ = tx.send(Msg::Cancelled);
            }
            Err(e) => {
                let _ = tx.send(Msg::Finished { result: Err(e) });
            }
        }
    });
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(anyhow!("CANCELLED"))
    } else {
        Ok(())
    }
}

fn run(opts: &RunOptions, tx: &Sender<Msg>, cancel: &Arc<AtomicBool>) -> Result<PipelineResult, String> {
    let log = LogBuf::default();
    let work_base = opts.output_dir.parent().unwrap_or(&opts.output_dir);
    let work = make_work_dir(work_base, "dji")
        .map_err(|e| format!("无法创建临时工作目录：{}", e))?;
    let result = run_inner(opts, tx, cancel, &log, &work);
    if result.is_err() || cancel.load(Ordering::Relaxed) {
        let _ = fs::remove_dir_all(&work);
    }
    result
}

fn run_inner(
    opts: &RunOptions,
    tx: &Sender<Msg>,
    cancel: &Arc<AtomicBool>,
    log: &LogBuf,
    work: &Path,
) -> Result<PipelineResult, String> {
    let maperr = |e: anyhow::Error| e.to_string();

    // 1. 扫描与预检
    stage(tx, "正在扫描与预检素材…", 1.0);
    let manifest: Manifest = build_manifest(&opts.main_dir, opts.pinned.as_deref(), &opts.output_dir)
        .map_err(maperr)?;
    send_log(tx, log, "INFO", &format!("预检完成：{}", manifest.summary()));
    let _ = tx.send(Msg::ManifestReady {
        summary: manifest.summary(),
        total_frames: manifest.total_frames,
        clip_count: manifest.items.len(),
    });

    let folder = opts.main_dir.file_name().and_then(|x| x.to_str())
        .unwrap_or("DJI_素材").to_string();
    let mkv_final = unique_output_path(&opts.output_dir.join(format!("{}{}", folder, config::MKV_SUFFIX)));
    let mp4_final = unique_output_path(&opts.output_dir.join(format!("{}{}", folder, config::MP4_SUFFIX)));
    send_log(tx, log, "INFO", &format!("主成片：{}", mkv_final.display()));
    send_log(tx, log, "INFO", &format!("上传备用：{}", mp4_final.display()));

    // 2. 编码器探测
    let enc = detect_encoder();
    send_log(tx, log, "INFO", &format!("编码器：{}", enc.as_str()));
    if enc == EncoderKind::OpenH264 {
        send_log(tx, log, "WARN", "未检测到 QSV/libx264，使用兼容模式（Baseline profile）");
    }

    // 3. 音频母版
    check_cancel(cancel).map_err(maperr)?;
    stage(tx, "正在生成无损音频母版（FLAC 24bit/48kHz）…", 3.0);
    let flac = work.join("master.flac");
    let a_args = audio_flac_args(&manifest.items, &flac);
    run_plain(&a_args, &work.join("audio_master.log"), cancel).map_err(maperr)?;
    send_log(tx, log, "INFO", "音频母版生成完成");

    // 4. 照片预处理
    check_cancel(cancel).map_err(maperr)?;
    stage(tx, "正在预处理照片…", 9.0);
    let mut photos: std::collections::HashMap<usize, PathBuf> = std::collections::HashMap::new();
    for (i, it) in manifest.items.iter().enumerate() {
        if it.kind == MediaKind::Photo {
            let png = preprocess_photo(&it.path, work, i).map_err(maperr)?;
            photos.insert(i, png);
        }
    }

    // 5. 并发编码
    check_cancel(cancel).map_err(maperr)?;
    stage(tx, "正在编码片段…", 10.0);
    let cpus = thread::available_parallelism().map(|x| x.get()).unwrap_or(4);
    let concurrency = match enc {
        EncoderKind::Qsv => (cpus / 3 + 1).clamp(config::QSV_MIN_CONCURRENCY, config::QSV_MAX_CONCURRENCY),
        EncoderKind::X264 => (cpus / 4 + 1).clamp(2, config::SW_MAX_CONCURRENCY),
        EncoderKind::OpenH264 => 2,
    };
    send_log(tx, log, "INFO", &format!("并发编码数：{}", concurrency));

    let total = manifest.items.len();
    let queue = Arc::new(Mutex::new(VecDeque::from((0..total).collect::<Vec<usize>>())));
    let clips = Arc::new(Mutex::new(vec![PathBuf::new(); total]));
    let items = Arc::new(manifest.items.clone());
    let photos = Arc::new(photos);
    let work_arc = Arc::new(work.to_path_buf());
    let mut handles = Vec::new();

    for _ in 0..concurrency {
        let queue = queue.clone();
        let clips = clips.clone();
        let items = items.clone();
        let photos = photos.clone();
        let work = work_arc.clone();
        let tx = tx.clone();
        let cancel = cancel.clone();
        let enc = enc;
        handles.push(thread::spawn(move || -> Result<()> {
            loop {
                check_cancel(&cancel)?;
                let idx = match queue.lock().unwrap().pop_front() {
                    Some(i) => i,
                    None => break,
                };
                let it = &items[idx];
                let tmp = work.join(format!("clip_{:04}.tmp.mp4", idx));
                let final_clip = work.join(format!("clip_{:04}.mp4", idx));
                let args = match it.kind {
                    MediaKind::Video => video_encode_args(it, &tmp, enc),
                    MediaKind::Photo => {
                        let png = photos.get(&idx)
                            .ok_or_else(|| anyhow!("照片 {} 未预处理", it.name))?;
                        photo_encode_args(png, it, &tmp, enc)
                    }
                };
                let log_path = work.join(format!("clip_{:04}.log", idx));
                let mut last_err = None;
                for attempt in 0..2 {
                    let tx2 = tx.clone();
                    match run_with_progress(&args, &log_path, &cancel, |n| {
                        let _ = tx2.send(Msg::ClipProgress { idx, frames: n });
                    }) {
                        Ok(_) => { last_err = None; break; }
                        Err(e) => {
                            last_err = Some(e);
                            if cancel.load(Ordering::Relaxed) {
                                break;
                            }
                            if attempt == 0 {
                                let _ = tx.send(Msg::Log {
                                    level: "WARN".into(),
                                    text: format!("片段 {} 编码失败，重试一次", it.name),
                                });
                            }
                        }
                    }
                }
                if let Some(e) = last_err {
                    return Err(anyhow!("片段 {} 编码失败：{}", it.name, e));
                }
                check_cancel(&cancel)?;
                verify_clip(&tmp, it, enc).map_err(|e| anyhow!("片段 {}：{}", it.name, e))?;
                atomic_rename(&tmp, &final_clip)
                    .map_err(|e| anyhow!("片段 {} 转正失败：{}", it.name, e))?;
                clips.lock().unwrap()[idx] = final_clip;
                let _ = tx.send(Msg::Log {
                    level: "INFO".into(),
                    text: format!("片段 {} 完成（{} 帧）", it.name, it.target_frames),
                });
            }
            Ok(())
        }));
    }

    for h in handles {
        match h.join() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(e.to_string()),
            Err(_) => return Err("编码线程异常退出".into()),
        }
    }
    check_cancel(cancel).map_err(maperr)?;

    let clip_vec = clips.lock().unwrap().clone();
    if clip_vec.iter().any(|p| p.as_os_str().is_empty()) {
        return Err("存在未完成的片段".into());
    }

    // 6. 拼接与封装
    check_cancel(cancel).map_err(maperr)?;
    stage(tx, "正在拼接并封装成片…", 80.0);
    let concat = work.join("concat.txt");
    fs::write(&concat, concat_list(&clip_vec)).map_err(|e| format!("写入 concat 清单失败：{}", e))?;

    let title = format!("{} - 1080p H.264 + Hi-Res FLAC", folder);
    let mkv_tmp = work.join("final.mkv");
    let m_args = mux_args(&concat, &flac, &title, &mkv_tmp, false);
    run_plain(&m_args, &work.join("mux_mkv.log"), cancel).map_err(maperr)?;
    send_log(tx, log, "INFO", "主成片封装完成");

    let alac = work.join("master.m4a");
    let al_args = alac_args(&flac, &alac);
    run_plain(&al_args, &work.join("alac.log"), cancel).map_err(maperr)?;

    let mp4_tmp = work.join("final.mp4");
    let p_args = mux_args(&concat, &alac, &title, &mp4_tmp, true);
    run_plain(&p_args, &work.join("mux_mp4.log"), cancel).map_err(maperr)?;
    send_log(tx, log, "INFO", "备用成片封装完成");

    // 7. 校验
    check_cancel(cancel).map_err(maperr)?;
    stage(tx, "正在校验成片并完整解码…", 90.0);
    let notes_mkv = verify_final(&mkv_tmp, &manifest, false, cancel, work).map_err(maperr)?;
    send_log(tx, log, "INFO", "主成片校验通过");
    let notes_mp4 = verify_final(&mp4_tmp, &manifest, true, cancel, work).map_err(maperr)?;
    send_log(tx, log, "INFO", "备用成片校验通过");

    let h1 = pcm_hash(&mkv_tmp).map_err(maperr)?;
    let h2 = pcm_hash(&mp4_tmp).map_err(maperr)?;
    if h1 != h2 {
        return Err(format!("FLAC 与 ALAC 解码后的 PCM 不一致（{} != {}）", h1, h2));
    }
    send_log(tx, log, "INFO", "FLAC/ALAC 解码 PCM 字节一致");

    // 8. 报告与原子落盘
    check_cancel(cancel).map_err(maperr)?;
    stage(tx, "正在写入报告与成品…", 97.0);
    let report_tmp = work.join("制作报告.txt");
    write_report(
        &report_tmp, &manifest, &mkv_final, &mp4_final, enc.as_str(),
        &notes_mkv, &notes_mp4,
    ).map_err(|e| format!("写入报告失败：{}", e))?;

    atomic_rename(&mkv_tmp, &mkv_final).map_err(|e| format!("主成片落盘失败：{}", e))?;
    atomic_rename(&mp4_tmp, &mp4_final).map_err(|e| format!("备用成片落盘失败：{}", e))?;
    let report_final = unique_output_path(&opts.output_dir.join("制作报告.txt"));
    atomic_rename(&report_tmp, &report_final).map_err(|e| format!("报告落盘失败：{}", e))?;

    let log_file = opts.output_dir.join("制作日志.txt");
    log.save_to(&log_file).map_err(|e| format!("保存日志失败：{}", e))?;

    let _ = fs::remove_dir_all(work);

    stage(tx, "制作完成", 100.0);
    Ok(PipelineResult {
        mkv: mkv_final,
        mp4: mp4_final,
        report: report_final,
        log_file,
        summary: manifest.summary(),
    })
}
