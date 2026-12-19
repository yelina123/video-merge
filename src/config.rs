//! 固定配方常量。用户不可修改；如需调整，只改本文件并重新编译。

/// 输出画面宽度
pub const OUT_W: u32 = 1920;
/// 输出画面高度
pub const OUT_H: u32 = 1080;
/// 输出帧率（CFR）
pub const FPS: u64 = 30;
/// 照片槽位时长（秒）
pub const PHOTO_SECONDS: f64 = 2.0;
/// 照片槽位帧数 = 2.0 * 30
pub const PHOTO_FRAMES: u64 = 60;
/// 淡入 / 淡出时长（秒）
pub const FADE: f64 = 0.30;

/// 音频采样率
pub const SAMPLE_RATE: u32 = 48000;
/// 音频声道数
pub const CHANNELS: u32 = 2;
/// 输出位深（bit）
pub const BITS: u32 = 24;
/// 每帧对应采样数 = 48000 / 30
pub const SAMPLES_PER_FRAME: u64 = 1600;

/// 源视频标称帧率分子（30000/1001 ≈ 29.97）
pub const SRC_FPS_NUM: u64 = 30000;
/// 源视频标称帧率分母
pub const SRC_FPS_DEN: u64 = 1001;

/// 目标帧数换算分子：N = round_half_up(src_frames * 1001 / 1000)
pub const FRAME_RATIO_NUM: u64 = 1001;
/// 目标帧数换算分母
pub const FRAME_RATIO_DEN: u64 = 1000;

/// QSV 默认并发上限
pub const QSV_MAX_CONCURRENCY: usize = 6;
/// QSV 并发下限
pub const QSV_MIN_CONCURRENCY: usize = 2;
/// 软件编码并发上限
pub const SW_MAX_CONCURRENCY: usize = 3;

/// 主成片文件名后缀
pub const MKV_SUFFIX: &str = "_1080p_HiRes.mkv";
/// 备用成片文件名后缀
pub const MP4_SUFFIX: &str = "_1080p_HiRes_ALAC.mp4";

/// 配方一行说明（界面显示）
pub const RECIPE_LINE: &str =
    "1080p H.264 · 30fps · 照片 2.00s · 淡入/淡出 0.30s · FLAC 24bit/48kHz";

/// 目标帧数换算：round_half_up(src * 1001 / 1000)
pub fn target_frames(src_frames: u64) -> u64 {
    let num = src_frames * FRAME_RATIO_NUM;
    let den = FRAME_RATIO_DEN;
    // round half up: (num + den/2) / den
    (num + den / 2) / den
}

/// 目标采样数
pub fn slot_samples(frames: u64) -> u64 {
    frames * SAMPLES_PER_FRAME
}

/// 秒数格式化为 H:MM:SS
pub fn fmt_hms(seconds: f64) -> String {
    let total = seconds.round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    format!("{}:{:02}:{:02}", h, m, s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_frames_rounds_half_up() {
        assert_eq!(target_frames(1000), 1001);
        assert_eq!(target_frames(2000), 2002);
        // 2997*1001 = 2999997, +500 = 3000497, /1000 = 3000
        assert_eq!(target_frames(2997), 3000);
        assert_eq!(target_frames(0), 0);
    }

    #[test]
    fn slot_samples_math() {
        assert_eq!(slot_samples(60), 96000);
        assert_eq!(slot_samples(133350), 213360000);
    }

    #[test]
    fn fmt_hms_test() {
        assert_eq!(fmt_hms(4445.0), "1:14:05");
        assert_eq!(fmt_hms(0.0), "0:00:00");
    }
}
