//! Microphone capture (cpal, across macOS / Windows / Linux).
//!
//! cpal's `Stream` isn't `Send` on macOS, so the stream is created and held on a dedicated thread; the main thread only
//! sends "stop" over a channel and gets the recording back. The level is updated live during recording for the UI's volume meter.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use anyhow::{anyhow, Context};
use vg_core::i18n::t;
use vg_core::tr;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::clip::{rms, AudioClip};

pub struct Recorder {
    stop_tx: mpsc::Sender<()>,
    handle: Option<JoinHandle<anyhow::Result<AudioClip>>>,
    level: Arc<AtomicU32>,
    /// All samples recorded so far (at the device's native sample rate); live captions read it while recording
    samples: Arc<Mutex<Vec<f32>>>,
    sample_rate: u32,
}

impl Recorder {
    /// Start recording. Empty `device_name` uses the system default input device.
    pub fn start(device_name: &str) -> anyhow::Result<Recorder> {
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (ready_tx, ready_rx) = mpsc::channel::<anyhow::Result<u32>>();
        let level = Arc::new(AtomicU32::new(0));
        let level_in_thread = level.clone();
        let samples = Arc::new(Mutex::new(Vec::<f32>::new()));
        let samples_in_thread = samples.clone();
        let device_name = device_name.to_string();

        let handle = std::thread::Builder::new()
            .name("vg-recorder".into())
            .spawn(move || -> anyhow::Result<AudioClip> {
                let samples = samples_in_thread;
                let setup = build_stream(&device_name, samples.clone(), level_in_thread);
                let (stream, rate) = match setup {
                    Ok(v) => {
                        let _ = ready_tx.send(Ok(v.1));
                        v
                    }
                    Err(e) => {
                        let msg = format!("{e:#}");
                        let _ = ready_tx.send(Err(e));
                        return Err(anyhow!(msg));
                    }
                };
                // Block until the stop signal arrives (or the channel disconnects because the Recorder was dropped)
                let _ = stop_rx.recv();
                drop(stream);
                let samples = std::mem::take(&mut *samples.lock().unwrap());
                Ok(AudioClip { samples, sample_rate: rate })
            })?;

        let sample_rate = ready_rx
            .recv()
            .map_err(|_| anyhow!(t("录音线程意外退出", "Recorder thread exited unexpectedly")))??;
        Ok(Recorder { stop_tx, handle: Some(handle), level, samples, sample_rate })
    }

    /// Current input level (RMS, roughly 0..1), for the UI
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    /// While recording is still in progress, copy the samples so far. Live captions use this to repeatedly transcribe "how far we've got".
    pub fn snapshot(&self) -> AudioClip {
        let samples = self.samples.lock().unwrap().clone();
        AudioClip { samples, sample_rate: self.sample_rate }
    }

    /// A sample handle that can be cheaply shared with other threads during recording (reads the same data as [`Recorder::snapshot`])
    pub fn live(&self) -> LiveAudio {
        LiveAudio { samples: self.samples.clone(), sample_rate: self.sample_rate }
    }

    /// Stop and retrieve the whole recording
    pub fn stop(mut self) -> anyhow::Result<AudioClip> {
        let _ = self.stop_tx.send(());
        self.handle
            .take()
            .expect("stop called once")
            .join()
            .map_err(|_| anyhow!(t("录音线程崩溃了", "Recorder thread crashed")))?
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(());
    }
}

/// A view of the samples readable across threads while recording (used by the live caption thread; doesn't hold the cpal stream)
#[derive(Clone)]
pub struct LiveAudio {
    samples: Arc<Mutex<Vec<f32>>>,
    sample_rate: u32,
}

impl LiveAudio {
    /// Number of samples recorded so far
    pub fn len(&self) -> usize {
        self.samples.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// The last `max_secs` seconds of recording (all of it if shorter)
    pub fn tail(&self, max_secs: f32) -> AudioClip {
        let guard = self.samples.lock().unwrap();
        let keep = ((max_secs.max(0.0)) * self.sample_rate as f32) as usize;
        let start = guard.len().saturating_sub(keep);
        AudioClip { samples: guard[start..].to_vec(), sample_rate: self.sample_rate }
    }
}

/// List input device names (for the settings page dropdown)
pub fn input_devices() -> Vec<String> {
    cpal::default_host()
        .input_devices()
        .map(|it| it.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}

fn build_stream(
    device_name: &str,
    samples: Arc<Mutex<Vec<f32>>>,
    level: Arc<AtomicU32>,
) -> anyhow::Result<(cpal::Stream, u32)> {
    let host = cpal::default_host();
    let device = if device_name.is_empty() {
        host.default_input_device()
    } else {
        host.input_devices()?
            .find(|d| d.name().map(|n| n == device_name).unwrap_or(false))
    }
    .context(t(
        "找不到麦克风:请检查「设置 › 语音」里选的输入设备,并在「系统设置 › 隐私与安全性 › 麦克风」里允许 CompassOne",
        "No microphone found. Check the input device in Settings › Voice, and allow CompassOne in \
         System Settings › Privacy & Security › Microphone",
    ))?;

    let supported = device
        .default_input_config()
        .context(t("麦克风没有可用的输入格式", "The microphone has no usable input format"))?;
    let rate = supported.sample_rate().0;
    let channels = supported.channels() as usize;
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();

    // Downmix multiple channels to mono by averaging, updating the level along the way
    let push = move |mono: &[f32]| {
        level.store(rms(mono).to_bits(), Ordering::Relaxed);
        samples.lock().unwrap().extend_from_slice(mono);
    };
    let err_fn = |e| log::warn!("audio stream error: {e}");

    let stream = match format {
        cpal::SampleFormat::F32 => device.build_input_stream(
            &config,
            move |data: &[f32], _| push(&downmix(data, channels, |s| s)),
            err_fn,
            None,
        )?,
        cpal::SampleFormat::I16 => device.build_input_stream(
            &config,
            move |data: &[i16], _| push(&downmix(data, channels, |s| s as f32 / i16::MAX as f32)),
            err_fn,
            None,
        )?,
        cpal::SampleFormat::U16 => device.build_input_stream(
            &config,
            move |data: &[u16], _| {
                push(&downmix(data, channels, |s| (s as f32 - 32768.0) / 32768.0))
            },
            err_fn,
            None,
        )?,
        other => return Err(anyhow!(tr!("不支持的麦克风采样格式:{other:?}", "Unsupported microphone sample format: {other:?}"))),
    };
    stream.play().context(t(
        "麦克风启动失败:可能没有权限,请到「系统设置 › 隐私与安全性 › 麦克风」里允许 CompassOne",
        "Couldn't start the microphone. CompassOne may not have permission: \
         allow it in System Settings › Privacy & Security › Microphone",
    ))?;
    Ok((stream, rate))
}

fn downmix<T: Copy>(data: &[T], channels: usize, to_f32: impl Fn(T) -> f32) -> Vec<f32> {
    if channels <= 1 {
        return data.iter().map(|s| to_f32(*s)).collect();
    }
    data.chunks(channels)
        .map(|frame| frame.iter().map(|s| to_f32(*s)).sum::<f32>() / frame.len() as f32)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downmixes_stereo() {
        let out = downmix(&[1.0f32, 0.0, 0.5, 0.5], 2, |s| s);
        assert_eq!(out, vec![0.5, 0.5]);
    }
}
