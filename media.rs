use anyhow::{Context, Result, bail};
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    os::fd::{FromRawFd, OwnedFd},
    path::Path,
    ptr,
};

#[repr(C)]
#[derive(Default)]
pub struct Picture {
    held: *mut c_void,
    pub modifier: [u64; 2],
    fd: [i32; 2],
    pub pitch: [u32; 2],
    pub offset: [u32; 2],
    pub width: u32,
    pub height: u32,
    pub ten: i32,
    pub full: i32,
    pub kr: f32,
    pub kb: f32,
    pub aspect: f32,
    scratch: u32,
}

impl Picture {
    pub fn take_fd(&mut self, plane: usize) -> OwnedFd {
        let fd = std::mem::replace(&mut self.fd[plane], -1);
        assert!(fd >= 0);
        // Each plane owns a distinct fd, even if the surface has just one BO.
        unsafe { OwnedFd::from_raw_fd(fd) }
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        if !self.held.is_null() {
            unsafe { video_release(self) };
        }
    }
}

type Handle = *mut c_void;

unsafe extern "C" {
    fn media_open(out: *mut Handle, path: *const c_char, length: *mut i64) -> c_int;
    fn media_close(media: Handle);
    fn video_next(media: Handle, jump: c_int, pts: *mut i64, duration: *mut i64) -> c_int;
    fn video_export(media: Handle, picture: *mut Picture, linear: c_int) -> c_int;
    fn video_release(picture: *mut Picture);
    fn audio_reset(media: Handle, pts: i64, play: c_int) -> c_int;
    fn audio_tick(media: Handle, level: c_int, position: *mut i64) -> c_int;
    fn av_strerror(err: c_int, buf: *mut c_char, size: usize) -> c_int;
}

fn check(status: c_int) -> Result<bool> {
    if status < 0 {
        let mut buf = [0; 128];
        unsafe {
            av_strerror(status, buf.as_mut_ptr(), buf.len());
            bail!(
                "{} ({status})",
                CStr::from_ptr(buf.as_ptr()).to_string_lossy()
            );
        }
    }
    Ok(status > 0)
}

pub struct Media {
    handle: Handle,
    pub length: i64,
}

impl Media {
    pub fn open(path: &Path) -> Result<Self> {
        let path = CString::new(path.as_os_str().as_encoded_bytes())?;
        let mut m = Self {
            handle: ptr::null_mut(),
            length: 0,
        };
        check(unsafe { media_open(&mut m.handle, path.as_ptr(), &mut m.length) })
            .context("Open media")?;
        Ok(m)
    }

    pub fn next(&mut self, seek: Option<i64>) -> Result<Option<(i64, i64)>> {
        let mut pts = seek.unwrap_or(0);
        let mut duration = 0;
        let ready = check(unsafe {
            video_next(self.handle, seek.is_some().into(), &mut pts, &mut duration)
        })
        .context("Decode VA-API video")?;
        Ok(ready.then_some((pts, duration)))
    }

    pub fn export(&mut self, linear: bool) -> Result<Picture> {
        let mut picture = Picture::default();
        check(unsafe { video_export(self.handle, &mut picture, linear.into()) })
            .context("Export VA-API surface")?;
        Ok(picture)
    }

    pub fn reset(&mut self, pts: i64, play: bool) -> Result<()> {
        check(unsafe { audio_reset(self.handle, pts, play.into()) }).context("Reset audio")?;
        Ok(())
    }

    pub fn audio(&mut self, level: i32) -> Result<Option<i64>> {
        let mut pts = 0;
        let active =
            check(unsafe { audio_tick(self.handle, level, &mut pts) }).context("Audio playback")?;
        Ok(active.then_some(pts))
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        unsafe { media_close(self.handle) };
    }
}
