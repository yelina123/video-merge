//! 极简单窗口界面：选择目录 / 置顶视频 → 开始 → 实时进度 → 结果。

use eframe::egui;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

use crate::config;
use crate::pipeline::{self, Msg, PipelineResult, RunOptions};

#[cfg(windows)]
fn pick_folder() -> Option<PathBuf> {
    rfd::FileDialog::new().pick_folder()
}
#[cfg(not(windows))]
fn pick_folder() -> Option<PathBuf> {
    None
}

#[cfg(windows)]
fn pick_video() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .add_filter("视频", &["mp4"])
        .pick_file()
}
#[cfg(not(windows))]
fn pick_video() -> Option<PathBuf> {
    None
}

fn open_folder(p: &Path) {
    #[cfg(windows)]
    let _ = Command::new("explorer").arg(p).spawn();
    #[cfg(not(windows))]
    let _ = Command::new("xdg-open").arg(p).spawn();
}

pub struct App {
    main_dir: String,
    pinned: String,
    output_dir: String,
    running: bool,
    cancel: Arc<AtomicBool>,
    rx: Option<Receiver<Msg>>,
    stage_percent: f32,
    encoding: bool,
    clip_progress: Vec<u64>,
    total_frames: u64,
    status: String,
    logs: Vec<String>,
    log_open: bool,
    result: Option<PipelineResult>,
    error: Option<String>,
    summary: String,
}

impl Default for App {
    fn default() -> Self {
        Self {
            main_dir: String::new(),
            pinned: String::new(),
            output_dir: String::new(),
            running: false,
            cancel: Arc::new(AtomicBool::new(false)),
            rx: None,
            stage_percent: 0.0,
            encoding: false,
            clip_progress: Vec::new(),
            total_frames: 0,
            status: "准备就绪。选择主素材文件夹后点击开始制作。".into(),
            logs: Vec::new(),
            log_open: false,
            result: None,
            error: None,
            summary: String::new(),
        }
    }
}

impl App {
    pub fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        Self::default()
    }

    fn drain(&mut self) {
        let mut msgs = Vec::new();
        if let Some(rx) = &self.rx {
            while let Ok(m) = rx.try_recv() {
                msgs.push(m);
            }
        }
        for m in msgs {
            match m {
                Msg::Stage { text, percent } => {
                    self.status = text.clone();
                    self.stage_percent = percent;
                    self.encoding = percent == 10.0;
                    self.logs.push(format!("[阶段] {} ({}%)", text, percent as u8));
                }
                Msg::Log { level, text } => {
                    self.logs.push(format!("[{}] {}", level, text));
                    if level == "ERROR" {
                        self.log_open = true;
                    }
                }
                Msg::ManifestReady { summary, total_frames, clip_count } => {
                    self.summary = summary.clone();
                    self.status = summary;
                    self.total_frames = total_frames;
                    self.clip_progress = vec![0; clip_count];
                }
                Msg::ClipProgress { idx, frames } => {
                    if idx < self.clip_progress.len() {
                        self.clip_progress[idx] = frames;
                    }
                }
                Msg::Finished { result } => {
                    self.running = false;
                    self.encoding = false;
                    match result {
                        Ok(r) => {
                            self.status = "制作完成。".into();
                            self.stage_percent = 100.0;
                            self.result = Some(r);
                        }
                        Err(e) => {
                            self.status = format!("制作失败：{}", e);
                            self.error = Some(e);
                            self.log_open = true;
                            self.stage_percent = 0.0;
                        }
                    }
                }
                Msg::Cancelled => {
                    self.running = false;
                    self.encoding = false;
                    self.status = "已取消，本次临时文件已清理。".into();
                    self.logs.push("[信息] 用户取消".into());
                    self.stage_percent = 0.0;
                }
            }
        }
    }

    fn progress(&self) -> f32 {
        if self.encoding && self.total_frames > 0 && !self.clip_progress.is_empty() {
            let done: u64 = self.clip_progress.iter().sum();
            let ratio = (done as f64 / self.total_frames as f64).clamp(0.0, 1.0);
            return (10.0 + 70.0 * ratio) as f32;
        }
        self.stage_percent
    }

    fn start(&mut self) {
        if self.running {
            return;
        }
        let main = PathBuf::from(self.main_dir.trim());
        let pinned = if self.pinned.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(self.pinned.trim()))
        };
        let out = if self.output_dir.trim().is_empty() {
            default_output_dir(&main)
        } else {
            PathBuf::from(self.output_dir.trim())
        };

        if !main.is_dir() {
            self.error = Some("主素材文件夹不存在或不是目录。".into());
            self.log_open = true;
            return;
        }
        if let Some(p) = &pinned {
            if !p.is_file() {
                self.error = Some("置顶视频不存在或不是文件。".into());
                self.log_open = true;
                return;
            }
        }
        if let Err(e) = std::fs::create_dir_all(&out) {
            self.error = Some(format!("无法创建输出文件夹：{}", e));
            self.log_open = true;
            return;
        }
        self.output_dir = out.to_string_lossy().into_owned();

        self.error = None;
        self.result = None;
        self.logs.clear();
        self.log_open = false;
        self.stage_percent = 0.0;
        self.clip_progress.clear();
        self.running = true;
        self.cancel.store(false, Ordering::Relaxed);

        let (tx, rx) = channel();
        self.rx = Some(rx);
        let opts = RunOptions {
            main_dir: main,
            pinned,
            output_dir: out,
        };
        pipeline::spawn(opts, tx, self.cancel.clone());
    }

    fn cancel(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.status = "正在取消，等待子进程退出…".into();
    }
}

fn default_output_dir(main: &Path) -> PathBuf {
    let name = main.file_name().and_then(|x| x.to_str()).unwrap_or("DJI_素材");
    main.parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!("{}_成片", name))
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // 制作中关闭窗口：先取消任务并阻止本次关闭
        if ui.ctx().input(|i| i.viewport().close_requested()) {
            if self.running {
                self.cancel.store(true, Ordering::Relaxed);
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
        }
        self.drain();
            ui.heading("DJI 素材自动成片");
            ui.separator();

            ui.horizontal(|ui| {
                ui.label("主素材文件夹：");
                ui.add_enabled(!self.running, egui::TextEdit::singleline(&mut self.main_dir)
                    .desired_width(360.0));
                if ui.add_enabled(!self.running, egui::Button::new("选择文件夹…")).clicked() {
                    if let Some(p) = pick_folder() {
                        self.main_dir = p.to_string_lossy().into_owned();
                        self.output_dir = default_output_dir(&p).to_string_lossy().into_owned();
                    }
                }
            });

            ui.horizontal(|ui| {
                ui.label("置顶视频（可选）：");
                ui.add_enabled(!self.running, egui::TextEdit::singleline(&mut self.pinned)
                    .desired_width(300.0));
                if ui.add_enabled(!self.running, egui::Button::new("选择视频…")).clicked() {
                    if let Some(p) = pick_video() {
                        self.pinned = p.to_string_lossy().into_owned();
                    }
                }
                if ui.add_enabled(!self.running, egui::Button::new("清除")).clicked() {
                    self.pinned.clear();
                }
            });

            ui.horizontal(|ui| {
                ui.label("输出文件夹：");
                ui.add_enabled(!self.running, egui::TextEdit::singleline(&mut self.output_dir)
                    .desired_width(360.0));
                if ui.add_enabled(!self.running, egui::Button::new("选择…")).clicked() {
                    if let Some(p) = pick_folder() {
                        self.output_dir = p.to_string_lossy().into_owned();
                    }
                }
            });

            ui.add_space(4.0);
            ui.label(egui::RichText::new(config::RECIPE_LINE).small().weak());
            if !self.summary.is_empty() {
                ui.label(egui::RichText::new(&self.summary).small().color(egui::Color32::from_rgb(80, 170, 120)));
            }
            ui.add_space(6.0);

            ui.horizontal(|ui| {
                let btn = if self.running {
                    egui::Button::new("取消")
                } else {
                    egui::Button::new("开始制作").fill(egui::Color32::from_rgb(40, 110, 200))
                };
                if ui.add(btn).clicked() {
                    if self.running {
                        self.cancel();
                    } else {
                        self.start();
                    }
                }
                if ui.button("打开输出文件夹").clicked() {
                    let p = if self.output_dir.trim().is_empty() {
                        default_output_dir(Path::new(self.main_dir.trim()))
                    } else {
                        PathBuf::from(self.output_dir.trim())
                    };
                    open_folder(&p);
                }
            });

            ui.add_space(6.0);
            let p = (self.progress() / 100.0).clamp(0.0, 1.0);
            ui.add(egui::ProgressBar::new(p).show_percentage().animate(self.running));
            ui.label(&self.status);

            if let Some(e) = &self.error {
                ui.colored_label(egui::Color32::RED, format!("错误：{}", e));
            }

            if let Some(r) = &self.result {
                ui.separator();
                ui.colored_label(egui::Color32::from_rgb(80, 170, 120), "制作完成");
                ui.label(format!("主成片：{}", r.mkv.display()));
                ui.label(format!("上传备用：{}", r.mp4.display()));
                ui.label(format!("制作报告：{}", r.report.display()));
                ui.label(egui::RichText::new(
                    "提示：音源取自视频内置音轨（多为 AAC 有损），强制封装为 24bit/48kHz 无损格式，仅为满足 B 站 Hi-Res 门槛、避免平台二次压音频，并非真实无损提升；投稿时请手动勾选 Hi-Res 无损音质。"
                ).small().weak());
            }

            ui.add_space(6.0);
            egui::CollapsingHeader::new("日志")
                .default_open(self.log_open)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical().max_height(160.0).show(ui, |ui| {
                        for l in &self.logs {
                            ui.label(egui::RichText::new(l).small());
                        }
                    });
                });
    }
}
