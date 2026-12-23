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

pub fn model_path(size: VoiceModelSize) -> PathBuf {
    voice_dir().join(size.filename())
}

pub fn is_engine_installed() -> bool {
    // Allow system whisper-cli as an already-installed engine too
    if find_system_whisper_cli().is_some() {
        return true;
    }
    fs::metadata(engine_path())
        .map(|m| m.is_file() && m.len() > 1_000_000)
        .unwrap_or(false)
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
    let local_engine = engine_path();
    let resolved_engine = if sys_cli.is_some() {
        sys_cli
    } else {
        if !is_engine_installed() {
            progress.set_stage("engine");
            download_from_mirrors(&[WHISPERFILE_URL.to_string()], &local_engine, &progress).await?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&local_engine, fs::Permissions::from_mode(0o755));
            }
        }
        Some(local_engine)
    };

    let mpath = model_path(size);
    if !is_model_installed(size) {
        progress.set_stage(size.display_name());
        download_from_mirrors(&size.download_urls(), &mpath, &progress).await?;
    }

    Ok((resolved_engine, mpath))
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
                vec!["--format=s16", "--rate=16000", "--channels=1", "-"],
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

pub fn encode_wav_s16le(pcm: &[u8], sample_rate: u32) -> Vec<u8> {
    let data_len = pcm.len() as u32;
    let byte_rate = sample_rate * 2;
    let mut out = Vec::with_capacity(44 + pcm.len());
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
    out.extend_from_slice(pcm);
    out
}

pub fn has_speech(pcm_s16le: &[u8]) -> bool {
    pcm_s16le
        .chunks(1600)
        .any(|chunk| compute_rms_bar(chunk) > 0)
}

pub fn compute_rms_bar(pcm_s16le: &[u8]) -> u8 {
    let mut sum_sq = 0.0f64;
    let mut count = 0usize;
    for chunk in pcm_s16le.chunks_exact(2) {
        let sample = i16::from_le_bytes([chunk[0], chunk[1]]) as f64 / 32768.0;
        sum_sq += sample * sample;
        count += 1;
    }
    if count == 0 {
        return 0;
    }
    let rms = (sum_sq / count as f64).sqrt();
    // Map typical mic speech RMS (0.005..0.20) crisply across 0..=8
    let scaled = ((rms * 42.0).clamp(0.0, 1.0) * 8.0).round() as u8;
    scaled.min(8)
}

pub fn render_equalizer_bars(history: &[u8; 12], tick: usize) -> String {
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let mut out = String::with_capacity(12 * 3);
    for (i, &lvl) in history.iter().enumerate() {
        let breath = if (i + tick / 2) % 6 == 0 { 1 } else { 0 };
        let idx = (lvl as usize).max(breath).min(7);
        out.push(BLOCKS[idx]);
    }
    out
}

pub async fn transcribe_wav(engine: Option<&Path>, model: &Path, wav_path: &Path) -> Result<String> {
    let model_str = model.to_string_lossy().to_string();
    let wav_str = wav_path.to_string_lossy().to_string();

    let exec_result = if let Some(sys_cli) = find_system_whisper_cli() {
        TokioCommand::new(sys_cli)
            .args(["-m", &model_str, "-f", &wav_str, "-l", "auto", "-nt", "-np"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
    } else if let Some(eng) = engine {
        TokioCommand::new("sh")
            .arg(eng)
            .args([
                "-m", &model_str, "-f", &wav_str, "-l", "auto", "-nt", "-np", "-sns",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
    } else {
        let _ = fs::remove_file(wav_path);
        return Err(anyhow!("Voice engine not found."));
    };

    let _ = fs::remove_file(wav_path);

    let out = exec_result.context("Failed executing whisper engine")?;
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

pub fn clean_transcript(raw: &str) -> String {
    let mut cleaned = raw.to_string();
    for noise in [
        "[BLANK_AUDIO]",
        "[SILENCE]",
        "[silence]",
        "(music)",
        "[MUSIC]",
        "[music]",
        "(applause)",
        "[BLANK AUDIO]",
        "[_BEG_]",
        "[_TT_0]",
    ] {
        cleaned = cleaned.replace(noise, " ");
    }
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_valid_wav_header() {
        let pcm = vec![0u8; 320];
        let wav = encode_wav_s16le(&pcm, 16_000);
        assert_eq!(wav.len(), 44 + 320);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 320);
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
    }

    #[test]
    fn rms_bar_and_equalizer_bounds() {
        let silence = vec![0u8; 200];
        assert_eq!(compute_rms_bar(&silence), 0);

        let loud: Vec<u8> = (0..100)
            .flat_map(|_| (12000i16).to_le_bytes())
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
        for _ in 0..800 {
            quiet_then_voice.extend_from_slice(&(6000i16).to_le_bytes());
        }
        assert!(has_speech(&quiet_then_voice));
    }

    #[test]
    fn cleans_whisper_noise_tokens() {
        assert_eq!(
            clean_transcript("  [BLANK_AUDIO]  установи\n  obsidian  (music) "),
            "установи obsidian"
        );
        assert_eq!(clean_transcript("[BLANK_AUDIO]"), "");
    }

    #[test]
    fn download_urls_include_mirror_and_parse_content_range() {
        let urls = VoiceModelSize::Small.download_urls();
        assert!(urls.iter().any(|u| u.contains("huggingface.co")));
        assert!(urls.iter().any(|u| u.contains("hf-mirror.com")));
        assert_eq!(parse_content_range_total("bytes 0-99/12345"), Some(12345));
        assert_eq!(parse_content_range_total("bytes 1024-2047/59707625"), Some(59707625));
        assert_eq!(parse_content_range_total("bytes */123"), Some(123));
        assert_eq!(parse_content_range_total("bytes 0-10/*"), None);
        assert_eq!(parse_content_range_total("invalid"), None);
    }
}
