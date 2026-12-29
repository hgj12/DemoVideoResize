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

/// Converts `input`, writing `<name>_improved.mp4` beside it. Never overwrites a file.
pub fn convert(
    ffmpeg: &Path,
    input: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f32),
) -> Result<PathBuf, Error> {
    let partial = output_path(input, "mp4.part");
    let mut result = run(ffmpeg, input, &partial, &[], cancel, &mut progress);
    if matches!(&result, Err(Error::Failed(log)) if log.contains("not divisible by 2")) {
        result = run(ffmpeg, input, &partial, EVEN_SIZE_ARGS, cancel, &mut progress);
    }
    let finished = result.and_then(|()| {
        let output = output_path(input, "mp4");
        fs::rename(&partial, &output)?;
        Ok(output)
    });
    if finished.is_err() {
        let _ = fs::remove_file(&partial);
    }
    finished
}

/// First unused `<name>_improved.<ext>`, `<name>_improved_2.<ext>`, ...
fn output_path(input: &Path, ext: &str) -> PathBuf {
    (1u32..)
        .map(|n| {
            let mut name = OsString::from(input.file_stem().unwrap_or_default());
            name.push("_improved");
            if n > 1 {
                name.push(format!("_{n}"));
            }
            name.push(format!(".{ext}"));
            input.with_file_name(name)
        })
        .find(|p| !p.exists())
        .expect("an unused file name")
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
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-nostdin", "-nostats", "-progress", "pipe:1", "-y", "-i"])
        .arg(input)
        .args(ENCODE_ARGS)
        .args(extra)
        .args(["-f", "mp4"])
        .arg(output)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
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

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(output_path(&input, "mp4"), dir.join("My clip.v1_improved.mp4"));
        fs::write(dir.join("My clip.v1_improved.mp4"), "").unwrap();
        assert_eq!(output_path(&input, "mp4"), dir.join("My clip.v1_improved_2.mp4"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
