use crate::config::VoiceModelSize;
use anyhow::{anyhow, Context, Result};
use reqwest::Client;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::process::Command as TokioCommand;

pub const WHISPERFILE_URL: &str =
    "https://github.com/mozilla-ai/llamafile/releases/download/0.10.7/whisperfile-0.10.7";
const SAMPLE_RATE: u32 = 16_000;
const MAX_PCM_BYTES: usize = (SAMPLE_RATE as usize) * 2 * 120; // 120s mono s16le

pub fn voice_dir() -> PathBuf {
    let base = dirs::data_local_dir().unwrap_or_else(|| {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(home).join(".local").join("share")
    });
    base.join("kiko").join("voice")
}

pub fn engine_path() -> PathBuf {
    voice_dir().join("whisperfile")
}

pub fn native_engine_path() -> PathBuf {
    voice_dir().join("whisper-cli")
}

pub fn active_engine_path() -> Option<PathBuf> {
    if let Some(sys) = find_system_whisper_cli() {
        return Some(sys);
    }
    let native = native_engine_path();
    if fs::metadata(&native)
        .map(|m| m.is_file() && m.len() > 200_000)
        .unwrap_or(false)
    {
        return Some(native);
    }
    let legacy = engine_path();
    if fs::metadata(&legacy)
        .map(|m| m.is_file() && m.len() > 1_000_000)
        .unwrap_or(false)
    {
        return Some(legacy);
    }
    None
}

fn has_vulkan_runtime() -> bool {
    [
        "/lib64/libvulkan.so.1",
        "/usr/lib64/libvulkan.so.1",
        "/usr/lib/x86_64-linux-gnu/libvulkan.so.1",
        "/usr/lib/libvulkan.so.1",
    ]
    .iter()
    .any(|p| Path::new(p).exists())
}

pub fn model_path(size: VoiceModelSize) -> PathBuf {
    voice_dir().join(size.filename())
}

pub fn is_engine_installed() -> bool {
    if find_system_whisper_cli().is_some() {
        return true;
    }
    if fs::metadata(native_engine_path())
        .map(|m| m.is_file() && m.len() > 200_000)
        .unwrap_or(false)
    {
        return true;
    }
    // Keep whisperfile valid as fallback on non-x86_64/aarch64 targets.
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        return fs::metadata(engine_path())
            .map(|m| m.is_file() && m.len() > 1_000_000)
            .unwrap_or(false);
    }
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    {
        false
    }
}

pub fn is_model_installed(size: VoiceModelSize) -> bool {
    fs::metadata(model_path(size))
        .map(|m| m.is_file() && m.len() > 1_000_000)
        .unwrap_or(false)
}

pub fn is_voice_ready(size: VoiceModelSize) -> bool {
    is_engine_installed() && is_model_installed(size)
}

pub fn has_cached_models() -> bool {
    let dir = voice_dir();
    fs::read_dir(dir)
        .ok()
        .map(|entries| {
            entries
                .flatten()
                .any(|e| e.path().extension().and_then(|x| x.to_str()) == Some("bin"))
        })
        .unwrap_or(false)
}

pub fn clear_cached_models() -> Result<usize> {
    let dir = voice_dir();
    if !dir.is_dir() {
        return Ok(0);
    }
    let mut removed = 0usize;
    for entry in fs::read_dir(&dir)?.flatten() {
        let p = entry.path();
        if p.is_file() {
            let ext = p.extension().and_then(|x| x.to_str()).unwrap_or("");
            if ext == "bin" || ext == "part" {
                let _ = fs::remove_file(&p);
                if ext == "bin" {
                    removed += 1;
                }
            }
        }
    }
    Ok(removed)
}

#[derive(Default)]
pub struct DownloadProgress {
    pub downloaded: AtomicU64,
    pub total: AtomicU64,
    label: Mutex<String>,
}

impl DownloadProgress {
    pub fn new(initial: &str) -> Arc<Self> {
        Arc::new(Self {
            downloaded: AtomicU64::new(0),
            total: AtomicU64::new(0),
            label: Mutex::new(initial.to_string()),
        })
    }

    pub fn set_stage(&self, text: &str) {
        self.downloaded.store(0, Ordering::Relaxed);
        self.total.store(0, Ordering::Relaxed);
        if let Ok(mut g) = self.label.lock() {
            *g = text.to_string();
        }
    }

    pub fn stage(&self) -> String {
        self.label
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "voice".to_string())
    }

    pub fn snapshot(&self) -> (String, u64, u64, u8) {
        let dl = self.downloaded.load(Ordering::Relaxed);
        let tot = self.total.load(Ordering::Relaxed);
        let pct = if tot > 0 {
            ((dl.saturating_mul(100)) / tot).min(100) as u8
        } else {
            0
        };
        (self.stage(), dl, tot, pct)
    }
}

pub async fn ensure_voice_ready(
    size: VoiceModelSize,
    progress: Arc<DownloadProgress>,
) -> Result<(Option<PathBuf>, PathBuf)> {
    let dir = voice_dir();
    fs::create_dir_all(&dir).with_context(|| format!("Failed creating {}", dir.display()))?;

    let sys_cli = find_system_whisper_cli();
    let resolved_engine = if sys_cli.is_some() {
        sys_cli
    } else if !is_engine_installed() {
        progress.set_stage("engine");
        let native = native_engine_path();
        let mut native_urls = Vec::new();
        #[cfg(target_arch = "x86_64")]
        {
            if has_vulkan_runtime() {
                native_urls.push(
                    "https://github.com/maxy618/kiko/releases/latest/download/whisper-cli-x86_64-linux-vulkan.tar.gz".to_string(),
                );
            }
            native_urls.push(
                "https://github.com/maxy618/kiko/releases/latest/download/whisper-cli-x86_64-linux.tar.gz".to_string(),
            );
        }
        #[cfg(target_arch = "aarch64")]
        {
            native_urls.push(
                "https://github.com/maxy618/kiko/releases/latest/download/whisper-cli-aarch64-linux.tar.gz".to_string(),
            );
        }

        let mut installed_native = false;
        for url in native_urls {
            let tmp_tar = dir.join("whisper-cli.tar.gz");
            if download_single_tarball(&url, &tmp_tar, &progress).await.is_ok() {
                let unpack = TokioCommand::new("tar")
                    .args(["-xzf"])
                    .arg(&tmp_tar)
                    .args(["-C"])
                    .arg(&dir)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await;
                let _ = fs::remove_file(&tmp_tar);
                if unpack.is_ok_and(|s| s.success())
                    && fs::metadata(&native)
                        .map(|m| m.is_file() && m.len() > 200_000)
                        .unwrap_or(false)
                {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = fs::set_permissions(&native, fs::Permissions::from_mode(0o755));
                    }
                    installed_native = true;
                    break;
                }
            }
            let _ = fs::remove_file(&tmp_tar);
        }

        if installed_native {
            // Remove stale legacy whisperfile once native whisper-cli is ready (~60 MB saved).
            let legacy = engine_path();
            if legacy != native && legacy.is_file() {
                let _ = fs::remove_file(&legacy);
            }
            Some(native)
        } else {
            let local_engine = engine_path();
            if !fs::metadata(&local_engine)
                .map(|m| m.is_file() && m.len() > 1_000_000)
                .unwrap_or(false)
            {
                download_from_mirrors(&[WHISPERFILE_URL.to_string()], &local_engine, &progress)
                    .await?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&local_engine, fs::Permissions::from_mode(0o755));
                }
            }
            Some(local_engine)
        }
    } else {
        active_engine_path()
    };

    let mpath = model_path(size);
    if !is_model_installed(size) {
        progress.set_stage(size.display_name());
        download_from_mirrors(&size.download_urls(), &mpath, &progress).await?;
    }

    Ok((resolved_engine, mpath))
}

async fn download_single_tarball(
    url: &str,
    dest: &Path,
    progress: &Arc<DownloadProgress>,
) -> Result<()> {
    use std::io::Write;
    let client = build_download_client(false)?;
    let mut resp = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("Failed connecting to {url}"))?
        .error_for_status()
        .with_context(|| format!("HTTP error from {url}"))?;
    let total = resp.content_length().unwrap_or(0);
    progress.downloaded.store(0, Ordering::Relaxed);
    progress.total.store(total, Ordering::Relaxed);
    let mut file = fs::File::create(dest)?;
    let mut written = 0u64;
    while let Some(chunk) = resp.chunk().await? {
        file.write_all(&chunk)?;
        written = written.saturating_add(chunk.len() as u64);
        progress.downloaded.store(written, Ordering::Relaxed);
    }
    file.flush().ok();
    if written < 100_000 {
        let _ = fs::remove_file(dest);
        return Err(anyhow!("Tarball too small ({written} bytes)"));
    }
    Ok(())
}

fn build_download_client(http1_only: bool) -> Result<Client> {
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(12))
        .read_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(600))
        .tcp_keepalive(Duration::from_secs(15))
        .pool_max_idle_per_host(0)
        .user_agent(concat!("kiko/", env!("CARGO_PKG_VERSION")));
    if http1_only {
        builder = builder.http1_only();
    }
    builder.build().context("Failed creating HTTP client")
}

fn parse_content_range_total(header_val: &str) -> Option<u64> {
    let (_, total) = header_val.trim().rsplit_once('/')?;
    if total == "*" {
        return None;
    }
    total.trim().parse::<u64>().ok()
}

async fn download_from_mirrors(
    urls: &[String],
    dest: &Path,
    progress: &Arc<DownloadProgress>,
) -> Result<()> {
    if urls.is_empty() {
        return Err(anyhow!("No download URLs configured."));
    }
    let backoffs = [0u64, 1, 1, 2, 2, 3];
    let mut last_err = None;
    for (attempt, &delay) in backoffs.iter().enumerate() {
        if delay > 0 {
            tokio::time::sleep(Duration::from_secs(delay)).await;
        }
        let url = &urls[attempt % urls.len()];
        let http1_only = (attempt / urls.len()) % 2 == 1;
        let client = match build_download_client(http1_only) {
            Ok(c) => c,
            Err(e) => {
                last_err = Some(e);
                continue;
            }
        };
        match download_file_resumable(&client, url, dest, progress).await {
            Ok(()) => return Ok(()),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("Download failed from {}", urls[0])))
}

async fn download_file_resumable(
    client: &Client,
    url: &str,
    dest: &Path,
    progress: &Arc<DownloadProgress>,
) -> Result<()> {
    use reqwest::header::{CONTENT_RANGE, RANGE};
    use reqwest::StatusCode;
    use std::io::Write;

    let part = dest.with_extension(format!(
        "{}.part",
        dest.extension().and_then(|e| e.to_str()).unwrap_or("dl")
    ));
    let existing = fs::metadata(&part)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .unwrap_or(0);

    let mut req = client.get(url);
    if existing > 0 {
        req = req.header(RANGE, format!("bytes={existing}-"));
    }

    let mut resp = req
        .send()
        .await
        .with_context(|| format!("Failed connecting to {url}"))?;

    if resp.status() == StatusCode::RANGE_NOT_SATISFIABLE {
        let _ = fs::remove_file(&part);
        return Err(anyhow!("Range reset required for {url}"));
    }

    let status = resp.status();
    if !status.is_success() {
        return Err(anyhow!("HTTP {status} from {url}"));
    }

    let (mut file, mut written, total) = if status == StatusCode::PARTIAL_CONTENT && existing > 0 {
        let range_total = resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range_total);
        let total = range_total
            .or_else(|| resp.content_length().map(|len| existing.saturating_add(len)))
            .unwrap_or(0);
        let f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&part)
            .with_context(|| format!("Failed opening {}", part.display()))?;
        (f, existing, total)
    } else {
        let total = resp.content_length().unwrap_or(0);
        let f = fs::File::create(&part)
            .with_context(|| format!("Failed creating {}", part.display()))?;
        (f, 0u64, total)
    };

    progress.downloaded.store(written, Ordering::Relaxed);
    progress.total.store(total, Ordering::Relaxed);

    while let Some(chunk) = resp.chunk().await.context("Download stream error")? {
        file.write_all(&chunk).context("Disk write failed")?;
        written = written.saturating_add(chunk.len() as u64);
        progress.downloaded.store(written, Ordering::Relaxed);
    }
    file.flush().ok();

    if total > 0 && written < total {
        return Err(anyhow!("Incomplete download: {written}/{total} bytes"));
    }
    if written <= 1_000_000 {
        let _ = fs::remove_file(&part);
        return Err(anyhow!("Downloaded file too small ({written} bytes)"));
    }

    fs::rename(&part, dest)
        .with_context(|| format!("Failed finalizing {}", dest.display()))?;
    Ok(())
}

fn find_system_whisper_cli() -> Option<PathBuf> {
    for bin in ["whisper-cli", "whisper-cpp"] {
        if let Some(p) = which_bin(bin) {
            return Some(p);
        }
    }
    None
}

fn which_bin(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

pub struct AudioRecorder {
    child: Child,
    pcm: Arc<Mutex<Vec<u8>>>,
    bars: Arc<Mutex<[u8; 12]>>,
    stop_flag: Arc<AtomicBool>,
    reader_handle: Option<thread::JoinHandle<()>>,
}

impl AudioRecorder {
    pub fn start() -> Result<Self> {
        let (bin, args): (&str, Vec<&str>) = if which_bin("pw-record").is_some() {
            (
                "pw-record",
                vec!["--container=raw", "--format=s16", "--rate=16000", "--channels=1", "-"],
            )
        } else if which_bin("parecord").is_some() {
            (
                "parecord",
                vec!["--format=s16le", "--rate=16000", "--channels=1", "--raw"],
            )
        } else if which_bin("arecord").is_some() {
            (
                "arecord",
                vec!["-q", "-f", "S16_LE", "-r", "16000", "-c", "1", "-t", "raw"],
            )
        } else {
            return Err(anyhow!("No mic recorder found (pw-record, parecord, or arecord)."));
        };

        let mut child = Command::new(bin)
            .args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("Failed starting {bin}"))?;

        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("Failed opening {bin} audio stream"))?;

        let pcm = Arc::new(Mutex::new(Vec::with_capacity(SAMPLE_RATE as usize * 2 * 10)));
        let bars = Arc::new(Mutex::new([0u8; 12]));
        let stop_flag = Arc::new(AtomicBool::new(false));

        let pcm_clone = Arc::clone(&pcm);
        let bars_clone = Arc::clone(&bars);
        let stop_clone = Arc::clone(&stop_flag);

        let reader_handle = thread::spawn(move || {
            let mut buf = [0u8; 1600]; // ~50ms @ 16kHz s16le
            while !stop_clone.load(Ordering::Relaxed) {
                match stdout.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let lvl = compute_rms_bar(&buf[..n]);
                        if let Ok(mut b) = bars_clone.lock() {
                            b.rotate_left(1);
                            b[11] = lvl;
                        }
                        if let Ok(mut p) = pcm_clone.lock() {
                            if p.len() < MAX_PCM_BYTES {
                                let rem = MAX_PCM_BYTES - p.len();
                                p.extend_from_slice(&buf[..n.min(rem)]);
                            } else {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            child,
            pcm,
            bars,
            stop_flag,
            reader_handle: Some(reader_handle),
        })
    }

    pub fn equalizer_bars(&self) -> [u8; 12] {
        self.bars.lock().map(|g| *g).unwrap_or([0u8; 12])
    }

    pub fn stop_and_write_wav(mut self) -> Result<(PathBuf, f32)> {
        self.stop_flag.store(true, Ordering::Relaxed);
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(h) = self.reader_handle.take() {
            let _ = h.join();
        }
        let data = self.pcm.lock().map(|g| g.clone()).unwrap_or_default();
        if data.len() < 3200 {
            return Err(anyhow!("Recording too short."));
        }
        if !has_speech(&data) {
            return Err(anyhow!("No speech detected."));
        }
        let duration = data.len() as f32 / (SAMPLE_RATE as f32 * 2.0);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!("kiko_voice_{}_{ts}.wav", std::process::id()));
        let wav = encode_wav_s16le(&data, SAMPLE_RATE);
        fs::write(&path, wav).with_context(|| format!("Failed writing {}", path.display()))?;
        Ok((path, duration))
    }

    pub fn cancel(mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(h) = self.reader_handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for AudioRecorder {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Cleans raw 16-bit mono PCM for Whisper:
/// 1) 80 Hz 1-pole high-pass filter (strips DC bias and fan/desk rumble)
/// 2) Adaptive energy-VAD leading/trailing silence trimming (keeps 240 ms margins)
/// 3) Gentle 99th-percentile AGC normalization (up to 14x) + tanh soft limiter
/// 4) 150 ms zero-silence framing on both ends so Whisper does not clip syllables
pub fn preprocess_pcm_s16le(pcm: &[u8], sample_rate: u32) -> Vec<u8> {
    if pcm.len() < 2 || sample_rate == 0 {
        return Vec::new();
    }

    let raw_samples: Vec<f32> = pcm
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
        .collect();
    if raw_samples.is_empty() {
        return Vec::new();
    }

    // 1) 80 Hz 1-pole high-pass filter
    let rc = 1.0f32 / (2.0 * std::f32::consts::PI * 80.0);
    let dt = 1.0f32 / sample_rate as f32;
    let alpha = rc / (rc + dt);
    let mut filtered = Vec::with_capacity(raw_samples.len());
    let mut prev_x = 0.0f32;
    let mut prev_y = 0.0f32;
    for &x in &raw_samples {
        let y = alpha * (prev_y + x - prev_x);
        prev_x = x;
        prev_y = y;
        filtered.push(y);
    }

    // 2) Adaptive energy-VAD leading/trailing silence trimming (20 ms frames)
    let frame_len = ((sample_rate / 50) as usize).max(1);
    let min_keep = ((sample_rate * 35) / 100) as usize; // 0.35 s
    let pad_frames = 12usize; // 240 ms pad each side
    let trimmed: &[f32] = if filtered.len() >= frame_len * 4 {
        let mut frame_rms: Vec<f32> = filtered
            .chunks(frame_len)
            .map(|fr| {
                let sum_sq: f32 = fr.iter().map(|s| s * s).sum();
                (sum_sq / fr.len() as f32).sqrt()
            })
            .collect();
        let mut sorted = frame_rms.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let p20_idx = sorted.len() / 5;
        let noise_floor = sorted[p20_idx];
        let thresh = (noise_floor * 2.5).max(0.0035);

        let first = frame_rms.iter().position(|&r| r >= thresh);
        let last = frame_rms.iter().rposition(|&r| r >= thresh);
        frame_rms.clear();

        if let (Some(f), Some(l)) = (first, last) {
            let start_frame = f.saturating_sub(pad_frames);
            let end_frame = (l + pad_frames + 1) * frame_len;
            let start = (start_frame * frame_len).min(filtered.len());
            let end = end_frame.min(filtered.len());
            if end.saturating_sub(start) >= min_keep {
                &filtered[start..end]
            } else {
                &filtered[..]
            }
        } else {
            &filtered[..]
        }
    } else {
        &filtered[..]
    };

    // 3) Gentle 99th-percentile AGC normalization + smooth soft limiter
    let mut mags: Vec<f32> = trimmed.iter().map(|s| s.abs()).collect();
    mags.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p99_idx = ((mags.len().saturating_sub(1)) * 99) / 100;
    let p99 = mags[p99_idx];
    let gain = if p99 > 0.0015 {
        (0.65 / p99).clamp(1.0, 14.0)
    } else {
        1.0
    };

    // 4) Prepend and append 150 ms zero-silence framing
    let pad_samples = ((sample_rate * 15) / 100) as usize;
    let mut out = Vec::with_capacity((trimmed.len() + pad_samples * 2) * 2);
    out.resize(pad_samples * 2, 0u8);
    for &x in trimmed {
        let mut y = x * gain;
        let ay = y.abs();
        if ay > 0.90 {
            y = y.signum() * (0.90 + 0.10 * ((ay - 0.90) / 0.10).tanh());
        }
        let s = (y.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        out.extend_from_slice(&s.to_le_bytes());
    }
    out.resize(out.len() + pad_samples * 2, 0u8);
    out
}

pub fn encode_wav_s16le(pcm: &[u8], sample_rate: u32) -> Vec<u8> {
    let filtered = preprocess_pcm_s16le(pcm, sample_rate);
    let data_len = filtered.len() as u32;
    let byte_rate = sample_rate * 2;
    let mut out = Vec::with_capacity(44 + filtered.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36u32.saturating_add(data_len)).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(&filtered);
    out
}

pub fn has_speech(pcm_s16le: &[u8]) -> bool {
    pcm_s16le
        .chunks(1600)
        .any(|chunk| compute_rms_bar(chunk) > 0)
}

pub fn compute_rms_bar(pcm_s16le: &[u8]) -> u8 {
    let mut sum = 0.0f64;
    let mut count = 0usize;
    for chunk in pcm_s16le.chunks_exact(2) {
        let sample = i16::from_le_bytes([chunk[0], chunk[1]]) as f64 / 32768.0;
        sum += sample;
        count += 1;
    }
    if count == 0 {
        return 0;
    }
    let mean = sum / count as f64;
    let mut sum_sq = 0.0f64;
    for chunk in pcm_s16le.chunks_exact(2) {
        let ac = (i16::from_le_bytes([chunk[0], chunk[1]]) as f64 / 32768.0) - mean;
        sum_sq += ac * ac;
    }
    let ac_rms = (sum_sq / count as f64).sqrt();
    if ac_rms < 0.0018 {
        return 0;
    }
    let db = 20.0 * ac_rms.max(1e-6).log10();
    let norm = ((db + 52.0) / 42.0).clamp(0.0, 1.0);
    (norm * 8.0).round() as u8
}

/// Blends live AC-RMS history with a subtle breathing wave so the meter always feels alive.
pub fn compute_waveform_levels(history: &[u8; 12], tick: usize) -> [u8; 12] {
    let mut out = [0u8; 12];
    for (i, &lvl) in history.iter().enumerate() {
        let phase = (tick as f64) * 0.35 + (i as f64) * 0.65;
        let idle = ((phase.sin() + 1.0) * 0.85).round() as u8;
        let val = if lvl == 0 {
            idle
        } else {
            let ripple = ((phase * 1.3).sin() * 0.7).round() as isize;
            (lvl as isize + ripple).clamp(1, 7) as u8
        };
        out[i] = val.min(7);
    }
    out
}

#[cfg(test)]
pub fn render_equalizer_bars(history: &[u8; 12], tick: usize) -> String {
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let levels = compute_waveform_levels(history, tick);
    let mut out = String::with_capacity(12 * 3);
    for lvl in levels {
        out.push(BLOCKS[(lvl as usize).min(7)]);
    }
    out
}

/// Sleek spaced multi-tone ANSI waveform (10 bars + gaps = 19 cols) for the inline prompt bar.
pub fn render_waveform_ansi(history: &[u8; 12], tick: usize) -> String {
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let levels = compute_waveform_levels(history, tick);
    let mut out = String::with_capacity(256);
    for (i, &lvl) in levels[2..12].iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let rgb = match lvl {
            0..=1 => "124;106;178",
            2..=3 => "167;139;250",
            4..=5 => "244;114;182",
            _ => "255;204;224",
        };
        out.push_str(&format!("\x1b[38;2;{rgb}m{}\x1b[0m", BLOCKS[(lvl as usize).min(7)]));
    }
    out
}

/// Sleek spaced multi-tone Ratatui waveform spans for in-frame VoiceDictation overlay.
#[cfg(feature = "tui")]
pub fn render_waveform_spans(
    history: &[u8; 12],
    tick: usize,
    bg: Option<ratatui::style::Color>,
) -> Vec<ratatui::text::Span<'static>> {
    use ratatui::style::{Color, Modifier, Style};
    use ratatui::text::Span;
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let levels = compute_waveform_levels(history, tick);
    let mut spans = Vec::with_capacity(20);
    for (i, &lvl) in levels.iter().enumerate() {
        if i > 0 {
            let sp = match bg {
                Some(c) => Span::styled(" ", Style::default().bg(c)),
                None => Span::raw(" "),
            };
            spans.push(sp);
        }
        let fg = match lvl {
            0..=1 => Color::Rgb(124, 106, 178),
            2..=3 => Color::Rgb(167, 139, 250),
            4..=5 => Color::Rgb(244, 114, 182),
            _ => Color::Rgb(255, 204, 224),
        };
        let mut st = Style::default().fg(fg);
        if lvl >= 4 {
            st = st.add_modifier(Modifier::BOLD);
        }
        if let Some(c) = bg {
            st = st.bg(c);
        }
        spans.push(Span::styled(BLOCKS[(lvl as usize).min(7)].to_string(), st));
    }
    spans
}

async fn run_whisper_once(
    exe: &Path,
    use_sh: bool,
    args: &[String],
    vk_device: Option<&str>,
    timeout_secs: u64,
) -> Result<std::process::Output> {
    let mut cmd = if use_sh {
        let mut c = TokioCommand::new("sh");
        c.arg(exe);
        c
    } else {
        TokioCommand::new(exe)
    };
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dev) = vk_device {
        cmd.env("GGML_VK_VISIBLE_DEVICES", dev);
    }
    match tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output()).await {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(e)) => Err(anyhow!("Failed executing whisper engine: {e}")),
        Err(_) => Err(anyhow!("Transcription timed out ({timeout_secs}s).")),
    }
}

/// Inspects `/sys/class/drm/card*/device/vendor` to avoid Intel Mesa Vulkan hangs.
/// Returns `Some(vk_index)` to select a discrete NVIDIA/AMD Vulkan device, or `None` to use CPU `-ng`.
pub fn detect_fast_vulkan_device() -> Option<&'static str> {
    let Ok(entries) = fs::read_dir("/sys/class/drm") else {
        return None;
    };
    let mut vendors: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        let vpath = entry.path().join("device/vendor");
        if let Ok(raw) = fs::read_to_string(vpath) {
            let v = raw.trim().to_ascii_lowercase();
            if !v.is_empty() {
                vendors.push(v);
            }
        }
    }
    let has_intel = vendors.iter().any(|v| v == "0x8086");
    let has_dgpu = vendors.iter().any(|v| v == "0x10de" || v == "0x1002");
    if has_dgpu && has_intel {
        Some("1")
    } else if has_dgpu {
        Some("0")
    } else {
        None
    }
}

pub async fn transcribe_wav(
    engine: Option<&Path>,
    model: &Path,
    wav_path: &Path,
    language: &str,
) -> Result<String> {
    let model_str = model.to_string_lossy().to_string();
    let wav_str = wav_path.to_string_lossy().to_string();
    let threads = (std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        / 2)
    .clamp(2, 8);

    let resolved = find_system_whisper_cli()
        .or_else(|| engine.map(PathBuf::from))
        .or_else(active_engine_path);
    let Some(exe) = resolved else {
        let _ = fs::remove_file(wav_path);
        return Err(anyhow!("Voice engine not found."));
    };
    let use_sh = exe.file_name().and_then(|n| n.to_str()) == Some("whisperfile");

    let lang = if language.trim().is_empty() {
        "auto"
    } else {
        language.trim()
    };

    let base_args = vec![
        "-m".to_string(),
        model_str,
        "-f".to_string(),
        wav_str,
        "-l".to_string(),
        lang.to_string(),
        "-t".to_string(),
        threads.to_string(),
        "-mc".to_string(),
        "0".to_string(),
        "-et".to_string(),
        "2.2".to_string(),
        "-lpt".to_string(),
        "-1.0".to_string(),
        "-nth".to_string(),
        "0.6".to_string(),
        "-tp".to_string(),
        "0.0".to_string(),
        "-tpi".to_string(),
        "0.2".to_string(),
        "-nt".to_string(),
        "-np".to_string(),
        "-sns".to_string(),
    ];

    let with_decode = |best_of: &str, beam: &str, no_gpu: bool| -> Vec<String> {
        let mut a = base_args.clone();
        a.extend([
            "-bo".to_string(),
            best_of.to_string(),
            "-bs".to_string(),
            beam.to_string(),
        ]);
        if no_gpu {
            a.push("-ng".to_string());
        }
        a
    };

    let out = if use_sh {
        run_whisper_once(&exe, true, &with_decode("1", "1", false), None, 45).await
    } else if let Some(vk_dev) = detect_fast_vulkan_device() {
        // Prefer discrete GPU Vulkan with tight timeout; fall back cleanly to fast CPU greedy `-ng`.
        match run_whisper_once(&exe, false, &with_decode("2", "2", false), Some(vk_dev), 15).await {
            Ok(res) if res.status.success() => Ok(res),
            _ => run_whisper_once(&exe, false, &with_decode("1", "1", true), None, 45).await,
        }
    } else {
        // Intel iGPU / CPU-only: go straight to `-ng` greedy decoding (fast even on weak CPUs).
        run_whisper_once(&exe, false, &with_decode("1", "1", true), None, 45).await
    };

    let _ = fs::remove_file(wav_path);

    let out = out?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let msg = stderr.trim();
        return Err(anyhow!(
            "Transcription failed{}",
            if msg.is_empty() {
                String::new()
            } else {
                format!(": {}", msg.lines().last().unwrap_or(msg))
            }
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    Ok(clean_transcript(&stdout))
}

fn strip_delimited_spans(input: &str, open: char, close: char) -> String {
    let mut out = String::with_capacity(input.len());
    let mut depth = 0usize;
    for ch in input.chars() {
        if open == close {
            if ch == open {
                depth = if depth == 0 { 1 } else { 0 };
                if depth == 0 {
                    out.push(' ');
                }
                continue;
            }
        } else if ch == open {
            depth += 1;
            continue;
        } else if ch == close && depth > 0 {
            depth -= 1;
            if depth == 0 {
                out.push(' ');
            }
            continue;
        }
        if depth == 0 {
            out.push(ch);
        }
    }
    out
}

fn norm_token(tok: &str) -> String {
    tok.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn is_silence_hallucination(text: &str) -> bool {
    let lowered: String = text
        .trim()
        .trim_matches(|c: char| !c.is_alphanumeric() && !c.is_whitespace())
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if lowered.is_empty() {
        return true;
    }
    if lowered.starts_with("субтитры ") || lowered.starts_with("редактор субтитров") {
        return true;
    }
    const KNOWN: &[&str] = &[
        "thank you",
        "thank you for watching",
        "thanks for watching",
        "please subscribe",
        "subscribe",
        "subtitles by",
        "субтитры сделал",
        "редактор субтитров",
        "спасибо за просмотр",
        "продолжение следует",
        "подписывайтесь на канал",
        "субтитры создавал",
        "dimatorzok",
        "dima torzok",
        "amara.org",
    ];
    KNOWN.contains(&lowered.as_str())
}

pub fn clean_transcript(raw: &str) -> String {
    // 1) Strip all [...], (...), and ♪...♪ non-speech markers (EN, RU, etc.)
    let s1 = strip_delimited_spans(raw, '[', ']');
    let s2 = strip_delimited_spans(&s1, '(', ')');
    let s3 = strip_delimited_spans(&s2, '♪', '♪');

    let mut tokens: Vec<String> = s3.split_whitespace().map(|w| w.to_string()).collect();
    if tokens.is_empty() {
        return String::new();
    }

    // Check if raw output is dominated by a single repeating word hallucination (>=5 repeats, >=75%)
    {
        let normed: Vec<String> = tokens.iter().map(|t| norm_token(t)).collect();
        let non_empty: Vec<&str> = normed.iter().map(String::as_str).filter(|s| !s.is_empty()).collect();
        if non_empty.len() >= 5 {
            let mut max_count = 0usize;
            for (i, w) in non_empty.iter().enumerate() {
                if non_empty[..i].contains(w) {
                    continue;
                }
                let cnt = non_empty.iter().filter(|x| *x == w).count();
                if cnt > max_count {
                    max_count = cnt;
                }
            }
            if max_count >= 5 && max_count * 4 >= non_empty.len() * 3 {
                return String::new();
            }
        }
    }

    // 2) Collapse 3+ consecutive repeating 1..=6 word n-gram loops until stable
    loop {
        let mut changed = false;
        let norms: Vec<String> = tokens.iter().map(|t| norm_token(t)).collect();
        'outer: for n in 1..=6 {
            if tokens.len() < n * 3 {
                break;
            }
            let mut i = 0usize;
            while i + n * 3 <= tokens.len() {
                let pat = &norms[i..i + n];
                if pat.iter().all(|p| p.is_empty()) {
                    i += 1;
                    continue;
                }
                let mut reps = 1usize;
                while i + (reps + 1) * n <= tokens.len()
                    && &norms[i + reps * n..i + (reps + 1) * n] == pat
                {
                    reps += 1;
                }
                if reps >= 3 {
                    tokens.drain(i + n..i + reps * n);
                    changed = true;
                    break 'outer;
                }
                i += 1;
            }
        }
        if !changed {
            break;
        }
    }

    let joined = tokens.join(" ");
    // 3) Drop known Whisper silence hallucinations
    if is_silence_hallucination(&joined) {
        String::new()
    } else {
        joined
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_valid_wav_header() {
        let pcm = vec![0u8; 320];
        let wav = encode_wav_s16le(&pcm, 16_000);
        // 150 ms zero pad on each end: 2400 * 2 bytes * 2 ends = 9600 bytes + 320 = 9920
        let expected_data = 320 + 16_000 * 15 / 100 * 2 * 2;
        assert_eq!(wav.len(), 44 + expected_data);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes(wav[40..44].try_into().unwrap()),
            expected_data as u32
        );
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
    }

    #[test]
    fn preprocess_trims_silence_boosts_quiet_mic_and_soft_limits() {
        let sr = 16_000u32;
        // 1s silence + 0.5s quiet 440Hz tone (~0.02 amp) + 1s silence
        let mut pcm = Vec::with_capacity((sr as usize) * 5);
        pcm.resize((sr as usize) * 2, 0u8); // 1s lead silence
        for i in 0..(sr as usize / 2) {
            let t = i as f32 / sr as f32;
            let s = ((2.0 * std::f32::consts::PI * 440.0 * t).sin() * 700.0) as i16;
            pcm.extend_from_slice(&s.to_le_bytes());
        }
        pcm.resize(pcm.len() + (sr as usize) * 2, 0u8); // 1s tail silence

        let out = preprocess_pcm_s16le(&pcm, sr);
        // Should be significantly shorter than original 2.5s (1.0s trimmed down to ~0.24s+0.15s per side)
        assert!(out.len() < pcm.len(), "expected silence trimming: {} vs {}", out.len(), pcm.len());
        // Peak should be boosted from ~700 toward ~0.65 * 32767 (~21300) without hard clipping
        let peak = out
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs())
            .max()
            .unwrap_or(0);
        assert!(peak > 5_000 && peak < 32_767, "unexpected normalized peak: {peak}");
    }

    #[test]
    fn rms_bar_and_equalizer_bounds() {
        let silence = vec![0u8; 200];
        assert_eq!(compute_rms_bar(&silence), 0);

        // Oscillating AC wave (with DC offset) registers loudly
        let loud: Vec<u8> = (0..100)
            .flat_map(|i| {
                let s: i16 = if i % 2 == 0 { 12000 } else { -12000 };
                s.to_le_bytes()
            })
            .collect();
        assert!(compute_rms_bar(&loud) >= 6);

        let bars = render_equalizer_bars(&[0, 2, 4, 8, 5, 1, 0, 3, 6, 2, 1, 0], 4);
        assert_eq!(bars.chars().count(), 12);
    }

    #[test]
    fn detects_speech_vs_silence() {
        let silence = vec![0u8; 6400];
        assert!(!has_speech(&silence));

        let mut quiet_then_voice = vec![0u8; 3200];
        for i in 0..800 {
            let s: i16 = if i % 2 == 0 { 6000 } else { -6000 };
            quiet_then_voice.extend_from_slice(&s.to_le_bytes());
        }
        assert!(has_speech(&quiet_then_voice));
    }

    #[test]
    fn cleans_whisper_noise_tokens() {
        assert_eq!(
            clean_transcript("  [BLANK_AUDIO]  установи\n  obsidian  (music) [Музыка] ♪lalala♪ "),
            "установи obsidian"
        );
        assert_eq!(clean_transcript("[BLANK_AUDIO]"), "");
        assert_eq!(clean_transcript("Itt. Itt. Itt. Itt. Itt. Itt."), "");
        assert_eq!(
            clean_transcript("it's a lot it's a lot it's a lot it's a lot"),
            "it's a lot"
        );
        assert_eq!(
            clean_transcript("проверь диск проверь диск проверь диск проверь диск"),
            "проверь диск"
        );
        assert_eq!(clean_transcript("Спасибо за просмотр!"), "");
        assert_eq!(clean_transcript("Субтитры сделал DimaTorzok"), "");
        assert_eq!(clean_transcript("Thank you for watching."), "");
        assert_eq!(clean_transcript("Посмотри, установлен ли Discord."), "Посмотри, установлен ли Discord.");
    }

    #[test]
    fn download_urls_include_mirror_and_parse_content_range() {
        let urls = VoiceModelSize::Medium.download_urls();
        assert!(urls.iter().any(|u| u.contains("huggingface.co") && u.contains("ggml-small-q5_1.bin")));
        assert!(urls.iter().any(|u| u.contains("hf-mirror.com") && u.contains("ggml-small-q5_1.bin")));
        assert_eq!(parse_content_range_total("bytes 0-99/12345"), Some(12345));
        assert_eq!(parse_content_range_total("bytes 1024-2047/59707625"), Some(59707625));
        assert_eq!(parse_content_range_total("bytes */123"), Some(123));
        assert_eq!(parse_content_range_total("bytes 0-10/*"), None);
        assert_eq!(parse_content_range_total("invalid"), None);
    }

    #[test]
    fn dc_biased_silence_returns_zero() {
        let dc_silence: Vec<u8> = (0..1600)
            .flat_map(|_| (9400i16).to_le_bytes())
            .collect();
        assert_eq!(compute_rms_bar(&dc_silence), 0);
        assert!(!has_speech(&dc_silence));
    }

    #[test]
    fn handles_empty_and_odd_length_pcm_buffers_safely() {
        assert_eq!(compute_rms_bar(&[]), 0);
        assert_eq!(compute_rms_bar(&[42]), 0);
        assert!(!has_speech(&[]));
        assert!(!has_speech(&[1, 2, 3]));
        let empty_wav = encode_wav_s16le(&[], 16_000);
        assert_eq!(empty_wav.len(), 44);
        assert_eq!(u32::from_le_bytes(empty_wav[40..44].try_into().unwrap()), 0);
        assert_eq!(clean_transcript("  [music] (applause) [BLANK_AUDIO] hello   world  "), "hello world");
    }
}
