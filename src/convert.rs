//! Runs the bundled ffmpeg on one file.

use std::{
    ffi::OsString,
    fs, io,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
};

const ENCODE_ARGS: &[&str] = &[
    "-c:v", "libx264",
    "-preset", "medium",
    "-crf", "23",
    "-profile:v", "high",
    "-level", "4.2",
    "-pix_fmt", "yuv420p",
    "-c:a", "aac",
    "-b:a", "160k",
    "-movflags", "+faststart",
];

/// H.264 in yuv420p needs even dimensions, which screen recordings often lack.
const EVEN_SIZE_ARGS: &[&str] = &["-vf", "crop=trunc(iw/2)*2:trunc(ih/2)*2"];

#[derive(Debug)]
pub enum Error {
    Cancelled,
    Failed(String),
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Failed(e.to_string())
    }
}

/// Width and height of the video in `input`, if ffmpeg can read it.
pub fn video_size(ffmpeg: &Path, input: &Path) -> Option<(u32, u32)> {
    let mut cmd = command(ffmpeg);
    // Without an output ffmpeg describes the input, then exits with an error.
    let out = cmd.args(["-hide_banner", "-nostdin", "-i"]).arg(input).output().ok()?;
    String::from_utf8_lossy(&out.stderr).lines().find_map(parse_size)
}

/// Filter that makes the shorter side `target` pixels, for landscape and portrait alike.
/// `-2` keeps the shape and rounds the other side to an even number.
fn scale_filter(target: u32) -> String {
    format!("scale=w='if(lt(iw,ih),{target},-2)':h='if(lt(iw,ih),-2,{target})'")
}

/// Converts `input`, writing `<name>_improved.mp4` to `folder`, or beside the original if `None`.
/// Never overwrites a file.
/// `resolution` is the new length of the shorter side; `None` keeps the original size.
pub fn convert(
    ffmpeg: &Path,
    input: &Path,
    folder: Option<&Path>,
    resolution: Option<u32>,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f32),
) -> Result<PathBuf, Error> {
    let partial = output_path(input, folder, "mp4.part");
    let scale = resolution.map(scale_filter);
    let resize: Vec<&str> = scale.iter().flat_map(|f| ["-vf", f]).collect();
    let mut result = run(ffmpeg, input, &partial, &resize, cancel, &mut progress);
    if matches!(&result, Err(Error::Failed(log)) if log.contains("not divisible by 2")) {
        result = run(ffmpeg, input, &partial, EVEN_SIZE_ARGS, cancel, &mut progress);
    }
    let finished = result.and_then(|()| {
        let output = output_path(input, folder, "mp4");
        fs::rename(&partial, &output)?;
        Ok(output)
    });
    if finished.is_err() {
        let _ = fs::remove_file(&partial);
    }
    finished
}

/// First unused `<name>_improved.<ext>`, `<name>_improved_2.<ext>`, ...
fn output_path(input: &Path, folder: Option<&Path>, ext: &str) -> PathBuf {
    (1u32..)
        .map(|n| {
            let mut name = OsString::from(input.file_stem().unwrap_or_default());
            name.push("_improved");
            if n > 1 {
                name.push(format!("_{n}"));
            }
            name.push(format!(".{ext}"));
            match folder {
                Some(folder) => folder.join(name),
                None => input.with_file_name(name),
            }
        })
        .find(|p| !p.exists())
        .expect("an unused file name")
}

fn command(ffmpeg: &Path) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(ffmpeg);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn run(
    ffmpeg: &Path,
    input: &Path,
    output: &Path,
    extra: &[&str],
    cancel: &AtomicBool,
    progress: &mut impl FnMut(f32),
) -> Result<(), Error> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    let mut cmd = command(ffmpeg);
    cmd.args(["-hide_banner", "-nostdin", "-nostats", "-progress", "pipe:1", "-y", "-i"])
        .arg(input)
        .args(ENCODE_ARGS)
        .args(extra)
        .args(["-f", "mp4"])
        .arg(output)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| Error::Failed(format!("Could not start the converter: {e}")))?;

    let duration_us = Arc::new(AtomicU64::new(0));
    let stderr = child.stderr.take().expect("piped stderr");
    let log = thread::spawn({
        let duration_us = Arc::clone(&duration_us);
        move || {
            let mut lines = Vec::new();
            for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
                let line = String::from_utf8_lossy(&line).trim().to_owned();
                if let Some(us) = parse_duration(&line) {
                    duration_us.fetch_max(us, Ordering::Relaxed);
                }
                // Keep the end of the log, where errors are.
                if lines.len() == 30 {
                    lines.remove(0);
                }
                lines.push(line);
            }
            lines.join("\n")
        }
    });

    // ffmpeg reports about twice a second, so this loop also notices a cancel.
    let stdout = child.stdout.take().expect("piped stdout");
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            break;
        }
        let done = line.strip_prefix("out_time_us=").and_then(|v| v.parse::<u64>().ok());
        let total = duration_us.load(Ordering::Relaxed);
        if let Some(done) = done
            && total > 0
        {
            progress((done as f32 / total as f32).min(1.0));
        }
    }
    let status = child.wait()?;
    let log = log.join().unwrap_or_default();
    if cancel.load(Ordering::Relaxed) {
        Err(Error::Cancelled)
    } else if status.success() {
        Ok(())
    } else {
        Err(Error::Failed(log))
    }
}

/// Microseconds from ffmpeg's `Duration: HH:MM:SS.ss, start: ...` line.
fn parse_duration(line: &str) -> Option<u64> {
    let time = line.strip_prefix("Duration: ")?.split(',').next()?;
    let mut seconds = 0.0;
    for part in time.split(':') {
        seconds = seconds * 60.0 + part.parse::<f64>().ok()?;
    }
    Some((seconds * 1e6) as u64)
}

/// Size from ffmpeg's `Stream #0:0: Video: h264 (High), yuv420p, 1920x1080 [SAR ...], ...` line.
fn parse_size(line: &str) -> Option<(u32, u32)> {
    let (_, details) = line.trim().strip_prefix("Stream #")?.split_once(" Video: ")?;
    details.split([' ', ',']).find_map(|word| {
        let (w, h) = word.split_once('x')?;
        // Skips codec tags such as 0x31637661.
        Some((w.parse().ok().filter(|w| *w > 0)?, h.parse().ok()?))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_video_size() {
        let line = "  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(tv, bt709), 3840x2160 [SAR 1:1 DAR 16:9], 30 fps";
        assert_eq!(parse_size(line), Some((3840, 2160)));
        assert_eq!(parse_size("Stream #0:1: Audio: aac (mp4a / 0x6134706D), 48000 Hz"), None);
    }

    #[test]
    fn reads_duration() {
        assert_eq!(
            parse_duration("Duration: 01:02:03.50, start: 0.0, bitrate: 9 kb/s"),
            Some(3_723_500_000)
        );
        assert_eq!(parse_duration("Duration: N/A, bitrate: N/A"), None);
    }

    #[test]
    fn never_reuses_an_existing_name() {
        let dir = std::env::temp_dir().join(format!("video-improver-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("My clip.v1.mov");
        assert_eq!(output_path(&input, None, "mp4"), dir.join("My clip.v1_improved.mp4"));
        fs::write(dir.join("My clip.v1_improved.mp4"), "").unwrap();
        assert_eq!(output_path(&input, None, "mp4"), dir.join("My clip.v1_improved_2.mp4"));
        let other = dir.join("other");
        assert_eq!(output_path(&input, Some(&other), "mp4"), other.join("My clip.v1_improved.mp4"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
