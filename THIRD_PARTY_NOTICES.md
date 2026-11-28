# Third-Party Notices

## FFmpeg (LGPL v3 or later)

XinScreen dynamically links against prebuilt LGPL-licensed FFmpeg shared libraries (`avformat`, `avcodec`, `avutil`, and their dependencies) for Matroska (`.partial.mkv`) muxing and lossless MP4 remuxing.

- **Upstream Project**: https://ffmpeg.org/ ([commit a8029b6528](https://github.com/FFmpeg/FFmpeg/commit/a8029b6528))
- **Binary Distribution**: [FFmpeg-Builds](https://github.com/FFmpeg-Builds/FFmpeg-Builds) (`autobuild-2026-11-27-12-42`)
- **Asset**: `ffmpeg-n8.1.3-41-ga8029b6528-win64-lgpl-shared-8.1.zip`
- **SHA-256**: `bb63313643f91add6ab97f546c216b07378476f4953f983c9e1c8875f4ff9558`
- **Download URL**: `https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/autobuild-2026-11-27-12-42/ffmpeg-n8.1.3-41-ga8029b6528-win64-lgpl-shared-8.1.zip`
- **Compliance**:
  - This distribution is built with `--enable-version3` and `--enable-shared`, without `--enable-gpl` and without `--enable-nonfree` (license text in `vendor/ffmpeg-lgpl/LICENSE.txt`).
  - XinScreen links against the shared DLLs dynamically, allowing end users to replace compatible `avformat`/`avcodec`/`avutil` DLLs in the application directory.
  - Matching FFmpeg source code, patches, build scripts, and exact `--buildconf` flags are available from the BtbN FFmpeg-Builds release tag above and `vendor/ffmpeg-lgpl/LICENSE.txt`.
