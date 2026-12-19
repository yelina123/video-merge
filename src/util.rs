//! 通用工具：路径安全、原子落盘、日志缓冲、子进程封装。

use anyhow::{anyhow, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

/// Windows 下隐藏 FFmpeg 黑窗；Linux 下为空操作。
#[cfg(windows)]
pub fn no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
pub fn no_window(_cmd: &mut Command) {}

/// 若目标已存在，自动追加 _2 / _3 …，绝不静默覆盖。
pub fn unique_output_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("output");
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    for i in 2..10000 {
        let name = if ext.is_empty() {
            format!("{}_{}", stem, i)
        } else {
            format!("{}_{}.{}", stem, i, ext)
        };
        let candidate = parent.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    // 极端情况：加时间戳
    let ts = chrono::Local::now().format("%Y%m%d_%H%M%S");
    let name = if ext.is_empty() {
        format!("{}_{}", stem, ts)
    } else {
        format!("{}_{}.{}", stem, ts, ext)
    };
    parent.join(name)
}

/// 校验完成后原子转正：先写临时名，再 rename。
pub fn atomic_rename(tmp: &Path, final_path: &Path) -> Result<()> {
    if let Some(parent) = final_path.parent() {
        fs::create_dir_all(parent)?;
    }
    if final_path.exists() {
        return Err(anyhow!("目标文件已存在，拒绝覆盖: {}", final_path.display()));
    }
    fs::rename(tmp, final_path).map_err(|e| {
        anyhow!(
            "原子转正失败: {} -> {}: {}",
            tmp.display(),
            final_path.display(),
            e
        )
    })
}

/// 线程安全日志，UI 与后台都可写。
#[derive(Clone, Default)]
pub struct LogBuf {
    lines: Arc<Mutex<Vec<String>>>,
}

impl LogBuf {
    pub fn push(&self, level: &str, text: &str) {
        let ts = chrono::Local::now().format("%H:%M:%S");
        let line = format!("[{}] [{}] {}", ts, level, text);
        if let Ok(mut v) = self.lines.lock() {
            v.push(line);
            if v.len() > 2000 {
                v.remove(0);
            }
        }
    }

    pub fn info(&self, text: &str) {
        self.push("INFO", text);
    }

    pub fn warn(&self, text: &str) {
        self.push("WARN", text);
    }

    pub fn error(&self, text: &str) {
        self.push("ERROR", text);
    }

    pub fn tail(&self, n: usize) -> Vec<String> {
        self.lines
            .lock()
            .map(|v| v.iter().rev().take(n).rev().cloned().collect())
            .unwrap_or_default()
    }

    pub fn all(&self) -> Vec<String> {
        self.lines.lock().map(|v| v.clone()).unwrap_or_default()
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let content = self.all().join("\n");
        fs::write(path, content)?;
        Ok(())
    }
}

/// 在指定目录下创建本次任务的临时工作目录。
pub fn make_work_dir(base: &Path, tag: &str) -> Result<PathBuf> {
    let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S_%f");
    let dir = base.join(format!("_dji_merge_work_{}_{}", tag, stamp));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// 拼接 concat 清单时，按 FFmpeg 规则转义单引号。
pub fn concat_escape(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    format!("file '{}'", s.replace('\'', "'\\''"))
}

/// 定位随包 FFmpeg；优先程序旁 bin 目录，其次系统 PATH。
pub fn find_binary(name: &str) -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|x| x.to_path_buf()));
    if let Some(dir) = exe_dir {
        let candidate = if cfg!(windows) {
            dir.join("bin").join(format!("{}.exe", name))
        } else {
            dir.join("bin").join(name)
        };
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concat_escape_quotes() {
        let p = Path::new("C:/a b/DJI_'x'_0001.mp4");
        assert_eq!(concat_escape(p), "file 'C:/a b/DJI_'\\''x'\\''_0001.mp4'");
    }

    #[test]
    fn unique_path_adds_suffix() {
        let base = std::env::temp_dir().join(format!("dji_test_{}", std::process::id()));
        fs::create_dir_all(&base).unwrap();
        let f = base.join("out.mkv");
        let _ = fs::remove_file(&f);
        fs::write(&f, b"x").unwrap();
        let got = unique_output_path(&f);
        assert_eq!(got.file_name().unwrap(), "out_2.mkv");
        let _ = fs::remove_dir_all(&base);
    }
}
