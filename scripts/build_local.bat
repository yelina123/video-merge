@echo off
cd /d "%~dp0.."
echo ==^> cargo build --release
cargo build --release
echo ==^> 成品: target\release\dji-video-merge.exe
echo.
echo 手动打包: 将 exe 与 FFmpeg essentials 的 ffmpeg.exe/ffprobe.exe 放到 bin\ 目录
pause
