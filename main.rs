mod media;
mod prime;
mod render;

use anyhow::{Context, Result, ensure};
use media::Media;
use render::Renderer;
use std::{
    env,
    io::Read,
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{KeyCode, PhysicalKey},
    platform::wayland::WindowAttributesExtWayland,
    window::{Fullscreen, Window, WindowId},
};

fn inhibit() -> Result<UnixStream> {
    let mut stream = UnixStream::connect("/run/power-inhibit.sock")?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut ack = [0];
    stream.read_exact(&mut ack)?;
    ensure!(ack == *b"1", "Sleep inhibitor unavailable");
    Ok(stream)
}

// Interpolate ALSA's period-quantized sample counter between observations.
// As in Gallery, correct small drift slowly and relock after a stall.
struct Clock {
    since: Instant,
    origin: i64,
}

impl Clock {
    fn new(origin: i64) -> Self {
        Clock {
            since: Instant::now(),
            origin,
        }
    }

    fn now(&mut self, audio: Option<i64>) -> i64 {
        let elapsed = self.since.elapsed().as_micros() as i64;
        if let Some(sample) = audio {
            let err = sample - self.origin - elapsed;
            self.origin += if err.abs() > 30000 { err } else { err / 16 };
        }
        self.origin + elapsed
    }
}

struct Player {
    renderer: Renderer,
    media: Media,
    window: Arc<Window>,
    name: String,
    inhibitor: Option<UnixStream>,
    clock: Clock,
    start: i64,
    position: i64,
    end: i64,
    next: Option<(i64, i64)>,
    paused: bool,
    level: i32,
    muted: bool,
    decoded: u64,
    dropped: u64,
    audio_frames: u64,
    peak_sync: i64,
}

impl Player {
    fn open(el: &ActiveEventLoop, path: &std::path::Path) -> Result<Self> {
        let mut media = Media::open(path)?;
        let (pts, duration) = media.next(None)?.context("No video frames")?;
        let window = Arc::new(
            el.create_window(
                Window::default_attributes()
                    .with_name("showtime", "showtime")
                    .with_title("Showtime")
                    .with_inner_size(LogicalSize::new(960., 540.)),
            )?,
        );
        let renderer = pollster::block_on(Renderer::new(window.clone()))?;
        let mut player = Self {
            renderer,
            media,
            window,
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
            inhibitor: None,
            clock: Clock::new(pts),
            start: pts,
            position: pts,
            end: pts.saturating_add(duration),
            next: None,
            paused: false,
            level: 80,
            muted: false,
            decoded: 0,
            dropped: 0,
            audio_frames: 0,
            peak_sync: 0,
        };
        player.show(pts)?;
        player.resume()?;
        Ok(player)
    }

    fn title(&self) {
        let state = if self.paused { "Paused" } else { "Playing" };
        let mute = if self.muted { " muted" } else { "" };
        self.window.set_title(&format!(
            "Showtime | {state} {:.2}s | {}%{mute} | {}",
            (self.position - self.start) as f64 / 1e6,
            self.level,
            self.name
        ));
    }

    fn resume(&mut self) -> Result<()> {
        if self.inhibitor.is_none() {
            match inhibit() {
                Ok(lock) => self.inhibitor = Some(lock),
                Err(err) => eprintln!("Sleep inhibitor: {err:#}"),
            }
        }
        self.media.reset(self.position, true)?;
        self.clock = Clock::new(self.position);
        Ok(())
    }

    fn show(&mut self, pts: i64) -> Result<()> {
        self.renderer.select(&mut self.media)?;
        let changed = pts / 1000000 != self.position / 1000000;
        self.position = pts;
        if changed || self.decoded == 0 {
            self.title();
        }
        self.window.request_redraw();
        self.decoded += 1;
        self.next = self.media.next(None)?;
        Ok(())
    }

    fn seek(&mut self, delta: i64) -> Result<()> {
        let last = if self.media.length > 0 {
            self.start
                .saturating_add((self.media.length - 100000).max(0))
        } else {
            i64::MAX
        };
        let target = self.position.saturating_add(delta).clamp(self.start, last);
        if !self.paused {
            self.media.reset(self.position, false)?;
        }
        // Seek backward to a sync point, then decode up to the target PTS.
        let mut landed = self.media.next(Some(target))?;
        if landed.is_none() {
            landed = self.media.next(Some(self.position))?;
        }
        let (pts, duration) = landed.context("Cannot seek")?;
        self.end = pts + duration;
        self.show(pts)?;
        if !self.paused {
            self.resume()?;
        }
        self.title();
        Ok(())
    }

    fn tick(&mut self, el: &ActiveEventLoop) -> Result<()> {
        if self.paused {
            el.set_control_flow(ControlFlow::Wait);
            return Ok(());
        }
        let audio = self.media.audio(if self.muted { 0 } else { self.level })?;
        let now = self.clock.now(audio);
        let due = self.next.map_or(self.end, |(pts, _)| pts);
        ensure!(due.abs_diff(now) <= 60_000_000, "Invalid video timestamp");
        if due <= now {
            if let Some((pts, duration)) = self.next {
                self.end = pts + duration;
                if now - pts > 50000 {
                    self.dropped += 1;
                    self.next = self.media.next(None)?;
                } else {
                    if let Some(sample) = audio {
                        self.audio_frames += 1;
                        self.peak_sync = self.peak_sync.max((sample - pts).abs());
                    }
                    self.show(pts)?;
                }
                el.set_control_flow(ControlFlow::Poll);
            } else {
                el.exit();
            }
        } else {
            let wait = if audio.is_some() {
                (due - now).min(16000)
            } else {
                due - now
            };
            el.set_control_flow(ControlFlow::WaitUntil(
                Instant::now() + Duration::from_micros(wait as u64),
            ));
        }
        Ok(())
    }

    fn event(&mut self, el: &ActiveEventLoop, event: WindowEvent) -> Result<()> {
        use KeyCode::*;
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(size) => {
                self.renderer.resize(size);
                self.window.request_redraw();
            }
            WindowEvent::RedrawRequested => self.renderer.draw(&self.window)?,
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let PhysicalKey::Code(key) = event.physical_key else {
                    return Ok(());
                };
                match key {
                    Space if !event.repeat => {
                        self.paused = !self.paused;
                        if self.paused {
                            self.inhibitor = None;
                            self.media.reset(self.position, false)?;
                        } else {
                            self.resume()?;
                        }
                    }
                    ArrowLeft => self.seek(-5_000_000)?,
                    ArrowRight => self.seek(5_000_000)?,
                    ArrowUp => self.level = (self.level + 5).min(100),
                    ArrowDown => self.level = (self.level - 5).max(0),
                    KeyM if !event.repeat => self.muted = !self.muted,
                    KeyF if !event.repeat => {
                        self.window.set_fullscreen(
                            self.window
                                .fullscreen()
                                .is_none()
                                .then_some(Fullscreen::Borderless(None)),
                        );
                    }
                    KeyQ | Escape => el.exit(),
                    _ => return Ok(()),
                }
                self.title();
            }
            _ => {}
        }
        Ok(())
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        eprintln!(
            "Playback presented={} selected={} dropped={} audio_frames={} peak_av_us={} last_pts_us={}",
            self.renderer.presented,
            self.decoded,
            self.dropped,
            self.audio_frames,
            self.peak_sync,
            self.position - self.start
        );
    }
}

#[derive(Default)]
struct App {
    path: PathBuf,
    player: Option<Player>,
    error: Option<anyhow::Error>,
}

impl App {
    fn handle(&mut self, el: &ActiveEventLoop, action: impl FnOnce(&mut Player) -> Result<()>) {
        if !el.exiting()
            && let Some(player) = self.player.as_mut()
            && let Err(err) = action(player)
        {
            self.error = Some(err);
            el.exit();
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.player.is_none() {
            match Player::open(el, &self.path) {
                Ok(player) => self.player = Some(player),
                Err(err) => {
                    self.error = Some(err);
                    el.exit();
                }
            }
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        self.handle(el, |player| player.event(el, event));
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        self.handle(el, |player| player.tick(el));
    }
}

fn main() -> Result<()> {
    ensure!(env::args_os().len() == 2, "Usage: showtime FILE");
    let path = PathBuf::from(env::args_os().nth(1).unwrap());
    ensure!(path.is_file(), "Expected a regular local file");
    let mut app = App {
        path,
        ..Default::default()
    };
    EventLoop::new()?.run_app(&mut app)?;
    app.error.map_or(Ok(()), Err)
}
