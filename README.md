# Player

Wayland player for local media. Run `player FILE` with VA-API decoding, DRM PRIME interop, Vulkan and ALSA. The application compiles its C bridge with Cargo and embeds the WGSL shader.

Build with a native C compiler, Wayland, xkbcommon, ALSA and libva development files. The M19 system supplies static FFmpeg 9.0.3 libraries (avformat, avcodec, swresample and avutil) with VA-API and local file support. The [original FFmpeg build](https://github.com/dsoyet/buildroot/blob/468b4782788d68040008466af18effd53358f56c/external/m14/build.sh) records the enabled codecs and build flags. Playback requires a compatible GPU and VA driver.

Media handling, timing and color conversion derive from [Gallery](https://github.com/dsoyet/gallery/tree/24e78ef75ccd7a1817b3ef730282e554d9c1dd3c).

Install from a Wayland desktop user account on M19 or another compatible Linux system.

```sh
cargo install --locked --git https://github.com/dsoyet/player
```

For a reproducible install, append `--rev` and the full commit ID. Use `cargo uninstall player` to remove the executable.

The [original m14 source and history](https://github.com/dsoyet/buildroot/tree/860d866c5193a4c727a87fb5920d727f84b9f380/external/m14) remain available. Imported commits retain their source references. Third-party components retain their own licenses.

The lockfile pins [wgpu-hal](https://github.com/dsoyet/wgpu-hal) with the original Wayland Vulkan surface patch.
