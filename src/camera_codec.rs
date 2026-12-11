//! Bounded H.264 access units for a native camera track. Opening a camera is
//! explicit; neither discovery nor encoder probing accesses camera hardware.
use std::{
    io::{self, Read, Write},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const MAX_BUFFER: usize = 2 * 1024 * 1024;
const QUEUE: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Vaapi,
    OpenH264,
    X264,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeBackend {
    Vaapi,
    Software,
}
#[derive(Debug)]
pub struct AccessUnit {
    pub nals: Vec<Vec<u8>>,
    pub keyframe: bool,
}
pub struct Encoder {
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
    pub frames: mpsc::Receiver<AccessUnit>,
    pub backend: Backend,
}
pub struct Decoder {
    stop: Arc<AtomicBool>,
    input: mpsc::SyncSender<Vec<u8>>,
    latest: Arc<Mutex<Option<iced::widget::image::Handle>>>,
    pub backend: DecodeBackend,
}
impl Drop for Decoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}
impl Decoder {
    pub fn start() -> Result<Self, &'static str> {
        if let Ok(decoder) = Self::start_with(DecodeBackend::Vaapi) {
            return Ok(decoder);
        }
        Self::start_with(DecodeBackend::Software)
    }
    fn start_with(backend: DecodeBackend) -> Result<Self, &'static str> {
        let mut command = decode_command(backend)?;
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut process = Process(
            command
                .spawn()
                .map_err(|_| "Não foi possível iniciar o decoder de vídeo.")?,
        );
        let mut stdin = process.0.stdin.take().ok_or("Decoder sem entrada.")?;
        let mut stdout = process.0.stdout.take().ok_or("Decoder sem saída.")?;
        for fd in [stdin.as_raw_fd(), stdout.as_raw_fd()] {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
            {
                return Err("Falha ao preparar decoder.");
            }
        }
        let stop = Arc::new(AtomicBool::new(false));
        let reading = stop.clone();
        let writing = stop.clone();
        let latest = Arc::new(Mutex::new(None));
        let output = latest.clone();
        let (input, receiver) = mpsc::sync_channel::<Vec<u8>>(2);
        thread::Builder::new()
            .name("teams-h264-decode".into())
            .spawn(move || {
                let writer = thread::spawn(move || {
                    while !writing.load(Ordering::Acquire) {
                        let bytes = match receiver.recv_timeout(Duration::from_millis(20)) {
                            Ok(b) => b,
                            Err(mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(_) => break,
                        };
                        let mut offset = 0;
                        let deadline = Instant::now() + Duration::from_secs(2);
                        while offset < bytes.len() && !writing.load(Ordering::Acquire) {
                            match stdin.write(&bytes[offset..]) {
                                Ok(0) => return,
                                Ok(n) => offset += n,
                                Err(e)
                                    if e.kind() == io::ErrorKind::WouldBlock
                                        && Instant::now() < deadline =>
                                {
                                    thread::sleep(Duration::from_millis(2))
                                }
                                Err(_) => return,
                            }
                        }
                    }
                });
                let mut frame = vec![0u8; 640 * 480 * 4];
                let mut offset = 0;
                while !reading.load(Ordering::Acquire) {
                    match stdout.read(&mut frame[offset..]) {
                        Ok(0) => break,
                        Ok(n) => {
                            offset += n;
                            if offset == frame.len() {
                                *output.lock().unwrap_or_else(|e| e.into_inner()) = Some(
                                    iced::widget::image::Handle::from_rgba(640, 480, frame.clone()),
                                );
                                offset = 0;
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            if process.0.try_wait().ok().flatten().is_some() {
                                break;
                            }
                            thread::sleep(Duration::from_millis(4));
                        }
                        Err(_) => break,
                    }
                }
                reading.store(true, Ordering::Release);
                drop(process);
                let _ = writer.join();
            })
            .map_err(|_| "Falha no worker de vídeo.")?;
        Ok(Self {
            stop,
            input,
            latest,
            backend,
        })
    }
    pub fn push(&self, unit: &AccessUnit) -> bool {
        let size = unit.nals.iter().map(|n| n.len() + 4).sum::<usize>();
        if size > MAX_BUFFER {
            return false;
        }
        let mut bytes = Vec::with_capacity(size);
        for nal in &unit.nals {
            bytes.extend_from_slice(&[0, 0, 0, 1]);
            bytes.extend_from_slice(nal);
        }
        self.input.try_send(bytes).is_ok()
    }
    pub fn take_frame(&self) -> Option<iced::widget::image::Handle> {
        self.latest.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Drop for Encoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}
impl Encoder {
    /// Invoke on a device worker, after explicit camera activation.
    pub fn start(
        device: &crate::video::CameraDevice,
        backend: Backend,
    ) -> Result<Self, &'static str> {
        let path = device
            .path
            .strip_prefix("/dev/video")
            .ok_or("Câmera inválida.")?;
        if path.is_empty() || path.len() > 4 || !path.bytes().all(|b| b.is_ascii_digit()) {
            return Err("Câmera inválida.");
        }
        let mut command = base(backend);
        command.args([
            "-f",
            "v4l2",
            "-framerate",
            "30",
            "-video_size",
            "640x480",
            "-i",
            &device.path,
        ]);
        output(&mut command, backend);
        Self::spawn(command, backend)
    }
    /// A listed encoder is insufficient: exercise an actual synthetic frame
    /// on the render device, bounded in time, before selecting GPU encoding.
    pub fn probe() -> Result<Backend, &'static str> {
        for backend in [Backend::Vaapi, Backend::OpenH264, Backend::X264] {
            if supported(backend) {
                return Ok(backend);
            }
        }
        Err("Nenhum codificador H.264 funcional foi encontrado.")
    }
    #[cfg(test)]
    pub fn synthetic() -> Result<Self, &'static str> {
        let mut command = base(Backend::OpenH264);
        command.args(["-re", "-f", "lavfi", "-i", "testsrc2=size=640x480:rate=15"]);
        output(&mut command, Backend::OpenH264);
        Self::spawn(command, Backend::OpenH264)
    }
    fn spawn(mut command: Command, backend: Backend) -> Result<Self, &'static str> {
        let mut process = Process(
            command
                .spawn()
                .map_err(|_| "Não foi possível iniciar o codificador de vídeo.")?,
        );
        let mut reader = process
            .0
            .stdout
            .take()
            .ok_or("A câmera não forneceu vídeo.")?;
        let fd = reader.as_raw_fd();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err("Não foi possível preparar o vídeo.");
        }
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let (sender, frames) = mpsc::sync_channel(QUEUE);
        let worker = thread::Builder::new()
            .name("teams-h264-encoder".into())
            .spawn(move || {
                let mut parser = AnnexB::default();
                let mut buffer = [0u8; 16384];
                let mut await_key = true;
                let mut last_bytes = Instant::now();
                while !worker_stop.load(Ordering::Acquire) {
                    match reader.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(count) => {
                            last_bytes = Instant::now();
                            let Ok(units) = parser.push(&buffer[..count]) else {
                                break;
                            };
                            for unit in units {
                                if await_key && !unit.keyframe {
                                    continue;
                                }
                                match sender.try_send(unit) {
                                    Ok(()) => await_key = false,
                                    Err(mpsc::TrySendError::Full(_)) => await_key = true,
                                    Err(mpsc::TrySendError::Disconnected(_)) => return,
                                }
                            }
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            if last_bytes.elapsed() > Duration::from_secs(5) {
                                break;
                            }
                            if process.0.try_wait().ok().flatten().is_some() {
                                break;
                            }
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
                // Process guard kills and reaps on every exit, including failure.
            })
            .map_err(|_| "Não foi possível iniciar o worker de vídeo.")?;
        Ok(Self {
            stop,
            worker: Some(worker),
            frames,
            backend,
        })
    }
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
fn supported(backend: Backend) -> bool {
    if backend == Backend::Vaapi {
        return gpu_encode().is_some();
    }
    run_probe(clip_command(backend, None).stdout(Stdio::null()), &[]).is_some()
}
fn base(backend: Backend) -> Command {
    let vaapi = match backend {
        Backend::Vaapi => gpu_encode(),
        _ => None,
    };
    encoder_command(vaapi.as_ref())
}
fn encoder_command(vaapi: Option<&Vaapi>) -> Command {
    let mut command = Command::new("ffmpeg");
    command
        .args(["-nostdin", "-hide_banner", "-loglevel", "error"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(vaapi) = vaapi {
        command.arg("-vaapi_device").arg(&vaapi.device);
        if let Some(dir) = &vaapi.driver {
            command.env("LIBVA_DRIVERS_PATH", dir);
        }
    }
    command
}
/// Two synthetic frames, enough to prove that an encoder really works.
fn clip_command(backend: Backend, vaapi: Option<&Vaapi>) -> Command {
    let mut command = encoder_command(vaapi);
    command.args([
        "-f",
        "lavfi",
        "-i",
        "color=size=640x480:rate=15",
        "-frames:v",
        "2",
    ]);
    output(&mut command, backend);
    command
}
fn output(command: &mut Command, backend: Backend) {
    match backend {
        Backend::Vaapi => {
            command.args([
                "-vf",
                "format=nv12,hwupload",
                "-c:v",
                "h264_vaapi",
                "-profile:v",
                "constrained_baseline",
            ]);
        }
        Backend::OpenH264 => {
            command.args([
                "-vf",
                "format=yuv420p",
                "-c:v",
                "libopenh264",
                "-profile:v",
                "constrained_baseline",
            ]);
        }
        Backend::X264 => {
            command.args([
                "-vf",
                "format=yuv420p",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-tune",
                "zerolatency",
                "-profile:v",
                "baseline",
            ]);
        }
    }
    command.args([
        "-an",
        "-b:v",
        "600k",
        "-g",
        "30",
        "-bf",
        "0",
        "-bsf:v",
        "h264_metadata=aud=insert",
        "-f",
        "h264",
        "pipe:1",
    ]);
}

/// A render node plus the VA-API driver directory to use with it. `None`
/// leaves driver selection to libva.
#[derive(Clone, Debug, PartialEq)]
struct Vaapi {
    device: PathBuf,
    driver: Option<PathBuf>,
}
/// A probe result, kept for as long as it stays usable.
struct Cached<T>(Mutex<Option<Option<T>>>);
impl<T: Clone> Cached<T> {
    const fn new() -> Self {
        Self(Mutex::new(None))
    }
    fn get(&self, usable: impl Fn(&T) -> bool, probe: impl FnOnce() -> Option<T>) -> Option<T> {
        let mut cached = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match &*cached {
            Some(None) => None,
            Some(Some(found)) if usable(found) => Some(found.clone()),
            _ => {
                let found = probe();
                *cached = Some(found.clone());
                found
            }
        }
    }
    /// The cached result, without probing or waiting for a probe.
    fn peek(&self) -> Option<T> {
        self.0.try_lock().ok()?.clone().flatten()
    }
}
// Encode and decode are probed separately, each when first needed: some drivers
// only offer one of them, and a stalled probe must not delay the other.
static ENCODE: Cached<Vaapi> = Cached::new();
static DECODE: Cached<(Vaapi, PathBuf)> = Cached::new();
fn gpu_encode() -> Option<Vaapi> {
    ENCODE.get(|vaapi| vaapi.device.exists(), probe_encode)
}
fn gpu_decode() -> Option<(Vaapi, PathBuf)> {
    DECODE.get(|(vaapi, _)| vaapi.device.exists(), probe_decode)
}
/// Every render node with every driver directory worth trying on it.
fn vaapi_candidates() -> Vec<Vaapi> {
    let devices = render_devices(Path::new("/dev/dri"));
    if devices.is_empty() {
        return Vec::new();
    }
    let mut dirs = ihd_dirs();
    dirs.sort_by_key(|dir| std::fs::metadata(dir).and_then(|meta| meta.modified()).ok());
    dirs.reverse();
    let drivers: Vec<Option<PathBuf>> = dirs.into_iter().map(Some).chain([None]).collect();
    devices
        .iter()
        .flat_map(|device| {
            drivers.iter().map(|driver| Vaapi {
                device: device.clone(),
                driver: driver.clone(),
            })
        })
        .collect()
}
/// Moves `first` to the front without repeating it.
fn preferred_first(mut candidates: Vec<Vaapi>, first: Option<&Vaapi>) -> Vec<Vaapi> {
    candidates.sort_by_key(|candidate| Some(candidate) != first);
    candidates
}
fn probe_encode() -> Option<Vaapi> {
    vaapi_candidates().into_iter().find(|vaapi| {
        let mut command = clip_command(Backend::Vaapi, Some(vaapi));
        run_probe(command.stdout(Stdio::null()), &[]).is_some()
    })
}
fn probe_decode() -> Option<(Vaapi, PathBuf)> {
    let candidates = vaapi_candidates();
    if candidates.is_empty() {
        return None;
    }
    let sample = h264_sample()?;
    // An optional user-provided build takes precedence over the system ffmpeg.
    let ffmpegs: Vec<PathBuf> = gpu_ffmpeg()
        .into_iter()
        .chain([PathBuf::from("ffmpeg")])
        .collect();
    // Prefer the GPU that already encodes, then any other that decodes.
    preferred_first(candidates, ENCODE.peek().as_ref())
        .into_iter()
        .find_map(|vaapi| {
            ffmpegs.iter().find_map(|ffmpeg| {
                let mut command = vaapi_decode_command(ffmpeg, &vaapi, false);
                run_probe(command.stdout(Stdio::null()), &sample)?;
                Some((vaapi.clone(), ffmpeg.clone()))
            })
        })
}
/// DRM render nodes in numeric order.
fn render_devices(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut nodes: Vec<(u32, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let number = entry
                .file_name()
                .to_str()?
                .strip_prefix("renderD")?
                .parse()
                .ok()?;
            Some((number, entry.path()))
        })
        .collect();
    nodes.sort();
    nodes.into_iter().map(|(_, path)| path).collect()
}
/// A tiny H.264 stream for testing decoders.
fn h264_sample() -> Option<Vec<u8>> {
    [Backend::OpenH264, Backend::X264]
        .into_iter()
        .find_map(|backend| run_probe(&mut clip_command(backend, None), &[]))
        .or_else(|| run_probe(&mut clip_command(Backend::Vaapi, Some(&gpu_encode()?)), &[]))
        .filter(|sample| !sample.is_empty())
}
/// Runs a probe for at most four seconds and returns its piped output if it
/// succeeds. Input and output must be small enough to fit in a pipe buffer.
fn run_probe(command: &mut Command, input: &[u8]) -> Option<Vec<u8>> {
    if !input.is_empty() {
        command.stdin(Stdio::piped());
    }
    let mut child = Process(command.stderr(Stdio::null()).spawn().ok()?);
    if !input.is_empty() {
        child.0.stdin.take()?.write_all(input).ok()?;
    }
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        match child.0.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            _ => return None,
        }
    }
    let mut output = Vec::new();
    if let Some(mut stdout) = child.0.stdout.take() {
        stdout.read_to_end(&mut output).ok()?;
    }
    Some(output)
}
fn ihd_dirs() -> Vec<PathBuf> {
    let mut roots = vec![PathBuf::from(
        "/var/lib/flatpak/runtime/org.freedesktop.Platform.VAAPI.Intel",
    )];
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(
            PathBuf::from(home)
                .join(".local/share/flatpak/runtime/org.freedesktop.Platform.VAAPI.Intel"),
        );
    }
    let mut found = Vec::new();
    for root in roots {
        let mut stack = vec![root];
        let mut seen = 0usize;
        while let Some(dir) = stack.pop() {
            seen += 1;
            if seen > 400 {
                break;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.file_name().and_then(|name| name.to_str()) == Some("iHD_drv_video.so") {
                    if let Some(parent) = path.parent() {
                        found.push(parent.to_path_buf());
                    }
                } else if path.is_dir() {
                    stack.push(path);
                }
            }
        }
    }
    found
}
fn gpu_ffmpeg() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let path = PathBuf::from(home).join(".cache/teams-linux/ffmpeg-vaapi/bin/ffmpeg");
    path.is_file().then_some(path)
}
/// `live` drops input buffering for latency. That also discards the start of
/// the stream, so capability probes on a tiny clip must leave it off.
fn vaapi_decode_command(ffmpeg: &Path, vaapi: &Vaapi, live: bool) -> Command {
    let mut command = Command::new(ffmpeg);
    if let Some(dir) = &vaapi.driver {
        command.env("LIBVA_DRIVERS_PATH", dir);
    }
    if live {
        command.args(["-fflags", "nobuffer"]);
    }
    command
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-hwaccel",
            "vaapi",
            "-hwaccel_device",
        ])
        .arg(&vaapi.device)
        .args([
            "-hwaccel_output_format",
            "vaapi",
            "-flags",
            "low_delay",
            "-max_pixels",
            "2073600",
            "-probesize",
            "32768",
            "-analyzeduration",
            "0",
            "-f",
            "h264",
            "-i",
            "pipe:0",
            "-noautoscale",
            "-an",
            "-vf",
            "hwdownload,format=nv12,scale=640:480:force_original_aspect_ratio=decrease,pad=640:480:(ow-iw)/2:(oh-ih)/2,format=rgba",
            "-pix_fmt",
            "rgba",
            "-f",
            "rawvideo",
            "pipe:1",
        ]);
    command
}
fn decode_command(backend: DecodeBackend) -> Result<Command, &'static str> {
    match backend {
        DecodeBackend::Vaapi => {
            let (vaapi, ffmpeg) = gpu_decode().ok_or("decoder de vídeo da GPU indisponível.")?;
            Ok(vaapi_decode_command(&ffmpeg, &vaapi, true))
        }
        DecodeBackend::Software => {
            let mut command = Command::new("ffmpeg");
            command.args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-fflags",
                "nobuffer",
                "-flags",
                "low_delay",
                "-max_pixels",
                "2073600",
                "-probesize",
                "32768",
                "-analyzeduration",
                "0",
                "-f",
                "h264",
                "-i",
                "pipe:0",
                "-an",
                "-vf",
                "scale=640:480:force_original_aspect_ratio=decrease,pad=640:480:(ow-iw)/2:(oh-ih)/2",
                "-pix_fmt",
                "rgba",
                "-f",
                "rawvideo",
                "pipe:1",
            ]);
            Ok(command)
        }
    }
}

#[derive(Default)]
struct AnnexB {
    bytes: Vec<u8>,
    unit: Vec<Vec<u8>>,
    unit_bytes: usize,
}
fn start_code(bytes: &[u8], from: usize) -> Option<(usize, usize)> {
    (from..bytes.len().saturating_sub(2)).find_map(|i| {
        if bytes.get(i..i + 4) == Some(&[0, 0, 0, 1]) {
            Some((i, 4))
        } else if bytes.get(i..i + 3) == Some(&[0, 0, 1]) {
            Some((i, 3))
        } else {
            None
        }
    })
}
impl AnnexB {
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<AccessUnit>, ()> {
        if self.bytes.len().saturating_add(bytes.len()) > MAX_BUFFER {
            return Err(());
        }
        self.bytes.extend_from_slice(bytes);
        let mut units = Vec::new();
        while let Some((first, prefix)) = start_code(&self.bytes, 0) {
            let Some((next, _)) = start_code(&self.bytes, first + prefix) else {
                break;
            };
            let nal = self.bytes[first + prefix..next].to_vec();
            self.bytes.drain(..next);
            if nal.is_empty() {
                continue;
            }
            if nal[0] & 31 == 9 {
                if !self.unit.is_empty() {
                    let nals = std::mem::take(&mut self.unit);
                    let keyframe = nals.iter().any(|n| n[0] & 31 == 5);
                    units.push(AccessUnit { nals, keyframe });
                    self.unit_bytes = 0;
                }
                continue;
            }
            if self.unit.len() >= 128 || self.unit_bytes.saturating_add(nal.len()) > MAX_BUFFER {
                return Err(());
            }
            self.unit_bytes += nal.len();
            self.unit.push(nal);
        }
        Ok(units)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cached_gpu_is_probed_again_only_after_its_render_node_disappears() {
        let node = std::env::temp_dir().join(format!("teams-render-node-{}", std::process::id()));
        std::fs::write(&node, []).unwrap();
        let cache = Cached::<PathBuf>::new();
        let probes = std::cell::Cell::new(0);
        let get = || {
            cache.get(
                |found| found.exists(),
                || {
                    probes.set(probes.get() + 1);
                    node.exists().then(|| node.clone())
                },
            )
        };
        assert_eq!(get(), Some(node.clone()));
        assert_eq!(get(), Some(node.clone()));
        assert_eq!(probes.get(), 1);
        std::fs::remove_file(&node).unwrap();
        assert_eq!(get(), None);
        assert_eq!(get(), None);
        assert_eq!(probes.get(), 2);
    }
    #[test]
    fn decode_probe_tries_the_encoding_gpu_first_and_each_candidate_once() {
        let node = |name: &str| Vaapi {
            device: name.into(),
            driver: None,
        };
        let candidates = vec![node("a"), node("b"), node("c")];
        assert_eq!(
            preferred_first(candidates.clone(), Some(&node("b"))),
            [node("b"), node("a"), node("c")]
        );
        assert_eq!(preferred_first(candidates.clone(), None), candidates);
    }
    #[test]
    fn annex_b_handles_chunk_boundaries_and_bounds_untrusted_units() {
        let mut parser = AnnexB::default();
        let input = [
            0, 0, 0, 1, 9, 0xf0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 1, 0x65, 3, 0, 0, 0, 1,
            9, 0xf0, 0, 0, 1, 0x41, 4, 0, 0, 1, 9, 0xf0,
        ];
        let mut frames = Vec::new();
        for byte in input {
            frames.extend(parser.push(&[byte]).unwrap());
        }
        assert_eq!(frames.len(), 1);
        assert!(frames[0].keyframe);
        assert_eq!(frames[0].nals.len(), 3);
        assert!(parser.push(&vec![7; MAX_BUFFER + 1]).is_err());
    }
    #[test]
    fn synthetic_cpu_encoder_produces_real_h264_and_stops_without_camera_access() {
        let mut command = base(Backend::OpenH264);
        command.args(["-re", "-f", "lavfi", "-i", "testsrc2=size=640x480:rate=15"]);
        output(&mut command, Backend::OpenH264);
        let encoder = Encoder::spawn(command, Backend::OpenH264).unwrap();
        let unit = encoder.frames.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(unit.keyframe);
        assert!(unit.nals.iter().any(|n| n[0] & 31 == 7));
        encoder.stop();
    }
    #[test]
    fn widescreen_decode_preserves_aspect_instead_of_stretching() {
        let mut command = base(Backend::OpenH264);
        command.args([
            "-re",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:size=640x360:rate=15",
        ]);
        output(&mut command, Backend::OpenH264);
        let encoder = Encoder::spawn(command, Backend::OpenH264).unwrap();
        let decoder = Decoder::start().unwrap();
        let deadline = Instant::now() + Duration::from_secs(6);
        let frame = loop {
            assert!(
                Instant::now() < deadline,
                "decoder produced no widescreen frame"
            );
            if let Ok(unit) = encoder.frames.recv_timeout(Duration::from_millis(20)) {
                decoder.push(&unit);
            }
            if let Some(frame) = decoder.take_frame() {
                break frame;
            }
        };
        let iced::widget::image::Handle::Rgba {
            width,
            height,
            pixels,
            ..
        } = frame
        else {
            panic!("expected RGBA");
        };
        assert_eq!((width, height), (640, 480));
        let pixel = |x: usize, y: usize| &pixels[(y * 640 + x) * 4..(y * 640 + x) * 4 + 3];
        assert!(
            pixel(320, 5).iter().all(|v| *v < 10),
            "top border must be black"
        );
        assert!(
            pixel(320, 475).iter().all(|v| *v < 10),
            "bottom border must be black"
        );
        assert!(
            pixel(320, 240)[0] > 200 && pixel(320, 240)[1] < 20,
            "red center must remain visible"
        );
        encoder.stop();
    }
    #[test]
    fn render_nodes_are_found_in_numeric_order() {
        let dir = std::env::temp_dir().join(format!("teams-render-nodes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["card0", "renderD129", "renderD128", "renderDx", "by-path"] {
            std::fs::write(dir.join(name), []).unwrap();
        }
        let found = render_devices(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found, [dir.join("renderD128"), dir.join("renderD129")]);
    }
    #[test]
    fn gpu_h264_encode_and_decode_use_vaapi() {
        assert_eq!(Encoder::probe().unwrap(), Backend::Vaapi);
        let decoder = Decoder::start().unwrap();
        assert_eq!(decoder.backend, DecodeBackend::Vaapi);
    }
}
