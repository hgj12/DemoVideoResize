# Video Improver

A small, free app for Mac and Windows that turns videos into compact, web-ready MP4 files.
It works fully offline: FFmpeg is included, and nothing else needs to be installed.

## Use

1. Open the app.
2. Drop in one or more videos, or click to choose them.
3. To shrink a large video, pick a smaller size from its **Resolution** menu. The menu lists only
   sizes below the original, so a video is never enlarged.
4. New files are saved next to each original. To save them elsewhere, click **Change folder**.
5. Click **Convert** to create `Name_improved.mp4`. Existing files are never overwritten.

## Install

Release downloads are on the [Releases page](../../releases/latest).

**Mac** (macOS 11 or later, Apple silicon and Intel): open `VideoImprover-Mac.dmg` and drag
Video Improver to Applications. The app has no paid Apple developer signature, so macOS blocks
the first launch. Open it once, dismiss the warning, then go to
**System Settings → Privacy & Security** and click **Open Anyway**.

**Windows** (64-bit, Windows 10 or later): run `VideoImprover-Windows.exe`; there is no installer.
If SmartScreen appears, click **More info → Run anyway**.

## What it runs

```
ffmpeg -i INPUT -c:v libx264 -preset medium -crf 23 -profile:v high -level 4.2 \
  -pix_fmt yuv420p -c:a aac -b:a 160k -movflags +faststart OUTPUT.mp4
```

Choosing a smaller resolution adds a `scale` filter that keeps the video's shape. "1080p" means the
shorter side becomes 1080 pixels, so portrait videos work too.

If the width or height is an odd number, which H.264 can't store in this format, it also crops
one pixel from that side.

## Develop

`cargo run` uses the `ffmpeg` on your PATH. GitHub Actions builds and tests both apps on every
push. Pushing a tag such as `v1.0.0` publishes them as a release.

FFmpeg is GPL software; see [packaging/THIRD-PARTY.txt](packaging/THIRD-PARTY.txt).
