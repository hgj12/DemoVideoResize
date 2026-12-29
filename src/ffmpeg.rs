//! Finds the ffmpeg that ships with the app.

use std::{io, path::PathBuf};

/// Unpacks the embedded ffmpeg on first use, then reuses that copy.
#[cfg(feature = "embed-ffmpeg")]
pub fn locate() -> io::Result<PathBuf> {
    use std::{env, fs};
    static PACKED: &[u8] = include_bytes!("../vendor/ffmpeg.gz");

    // The gzip trailer holds the CRC-32 and size of the unpacked file.
    let trailer: [u8; 8] = PACKED[PACKED.len() - 8..].try_into().expect("8 bytes");
    let id = u64::from_le_bytes(trailer);
    let size = u64::from(u32::from_le_bytes(trailer[4..].try_into().expect("4 bytes")));

    let dir = env::var_os("LOCALAPPDATA")
        .map_or_else(env::temp_dir, PathBuf::from)
        .join("VideoImprover");
    let path = dir.join(format!("ffmpeg-{id:016x}{}", env::consts::EXE_SUFFIX));
    if fs::metadata(&path).is_ok_and(|m| m.len() == size) {
        return Ok(path);
    }
    fs::create_dir_all(&dir)?;
    let partial = dir.join(format!("ffmpeg-{}.part", std::process::id()));
    let mut file = fs::File::create(&partial)?;
    io::copy(&mut flate2::read::GzDecoder::new(PACKED), &mut file)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o755))?;
    }
    drop(file);
    fs::rename(&partial, &path)?;
    Ok(path)
}

/// Uses the ffmpeg beside this executable (as in the Mac app), or one on PATH in development.
#[cfg(not(feature = "embed-ffmpeg"))]
pub fn locate() -> io::Result<PathBuf> {
    let name = format!("ffmpeg{}", std::env::consts::EXE_SUFFIX);
    let bundled = std::env::current_exe()?.with_file_name(&name);
    Ok(if bundled.exists() { bundled } else { name.into() })
}
