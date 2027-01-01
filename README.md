# Showtime

Play a local file in a Wayland session.

~~~sh
cargo install showtime --locked
showtime video.mp4
~~~

Build with Rust, a C compiler, pkg-config, Wayland, xkbcommon, ALSA and
libva development files. Install FFmpeg headers and matching static
libavformat.a, libavcodec.a, libswresample.a and libavutil.a in the
compiler and Rust native search paths. For a custom prefix, set
C_INCLUDE_PATH to its include directory and add -Lnative=/path/to/lib
to RUSTFLAGS. The bridge also links va-drm, va, asound and m.

The reference [FFmpeg 9.0.3 build](https://github.com/dsoyet/buildroot/blob/468b4782788d68040008466af18effd53358f56c/external/m14/build.sh)
uses static PIC libraries with autodetection and networking disabled.
It enables file input, MOV and Matroska demuxers, H.264, HEVC, VP9 and
AV1 parsers, decoders and VA-API accelerators, plus AAC, Opus and Vorbis
parsers and decoders and MP3 and FLAC decoders. Use VA-API with DRM
support. The reference libraries are licensed under LGPL-2.1-or-later.
No FFmpeg sources or libraries are bundled.

Playback requires Wayland, xkbcommon, ALSA, a VA driver for the selected
codec and access to /dev/dri/renderD128. The GPU and Vulkan driver must
support zero-copy import of the exported DRM PRIME buffers (NV12 or P010
with compatible modifiers). Codec support depends on the hardware and driver.

Media handling, timing and color conversion derive from [Gallery](https://github.com/dsoyet/gallery/tree/24e78ef75ccd7a1817b3ef730282e554d9c1dd3c).

GPL-3.0-or-later. The [original m14 source and history](https://github.com/dsoyet/buildroot/tree/860d866c5193a4c727a87fb5920d727f84b9f380/external/m14) remain available. Imported commits retain their source references. Third-party components retain their own licenses.
