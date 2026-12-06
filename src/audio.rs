use std::f32::consts::TAU;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVE_FORMAT_PCM,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};

#[derive(Debug, Clone, Copy, Default)]
pub struct AudioLevels {
    /// Real-time normalized levels [bass/beat, mid, high] in 0.0..=1.0
    pub bands: [f32; 3],
}

pub fn spawn_audio_meter() -> Arc<Mutex<AudioLevels>> {
    let state = Arc::new(Mutex::new(AudioLevels::default()));
    let state_clone = Arc::clone(&state);

    thread::Builder::new()
        .name("wasapi-meter".to_string())
        .stack_size(256 * 1024)
        .spawn(move || {
            run_audio_loop(state_clone);
        })
        .expect("Failed to spawn WASAPI audio meter thread");

    state
}

fn run_audio_loop(state: Arc<Mutex<AudioLevels>>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    loop {
        if capture_session(&state).is_err() {
            if let Ok(mut guard) = state.lock() {
                guard.bands = [0.0; 3];
            }
        }
        // Reconnect cleanly if the default audio device changed or disconnected
        thread::sleep(Duration::from_millis(800));
    }
}

#[derive(Clone, Copy)]
enum SampleFormat {
    Float32,
    Int16,
}

fn detect_format(pwfx: *const WAVEFORMATEX) -> Option<(SampleFormat, usize, f32)> {
    unsafe {
        let wfx = &*pwfx;
        let channels = wfx.nChannels as usize;
        let sample_rate = wfx.nSamplesPerSec as f32;
        if channels == 0 || sample_rate <= 0.0 {
            return None;
        }

        let tag = wfx.wFormatTag as u32;
        if tag == WAVE_FORMAT_IEEE_FLOAT && wfx.wBitsPerSample == 32 {
            return Some((SampleFormat::Float32, channels, sample_rate));
        }
        if tag == WAVE_FORMAT_PCM && wfx.wBitsPerSample == 16 {
            return Some((SampleFormat::Int16, channels, sample_rate));
        }
        if tag == WAVE_FORMAT_EXTENSIBLE {
            let ext = &*(pwfx as *const WAVEFORMATEXTENSIBLE);
            let sub = ext.SubFormat;
            if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && wfx.wBitsPerSample == 32 {
                return Some((SampleFormat::Float32, channels, sample_rate));
            }
            if wfx.wBitsPerSample == 16 {
                return Some((SampleFormat::Int16, channels, sample_rate));
            }
        }
        None
    }
}

fn capture_session(state: &Arc<Mutex<AudioLevels>>) -> windows::core::Result<()> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let audio_client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;

        let pwfx = audio_client.GetMixFormat()?;
        let format_info = detect_format(pwfx);

        // 30ms buffer in 100-ns units
        let init_res = audio_client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            300_000,
            0,
            pwfx,
            None,
        );
        CoTaskMemFree(Some(pwfx as *const _));
        init_res?;

        let Some((sample_fmt, channels, sample_rate)) = format_info else {
            return Ok(());
        };

        let capture_client: IAudioCaptureClient = audio_client.GetService()?;
        audio_client.Start()?;

        // 1-pole RC low-pass filter coefficients for 3-band crossover:
        // Band 0 (Bass / Beat): < 180 Hz
        // Band 1 (Mids / Vocals): 180 Hz .. 1800 Hz
        // Band 2 (Highs / Percussion): > 1800 Hz
        let dt = 1.0 / sample_rate;
        let alpha_low = (TAU * 180.0 * dt) / (1.0 + TAU * 180.0 * dt);
        let alpha_mid = (TAU * 1800.0 * dt) / (1.0 + TAU * 1800.0 * dt);

        let mut low_state = 0.0_f32;
        let mut mid_state = 0.0_f32;
        let mut smoothed = [0.0_f32; 3];
        let mut agc_peak = 0.18_f32;

        loop {
            thread::sleep(Duration::from_millis(16));

            let mut packet_frames = capture_client.GetNextPacketSize()?;
            let mut sum_sq = [0.0_f32; 3];
            let mut total_frames: u32 = 0;

            while packet_frames > 0 {
                let mut data_ptr = std::ptr::null_mut();
                let mut num_frames = 0u32;
                let mut flags = 0u32;

                capture_client.GetBuffer(
                    &mut data_ptr,
                    &mut num_frames,
                    &mut flags,
                    None,
                    None,
                )?;

                let is_silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;

                if !is_silent && !data_ptr.is_null() && num_frames > 0 {
                    let count = num_frames as usize;
                    match sample_fmt {
                        SampleFormat::Float32 => {
                            let samples =
                                std::slice::from_raw_parts(data_ptr as *const f32, count * channels);
                            for frame in samples.chunks_exact(channels) {
                                let mono =
                                    frame.iter().copied().sum::<f32>() / channels as f32;
                                low_state += alpha_low * (mono - low_state);
                                mid_state += alpha_mid * (mono - mid_state);
                                let low = low_state;
                                let mid = mid_state - low_state;
                                let high = mono - mid_state;

                                sum_sq[0] += low * low;
                                sum_sq[1] += mid * mid;
                                sum_sq[2] += high * high;
                            }
                        }
                        SampleFormat::Int16 => {
                            let samples =
                                std::slice::from_raw_parts(data_ptr as *const i16, count * channels);
                            for frame in samples.chunks_exact(channels) {
                                let mono = frame.iter().map(|&s| s as f32 / 32768.0).sum::<f32>()
                                    / channels as f32;
                                low_state += alpha_low * (mono - low_state);
                                mid_state += alpha_mid * (mono - mid_state);
                                let low = low_state;
                                let mid = mid_state - low_state;
                                let high = mono - mid_state;

                                sum_sq[0] += low * low;
                                sum_sq[1] += mid * mid;
                                sum_sq[2] += high * high;
                            }
                        }
                    }
                    total_frames += num_frames;
                }

                capture_client.ReleaseBuffer(num_frames)?;
                packet_frames = capture_client.GetNextPacketSize()?;
            }

            let target = if total_frames > 0 {
                let n = total_frames as f32;
                let rms = [
                    (sum_sq[0] / n).sqrt() * 2.6,
                    (sum_sq[1] / n).sqrt() * 3.8,
                    (sum_sq[2] / n).sqrt() * 5.2,
                ];
                let peak = rms[0].max(rms[1]).max(rms[2]);
                if peak > 0.004 {
                    agc_peak = (agc_peak * 0.990).max(peak).max(0.14);
                    [
                        (rms[0] / agc_peak).clamp(0.0, 1.0).powf(0.75),
                        (rms[1] / agc_peak).clamp(0.0, 1.0).powf(0.75),
                        (rms[2] / agc_peak).clamp(0.0, 1.0).powf(0.75),
                    ]
                } else {
                    [0.0; 3]
                }
            } else {
                [0.0; 3]
            };

            // Fast attack for punchy beat response, smooth decay
            for i in 0..3 {
                let rate = if target[i] > smoothed[i] { 0.62 } else { 0.22 };
                smoothed[i] += (target[i] - smoothed[i]) * rate;
                if smoothed[i] < 0.01 {
                    smoothed[i] = 0.0;
                }
            }

            if let Ok(mut guard) = state.lock() {
                guard.bands = smoothed;
            }
        }
    }
}
