//! Local camera preview only. No frame is transmitted. CPU conversion fallback
//! feeds an Iced/wgpu texture; hardware probes are documented separately.
use iced::widget::image::Handle;
use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 720;
const FRAME_BYTES: usize = WIDTH as usize * HEIGHT as usize * 4;

/// Probe whether a Linux V4L2 camera advertises MJPEG at `WIDTH x HEIGHT`
/// (typically 30 fps vs 5 fps uncompressed YUYV on UVC HD webcams).
fn supports_hd_mjpeg(path: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        // Linux UAPI `VIDIOC_ENUM_FRAMESIZES` = _IOWR('V', 74, struct v4l2_frmsizeenum)
        const VIDIOC_ENUM_FRAMESIZES: libc::Ioctl = 0xc02c_564a_u32 as libc::Ioctl;
        const V4L2_PIX_FMT_MJPEG: u32 = u32::from_le_bytes(*b"MJPG");
        const V4L2_FRMSIZE_TYPE_DISCRETE: u32 = 1;
        const V4L2_FRMSIZE_TYPE_CONTINUOUS: u32 = 2;
        const V4L2_FRMSIZE_TYPE_STEPWISE: u32 = 3;

        #[repr(C)]
        struct V4l2FrmsizeEnum {
            index: u32,
            pixel_format: u32,
            kind: u32,
            data: [u32; 6],
            reserved: [u32; 2],
        }

        let Ok(file) = std::fs::OpenOptions::new().read(true).open(path) else {
            return false;
        };
        let fd = file.as_raw_fd();
        for index in 0..64u32 {
            let mut size = V4l2FrmsizeEnum {
                index,
                pixel_format: V4L2_PIX_FMT_MJPEG,
                kind: 0,
                data: [0; 6],
                reserved: [0; 2],
            };
            let rc = unsafe { libc::ioctl(fd, VIDIOC_ENUM_FRAMESIZES, &mut size) };
            if rc != 0 {
                break;
            }
            match size.kind {
                V4L2_FRMSIZE_TYPE_DISCRETE if size.data[0] == WIDTH && size.data[1] == HEIGHT => {
                    return true;
                }
                V4L2_FRMSIZE_TYPE_CONTINUOUS | V4L2_FRMSIZE_TYPE_STEPWISE
                    if size.data[0] <= WIDTH
                        && WIDTH <= size.data[1]
                        && size.data[3] <= HEIGHT
                        && HEIGHT <= size.data[4] =>
                {
                    return true;
                }
                _ => {}
            }
        }
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        false
    }
}

#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>);
impl Cancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraDevice {
    pub path: String,
    pub label: String,
}
impl std::fmt::Display for CameraDevice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

pub fn enumerate() -> Result<Vec<CameraDevice>, String> {
    let mut devices = Vec::new();
    let Ok(entries) = std::fs::read_dir("/sys/class/video4linux") else {
        return Ok(devices);
    };
    for entry in entries.flatten().take(64) {
        let name = entry.file_name().to_string_lossy().to_string();
        if !valid_node(&format!("/dev/{name}")) {
            continue;
        }
        // UVC exposes separate metadata nodes. Only list capture index zero.
        if std::fs::read_to_string(entry.path().join("index"))
            .unwrap_or_default()
            .trim()
            != "0"
        {
            continue;
        }
        let label =
            std::fs::read_to_string(entry.path().join("name")).unwrap_or_else(|_| name.clone());
        devices.push(CameraDevice {
            path: format!("/dev/{name}"),
            label: format!(
                "{} · {}",
                label.trim().chars().take(100).collect::<String>(),
                name
            ),
        });
    }
    devices.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(devices)
}

fn valid_node(value: &str) -> bool {
    value.strip_prefix("/dev/video").is_some_and(|number| {
        !number.is_empty() && number.len() <= 4 && number.bytes().all(|b| b.is_ascii_digit())
    })
}

#[derive(Default)]
struct Latest {
    frame: Option<Handle>,
    count: u64,
    last_frame: Option<Instant>,
}
struct Inner {
    cancel: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    latest: Arc<Mutex<Latest>>,
    started: Instant,
}
impl Drop for Inner {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}
#[derive(Clone)]
pub struct Preview(Arc<Inner>);
impl Preview {
    pub fn start(device: &CameraDevice, cancellation: Cancellation) -> Result<Self, String> {
        Self::start_with_blur(
            device,
            cancellation,
            crate::background_blur::BlurControl::default(),
        )
    }
    pub fn start_with_blur(
        device: &CameraDevice,
        cancellation: Cancellation,
        blur: crate::background_blur::BlurControl,
    ) -> Result<Self, String> {
        if cancellation.is_cancelled() {
            return Err("Captura cancelada.".into());
        }
        use std::os::unix::fs::FileTypeExt;
        if !valid_node(&device.path)
            || !std::fs::metadata(Path::new(&device.path))
                .is_ok_and(|m| m.file_type().is_char_device())
        {
            return Err("A câmera selecionada não está disponível.".into());
        }
        let hd_mjpeg = supports_hd_mjpeg(&device.path);
        let mut cmd = Command::new("ffmpeg");
        cmd.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-f",
            "v4l2",
        ]);
        if hd_mjpeg {
            cmd.args([
                "-input_format",
                "mjpeg",
                "-framerate",
                "30",
                "-video_size",
                "1280x720",
            ]);
        } else {
            cmd.args(["-framerate", "30", "-video_size", "640x480"]);
        }
        cmd.args(["-i", &device.path]);
        Self::spawn(cmd, cancellation, true, !hd_mjpeg, blur)
    }
    /// Latest camera frame for the in-call self-view. No output frame rate:
    /// pacing the decoded H.264 made motion lag the camera.
    pub fn start_latest(device: &CameraDevice, cancellation: Cancellation) -> Result<Self, String> {
        Self::start_latest_with_blur(
            device,
            cancellation,
            crate::background_blur::BlurControl::default(),
        )
    }
    pub fn start_latest_with_blur(
        device: &CameraDevice,
        cancellation: Cancellation,
        blur: crate::background_blur::BlurControl,
    ) -> Result<Self, String> {
        if cancellation.is_cancelled() {
            return Err("Captura cancelada.".into());
        }
        use std::os::unix::fs::FileTypeExt;
        if !valid_node(&device.path)
            || !std::fs::metadata(Path::new(&device.path))
                .is_ok_and(|meta| meta.file_type().is_char_device())
        {
            return Err("A câmera selecionada não está disponível.".into());
        }
        let hd_mjpeg = supports_hd_mjpeg(&device.path);
        let mut cmd = Command::new("ffmpeg");
        cmd.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-fflags",
            "nobuffer",
            "-flags",
            "low_delay",
            "-probesize",
            "32",
            "-analyzeduration",
            "0",
            "-use_wallclock_as_timestamps",
            "1",
            "-f",
            "v4l2",
            "-timestamps",
            "abs",
        ]);
        if hd_mjpeg {
            cmd.args([
                "-input_format",
                "mjpeg",
                "-framerate",
                "30",
                "-video_size",
                "1280x720",
            ]);
        } else {
            cmd.args(["-framerate", "30", "-video_size", "640x480"]);
        }
        cmd.args(["-thread_queue_size", "1", "-i", &device.path]);
        Self::spawn(cmd, cancellation, false, !hd_mjpeg, blur)
    }
    /// Offline fixture source: no device, account or remote transport.
    pub(crate) fn synthetic() -> Result<Self, String> {
        let mut command = Command::new("ffmpeg");
        command.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-re",
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=size={WIDTH}x{HEIGHT}:rate=15"),
        ]);
        Self::spawn(
            command,
            Cancellation::default(),
            true,
            false,
            crate::background_blur::BlurControl::default(),
        )
    }
    fn spawn(
        mut command: Command,
        cancellation: Cancellation,
        paced: bool,
        scale_to_hd: bool,
        blur: crate::background_blur::BlurControl,
    ) -> Result<Self, String> {
        if cancellation.is_cancelled() {
            return Err("Captura cancelada.".into());
        }
        let filter = if scale_to_hd {
            format!(
                "scale={WIDTH}:{HEIGHT}:force_original_aspect_ratio=increase,crop={WIDTH}:{HEIGHT},format=rgba"
            )
        } else {
            "format=rgba".to_owned()
        };
        command.args([
            "-an",
            "-vf",
            &filter,
            "-threads",
            "1",
            "-filter_threads",
            "1",
        ]);
        if paced {
            command.args(["-r", "15"]);
        } else {
            command.args(["-fps_mode", "passthrough"]);
        }
        command
            .args(["-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // Linux kills capture if the application (or its persistent spawning
        // worker) exits before asynchronous cleanup can run.
        use std::os::unix::process::CommandExt;
        let parent = std::process::id() as libc::pid_t;
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                    || libc::getppid() != parent
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().map_err(|_| {
            "Não foi possível iniciar a prévia. Verifique se o FFmpeg está instalado.".to_owned()
        })?;
        let stdout = child
            .stdout
            .take()
            .ok_or("Não foi possível ler a câmera.")?;
        let preview = Self(Arc::new(Inner {
            cancel: cancellation.0.clone(),
            ended: Arc::new(AtomicBool::new(false)),
            latest: Arc::new(Mutex::new(Latest::default())),
            started: Instant::now(),
        }));
        let owned = Arc::new(Mutex::new(Some(child)));
        let managed = owned.clone();
        let cancel = preview.0.cancel.clone();
        let ended = preview.0.ended.clone();
        if thread::Builder::new()
            .name("teams-camera-lifecycle".into())
            .spawn(move || {
                let mut child = managed.lock().unwrap().take().unwrap();
                loop {
                    if cancel.load(Ordering::Acquire) {
                        let _ = child.kill();
                        break;
                    }
                    match child.try_wait() {
                        Ok(Some(_)) | Err(_) => break,
                        Ok(None) => {}
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                let _ = child.kill();
                let _ = child.wait();
                ended.store(true, Ordering::Release);
            })
            .is_err()
        {
            if let Some(mut child) = owned.lock().unwrap().take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            return Err("Não foi possível acompanhar a câmera.".into());
        }
        let latest = preview.0.latest.clone();
        let cancel = preview.0.cancel.clone();
        thread::Builder::new()
            .name("teams-camera-frames".into())
            .spawn(move || read_frames(stdout, latest, cancel, blur))
            .map_err(|_| "Não foi possível receber os quadros da câmera.".to_owned())?;
        Ok(preview)
    }
    pub fn take_frame(&self) -> Option<Handle> {
        let mut latest = self.0.latest.lock().ok()?;
        if self.0.cancel.load(Ordering::Acquire) {
            return None;
        }
        let frame = latest.frame.take()?;
        if let Some(at) = latest.last_frame {
            crate::live_trace::record("video_frame_age", at.elapsed().as_micros() as u64, 0, 0);
        }
        Some(frame)
    }
    /// Explicitly stop all clones of this capture, without waiting on the UI.
    /// The lifecycle worker owns kill/wait. A stale callback or another holder
    /// of Preview must not keep the device running after its owner closes it.
    pub fn stop(&self) {
        self.0.cancel.store(true, Ordering::Release);
        if let Ok(mut latest) = self.0.latest.lock() {
            latest.frame = None;
        }
    }
    pub fn failed(&self) -> bool {
        self.0.ended.load(Ordering::Acquire)
            || (self
                .0
                .latest
                .lock()
                .map(|s| s.last_frame.unwrap_or(self.0.started).elapsed() > Duration::from_secs(6))
                .unwrap_or(true))
    }
}
fn read_frames(
    mut reader: impl Read,
    latest: Arc<Mutex<Latest>>,
    cancel: Arc<AtomicBool>,
    blur: crate::background_blur::BlurControl,
) {
    let mut processor = crate::background_blur::BackgroundBlurProcessor::new(blur);
    while !cancel.load(Ordering::Acquire) {
        let mut pixels = vec![0; FRAME_BYTES];
        if reader.read_exact(&mut pixels).is_err() {
            break;
        }
        processor.process_frame(&mut pixels);
        let frame = Handle::from_rgba(WIDTH, HEIGHT, pixels);
        let Ok(mut state) = latest.lock() else {
            break;
        };
        if cancel.load(Ordering::Acquire) {
            break;
        }
        state.frame = Some(frame); // One latest frame, never an unbounded queue.
        state.count = state.count.saturating_add(1);
        state.last_frame = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancelled_queued_capture_never_spawns_a_process() {
        let cancellation = Cancellation::default();
        cancellation.cancel();
        let result = Preview::spawn(
            Command::new("must-not-execute-any-process"),
            cancellation,
            true,
            false,
            crate::background_blur::BlurControl::default(),
        );
        assert!(matches!(result,Err(ref error) if error == "Captura cancelada."));
    }

    #[test]
    fn synthetic_capture_releases_process_after_last_owner_drops() {
        // Hermetic media source: never opens a camera, microphone or network.
        if Command::new("ffmpeg")
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_err()
        {
            return;
        }
        let preview = Preview::synthetic().unwrap();
        let ended = preview.0.ended.clone();
        let deadline = Instant::now() + Duration::from_secs(3);
        while preview.0.latest.lock().unwrap().count == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(preview.take_frame().is_some());
        drop(preview);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !ended.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            ended.load(Ordering::Acquire),
            "capture process was not reaped"
        );
    }

    #[test]
    fn latest_preview_rejects_a_missing_camera_without_spawning() {
        let result = Preview::start_latest(
            &CameraDevice { path: "/dev/video9999".into(), label: "none".into() },
            Cancellation::default(),
        );
        assert!(result.is_err());
    }
    #[test]
    fn frame_queue_replaces_old_frames_and_discards_truncated_tail() {
        let latest = Arc::new(Mutex::new(Latest::default()));
        let bytes = [vec![1; FRAME_BYTES], vec![2; FRAME_BYTES], vec![3; 10]].concat();
        read_frames(
            std::io::Cursor::new(bytes),
            latest.clone(),
            Arc::new(AtomicBool::new(false)),
            crate::background_blur::BlurControl::default(),
        );
        let mut state = latest.lock().unwrap();
        assert_eq!(state.count, 2);
        let Handle::Rgba { pixels, .. } = state.frame.take().unwrap() else {
            panic!("rgba");
        };
        assert!(pixels.iter().all(|byte| *byte == 2));
        assert!(state.frame.is_none());
    }
    #[test]
    fn stopping_preview_reaps_process_even_while_another_owner_is_retained() {
        let preview = Preview::synthetic().expect("FFmpeg synthetic fixture must be available");
        let retained = preview.clone();
        let ended = preview.0.ended.clone();
        let deadline = Instant::now() + Duration::from_secs(3);
        while preview.0.latest.lock().unwrap().count == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(preview.take_frame().is_some());
        preview.stop();
        drop(preview);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !ended.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            ended.load(Ordering::Acquire),
            "retained clone kept capture alive"
        );
        assert!(retained.take_frame().is_none());
        assert!(retained.0.latest.lock().unwrap().frame.is_none());
        retained.stop(); // Repeated shutdown remains harmless.
    }
    #[test]
    fn camera_path_never_becomes_shell_or_arbitrary_file_input() {
        for path in [
            "/etc/passwd",
            "https://example.org",
            "/dev/video0;id",
            "/dev/video/0",
            "/dev/video",
            "/dev/video0/../1",
        ] {
            assert!(!valid_node(path));
        }
        assert!(valid_node("/dev/video12"));
    }
    #[test]
    fn dropping_last_preview_owner_cancels_even_if_worker_holds_flags() {
        let cancel = Arc::new(AtomicBool::new(false));
        let preview = Preview(Arc::new(Inner {
            cancel: cancel.clone(),
            ended: Arc::new(AtomicBool::new(false)),
            latest: Arc::new(Mutex::new(Latest::default())),
            started: Instant::now(),
        }));
        let clone = preview.clone();
        drop(preview);
        assert!(!cancel.load(Ordering::Acquire));
        drop(clone);
        assert!(cancel.load(Ordering::Acquire));
    }

    #[test]
    fn read_frames_applies_background_blur_only_when_enabled() {
        let mut raw = vec![0u8; FRAME_BYTES];
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let idx = ((y * WIDTH + x) * 4) as usize;
                let stripe = ((x / 6) + (y / 6)) % 2 == 0;
                raw[idx] = if stripe { 240 } else { 20 };
                raw[idx + 1] = if stripe { 240 } else { 30 };
                raw[idx + 2] = if stripe { 240 } else { 40 };
                raw[idx + 3] = 255;
            }
        }
        // Off: pixels stay identical and no accelerator backend is initialized.
        let off_control = crate::background_blur::BlurControl::new(
            crate::background_blur::BackgroundBlur::Off,
        );
        let latest_off = Arc::new(Mutex::new(Latest::default()));
        read_frames(
            std::io::Cursor::new(raw.clone()),
            latest_off.clone(),
            Arc::new(AtomicBool::new(false)),
            off_control.clone(),
        );
        let Handle::Rgba { pixels: off_px, .. } =
            latest_off.lock().unwrap().frame.take().unwrap()
        else {
            panic!("rgba");
        };
        assert_eq!(off_px.as_ref(), raw.as_slice());
        assert!(off_control.active_backend().is_none());

        // Standard blur: frame is processed by active backend (NPU/GPU/CPU) and softened.
        let blur_control = crate::background_blur::BlurControl::new(
            crate::background_blur::BackgroundBlur::Standard,
        );
        let latest_blur = Arc::new(Mutex::new(Latest::default()));
        read_frames(
            std::io::Cursor::new(raw.clone()),
            latest_blur.clone(),
            Arc::new(AtomicBool::new(false)),
            blur_control.clone(),
        );
        let Handle::Rgba { pixels: blur_px, .. } =
            latest_blur.lock().unwrap().frame.take().unwrap()
        else {
            panic!("rgba");
        };
        assert_ne!(blur_px.as_ref(), raw.as_slice());
        assert!(blur_control.active_backend().is_some());
    }
}
