# Showtime

Showtime is a local video player in dsoyet/player. Use showtime for the
Cargo package, executable and Wayland app ID and Showtime for the title.
Run showtime FILE. Preserve controls, Wayland-only winit, Vulkan, VA-API
hardware decoding, zero-copy DRM PRIME interop and ALSA playback.

Ship the C bridge, build script and WGSL source. Link system-provided
static FFmpeg libraries (avformat, avcodec, swresample and avutil) with
libva-drm, libva, ALSA and libm. Never fetch or bundle FFmpeg.

Publish on crates.io with Cargo.lock and registry dependencies. License
the application under GPL-3.0-or-later with the GPLv3 text in LICENSE.
Third-party components and data retain their own licenses. Do not add
X11, GTK, Qt, Fontconfig, FreeType or background services.
