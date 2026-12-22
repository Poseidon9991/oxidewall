use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::core::GUID;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_APP_AUDIO_FRAME: u32 = WM_APP + 7;
pub const NUM_SPECTRUM_BARS: usize = 24;
const FFT_SIZE: usize = 512;
const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x0000_0003_0000_0010_8000_00aa_0038_9b71);

#[derive(Debug, Clone, Copy)]
pub struct AudioSpectrum {
    pub bars: [f32; NUM_SPECTRUM_BARS],
    pub peaks: [f32; NUM_SPECTRUM_BARS],
    pub wave: [f32; NUM_SPECTRUM_BARS],
    pub energy: f32,
    pub active_audio: bool,
}

impl Default for AudioSpectrum {
    fn default() -> Self {
        Self {
            bars: [0.0; NUM_SPECTRUM_BARS],
            peaks: [0.0; NUM_SPECTRUM_BARS],
            wave: [0.0; NUM_SPECTRUM_BARS],
            energy: 0.0,
            active_audio: false,
        }
    }
}

pub struct AudioController {
    active: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    spectrum: Arc<Mutex<AudioSpectrum>>,
    join: Option<JoinHandle<()>>,
}

struct CaptureSession {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    channels: usize,
    sample_rate: u32,
    bits_per_sample: u16,
    is_float: bool,
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

#[repr(C, packed)]
struct WaveFormatExtensibleHead {
    format: WAVEFORMATEX,
    valid_bits_per_sample: u16,
    channel_mask: u32,
    sub_format: GUID,
}

unsafe fn open_loopback() -> Result<CaptureSession, ()> {
    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|_| ())?;
    let device = enumerator
        .GetDefaultAudioEndpoint(eRender, eConsole)
        .map_err(|_| ())?;
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(|_| ())?;
    let fmt_ptr = client.GetMixFormat().map_err(|_| ())?;
    if fmt_ptr.is_null() {
        return Err(());
    }

    let fmt = *fmt_ptr;
    let channels = fmt.nChannels.max(1) as usize;
    let sample_rate = fmt.nSamplesPerSec.max(8000);
    let bits_per_sample = fmt.wBitsPerSample;
    let is_float = if fmt.wFormatTag == WAVE_FORMAT_IEEE_FLOAT_TAG {
        true
    } else if fmt.wFormatTag == WAVE_FORMAT_EXTENSIBLE_TAG && fmt.cbSize >= 22 {
        let ext = &*(fmt_ptr as *const WaveFormatExtensibleHead);
        let sub_format = std::ptr::addr_of!((*ext).sub_format).read_unaligned();
        sub_format == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
    } else {
        false
    };

    let init_res = client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_LOOPBACK,
        1_000_000, // 100 ms buffer (100ns units)
        0,
        fmt_ptr,
        None,
    );
    CoTaskMemFree(Some(fmt_ptr as *const _));
    init_res.map_err(|_| ())?;

    let capture: IAudioCaptureClient = client.GetService().map_err(|_| ())?;
    client.Start().map_err(|_| ())?;

    Ok(CaptureSession {
        client,
        capture,
        channels,
        sample_rate,
        bits_per_sample,
        is_float,
    })
}

fn push_mono_sample(ring: &mut [f32; FFT_SIZE], write_pos: &mut usize, sample: f32) {
    ring[*write_pos] = sample.clamp(-1.0, 1.0);
    *write_pos = (*write_pos + 1) % FFT_SIZE;
}

unsafe fn drain_packets(
    session: &CaptureSession,
    ring: &mut [f32; FFT_SIZE],
    write_pos: &mut usize,
) -> Result<bool, ()> {
    let mut got_audio = false;
    loop {
        let packet_len = session.capture.GetNextPacketSize().map_err(|_| ())?;
        if packet_len == 0 {
            break;
        }
        let mut data_ptr: *mut u8 = std::ptr::null_mut();
        let mut frames = 0u32;
        let mut flags = 0u32;
        session
            .capture
            .GetBuffer(&mut data_ptr, &mut frames, &mut flags, None, None)
            .map_err(|_| ())?;

        if frames > 0 {
            let silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null();
            if silent {
                for _ in 0..frames {
                    push_mono_sample(ring, write_pos, 0.0);
                }
            } else {
                got_audio = true;
                let ch = session.channels;
                if session.is_float && session.bits_per_sample == 32 {
                    let samples = std::slice::from_raw_parts(
                        data_ptr as *const f32,
                        frames as usize * ch,
                    );
                    for f in 0..frames as usize {
                        let mut sum = 0.0f32;
                        for c in 0..ch {
                            sum += samples[f * ch + c];
                        }
                        push_mono_sample(ring, write_pos, sum / ch as f32);
                    }
                } else if !session.is_float && session.bits_per_sample == 16 {
                    let samples = std::slice::from_raw_parts(
                        data_ptr as *const i16,
                        frames as usize * ch,
                    );
                    for f in 0..frames as usize {
                        let mut sum = 0.0f32;
                        for c in 0..ch {
                            sum += samples[f * ch + c] as f32 / 32768.0;
                        }
                        push_mono_sample(ring, write_pos, sum / ch as f32);
                    }
                } else {
                    let _ = WAVE_FORMAT_PCM;
                    for _ in 0..frames {
                        push_mono_sample(ring, write_pos, 0.0);
                    }
                }
            }
        }

        session.capture.ReleaseBuffer(frames).map_err(|_| ())?;
    }
    Ok(got_audio)
}

/// Pure-Rust 512-point Hann-windowed radix-2 Cooley-Tukey FFT mapped logarithmically
/// from ~50 Hz to ~14,000 Hz into `NUM_SPECTRUM_BARS` perceptual bands in `0.0..=1.0`.
pub fn compute_fft_bars(samples: &[f32; FFT_SIZE], sample_rate: u32) -> [f32; NUM_SPECTRUM_BARS] {
    let mut re = [0.0f32; FFT_SIZE];
    let mut im = [0.0f32; FFT_SIZE];
    let inv_n_minus_1 = 1.0 / (FFT_SIZE - 1) as f32;
    for i in 0..FFT_SIZE {
        let win = 0.5 * (1.0 - (std::f32::consts::TAU * i as f32 * inv_n_minus_1).cos());
        re[i] = samples[i] * win;
    }

    // Bit-reversal permutation
    let mut j = 0usize;
    for i in 1..FFT_SIZE {
        let mut bit = FFT_SIZE >> 1;
        while (j & bit) != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    // Iterative Cooley-Tukey butterflies
    let mut len = 2usize;
    while len <= FFT_SIZE {
        let half = len >> 1;
        let ang_step = -std::f32::consts::TAU / len as f32;
        for start in (0..FFT_SIZE).step_by(len) {
            for k in 0..half {
                let ang = ang_step * k as f32;
                let wr = ang.cos();
                let wi = ang.sin();
                let tr = wr * re[start + k + half] - wi * im[start + k + half];
                let ti = wr * im[start + k + half] + wi * re[start + k + half];
                re[start + k + half] = re[start + k] - tr;
                im[start + k + half] = im[start + k] - ti;
                re[start + k] += tr;
                im[start + k] += ti;
            }
        }
        len <<= 1;
    }

    let nyquist_bins = FFT_SIZE / 2;
    let bin_hz = sample_rate.max(8000) as f32 / FFT_SIZE as f32;
    let f_min = 50.0f32;
    let f_max = 14_000.0f32.min(sample_rate.max(8000) as f32 * 0.45);
    let log_ratio = (f_max / f_min).ln();

    let mut out = [0.0f32; NUM_SPECTRUM_BARS];
    for b in 0..NUM_SPECTRUM_BARS {
        let f0 = f_min * (log_ratio * (b as f32 / NUM_SPECTRUM_BARS as f32)).exp();
        let f1 = f_min * (log_ratio * ((b + 1) as f32 / NUM_SPECTRUM_BARS as f32)).exp();
        let i0 = ((f0 / bin_hz).floor() as usize).clamp(1, nyquist_bins - 1);
        let i1 = ((f1 / bin_hz).ceil() as usize).clamp(i0 + 1, nyquist_bins);

        let mut peak_mag = 0.0f32;
        for i in i0..i1 {
            let mag = (re[i] * re[i] + im[i] * im[i]).sqrt() / (FFT_SIZE as f32 * 0.25);
            if mag > peak_mag {
                peak_mag = mag;
            }
        }
        // Gentle high-frequency tilt so cymbals/vocals balance naturally with bass.
        let tilt = 1.0 + 0.55 * (b as f32 / (NUM_SPECTRUM_BARS - 1) as f32);
        let val = ((1.0 + peak_mag * 13.5 * tilt).ln() / 3.15).clamp(0.0, 1.0);
        out[b] = if val < 0.015 { 0.0 } else { val };
    }
    out
}

/// Computes a downsampled mono waveform in `-1.0..=1.0` and overall RMS energy in `0.0..=1.0`.
pub fn compute_waveform_and_energy(samples: &[f32; FFT_SIZE]) -> ([f32; NUM_SPECTRUM_BARS], f32) {
    let chunk = FFT_SIZE / NUM_SPECTRUM_BARS;
    let mut wave = [0.0f32; NUM_SPECTRUM_BARS];
    let mut sum_sq = 0.0f32;
    for &s in samples {
        sum_sq += s * s;
    }
    let rms = (sum_sq / FFT_SIZE as f32).sqrt();
    let energy = ((1.0 + rms * 9.0).ln() / 2.3).clamp(0.0, 1.0);

    for b in 0..NUM_SPECTRUM_BARS {
        let start = b * chunk;
        let end = if b + 1 == NUM_SPECTRUM_BARS {
            FFT_SIZE
        } else {
            start + chunk
        };
        let mut best = 0.0f32;
        for &s in &samples[start..end] {
            if s.abs() > best.abs() {
                best = s;
            }
        }
        wave[b] = (best * 1.8).clamp(-1.0, 1.0);
    }
    (wave, if energy < 0.012 { 0.0 } else { energy })
}

impl AudioController {
    pub fn new(control_hwnd: HWND) -> Self {
        let active = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let spectrum = Arc::new(Mutex::new(AudioSpectrum::default()));

        let active_w = Arc::clone(&active);
        let stop_w = Arc::clone(&stop);
        let spec_w = Arc::clone(&spectrum);
        let hwnd_raw = control_hwnd.0 as isize;

        let join = thread::spawn(move || unsafe {
            let com_hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let mut session: Option<CaptureSession> = None;
            let mut ring = [0.0f32; FFT_SIZE];
            let mut ordered = [0.0f32; FFT_SIZE];
            let mut write_pos = 0usize;
            let mut bars = [0.0f32; NUM_SPECTRUM_BARS];
            let mut peaks = [0.0f32; NUM_SPECTRUM_BARS];
            let mut wave = [0.0f32; NUM_SPECTRUM_BARS];
            let mut energy = 0.0f32;
            let mut agc_env = 0.55f32;
            let mut prev_non_zero = false;
            let mut retry_cooldown = 0u32;

            while !stop_w.load(Ordering::SeqCst) {
                if !active_w.load(Ordering::SeqCst) {
                    if session.is_some() {
                        session = None;
                        ring = [0.0; FFT_SIZE];
                        bars = [0.0; NUM_SPECTRUM_BARS];
                        peaks = [0.0; NUM_SPECTRUM_BARS];
                        wave = [0.0; NUM_SPECTRUM_BARS];
                        energy = 0.0;
                        agc_env = 0.55;
                        if prev_non_zero {
                            prev_non_zero = false;
                            if let Ok(mut g) = spec_w.lock() {
                                *g = AudioSpectrum::default();
                            }
                            let _ = PostMessageW(
                                HWND(hwnd_raw as *mut _),
                                WM_APP_AUDIO_FRAME,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    thread::sleep(Duration::from_millis(200));
                    continue;
                }

                if session.is_none() {
                    if retry_cooldown > 0 {
                        retry_cooldown -= 1;
                        thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    match open_loopback() {
                        Ok(s) => session = Some(s),
                        Err(_) => {
                            retry_cooldown = 20; // ~1s backoff
                            continue;
                        }
                    }
                }

                let mut sr = 48_000u32;
                let mut got_audio = false;
                let mut failed = false;
                if let Some(ref sess) = session {
                    sr = sess.sample_rate;
                    match drain_packets(sess, &mut ring, &mut write_pos) {
                        Ok(g) => got_audio = g,
                        Err(_) => failed = true,
                    }
                }
                if failed {
                    session = None;
                    retry_cooldown = 20;
                    continue;
                }

                if !got_audio {
                    // Gently bleed trailing samples so silence settles cleanly.
                    for _ in 0..32 {
                        push_mono_sample(&mut ring, &mut write_pos, 0.0);
                    }
                }

                for i in 0..FFT_SIZE {
                    ordered[i] = ring[(write_pos + i) % FFT_SIZE];
                }
                let raw = compute_fft_bars(&ordered, sr);
                let (raw_wave, raw_energy) = compute_waveform_and_energy(&ordered);

                let frame_max = raw.iter().copied().fold(0.0f32, f32::max);
                if frame_max > 0.06 {
                    // Slow adaptive gain keeps quiet YouTube/Spotify tracks expressive without pumping silence.
                    if frame_max > agc_env {
                        agc_env = agc_env * 0.85 + frame_max * 0.15;
                    } else {
                        agc_env = (agc_env * 0.992 + frame_max * 0.008).max(0.32);
                    }
                } else {
                    agc_env = agc_env * 0.98 + 0.55 * 0.02;
                }
                let gain = (0.88 / agc_env.max(0.32)).clamp(1.0, 2.35);

                // Weighted bass energy makes Orb pulse cleanly on kicks.
                let bass = (raw[0] * 0.4 + raw[1] * 0.3 + raw[2] * 0.2 + raw[3] * 0.1) * gain;
                let target_energy = (raw_energy * gain * 0.55 + bass * 0.45).clamp(0.0, 1.0);
                energy = if target_energy > energy {
                    energy + (target_energy - energy) * 0.58
                } else {
                    energy * 0.84
                };
                if energy < 0.005 {
                    energy = 0.0;
                }

                let mut any_bar = energy > 0.005;
                for i in 0..NUM_SPECTRUM_BARS {
                    let target = (raw[i] * gain).clamp(0.0, 1.0);
                    bars[i] = if target > bars[i] {
                        bars[i] + (target - bars[i]) * 0.62
                    } else {
                        bars[i] * 0.84
                    };
                    if bars[i] < 0.004 {
                        bars[i] = 0.0;
                    }
                    if bars[i] > peaks[i] {
                        peaks[i] = bars[i];
                    } else {
                        peaks[i] *= 0.965;
                        if peaks[i] < 0.004 {
                            peaks[i] = 0.0;
                        }
                    }
                    let wt = (raw_wave[i] * gain).clamp(-1.0, 1.0);
                    wave[i] = wave[i] * 0.42 + wt * 0.58;
                    if wave[i].abs() < 0.006 {
                        wave[i] = 0.0;
                    }
                    if bars[i] > 0.004 || peaks[i] > 0.004 {
                        any_bar = true;
                    }
                }

                // Zero repaints/sec while desktop is silent!
                if any_bar || prev_non_zero {
                    prev_non_zero = any_bar;
                    if let Ok(mut g) = spec_w.lock() {
                        *g = AudioSpectrum {
                            bars,
                            peaks,
                            wave,
                            energy,
                            active_audio: any_bar,
                        };
                    }
                    let _ = PostMessageW(
                        HWND(hwnd_raw as *mut _),
                        WM_APP_AUDIO_FRAME,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }

                thread::sleep(Duration::from_millis(22));
            }

            drop(session);
            if com_hr.is_ok() {
                CoUninitialize();
            }
        });

        Self {
            active,
            stop,
            spectrum,
            join: Some(join),
        }
    }

    pub fn set_active(&self, active: bool) {
        self.active.store(active, Ordering::SeqCst);
    }

    pub fn snapshot(&self) -> AudioSpectrum {
        self.spectrum
            .lock()
            .map(|g| *g)
            .unwrap_or_default()
    }
}

impl Drop for AudioController {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.active.store(false, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_silence_returns_zero_bars() {
        let silence = [0.0f32; FFT_SIZE];
        let bars = compute_fft_bars(&silence, 48_000);
        assert!(bars.iter().all(|&b| b == 0.0));
    }

    #[test]
    fn fft_detects_sine_wave_energy() {
        let sr = 48_000u32;
        let mut low = [0.0f32; FFT_SIZE];
        let mut high = [0.0f32; FFT_SIZE];
        for i in 0..FFT_SIZE {
            let t = i as f32 / sr as f32;
            low[i] = (std::f32::consts::TAU * 440.0 * t).sin() * 0.5;
            high[i] = (std::f32::consts::TAU * 4000.0 * t).sin() * 0.5;
        }
        let b_low = compute_fft_bars(&low, sr);
        let b_high = compute_fft_bars(&high, sr);

        let peak_low = b_low
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap()
            .0;
        let peak_high = b_high
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap()
            .0;
        assert!(b_low[peak_low] > 0.3, "expected clear low-freq peak");
        assert!(b_high[peak_high] > 0.3, "expected clear high-freq peak");
        assert!(
            peak_low < peak_high,
            "440 Hz peak ({peak_low}) should be below 4000 Hz peak ({peak_high})"
        );
    }

    #[test]
    fn waveform_and_energy_respond_to_signal() {
        let silence = [0.0f32; FFT_SIZE];
        let (sw, se) = compute_waveform_and_energy(&silence);
        assert_eq!(se, 0.0);
        assert!(sw.iter().all(|&v| v == 0.0));

        let mut sine = [0.0f32; FFT_SIZE];
        for i in 0..FFT_SIZE {
            let t = i as f32 / 48_000.0;
            sine[i] = (std::f32::consts::TAU * 220.0 * t).sin() * 0.4;
        }
        let (w, e) = compute_waveform_and_energy(&sine);
        assert!(e > 0.3);
        assert!(w.iter().any(|&v| v > 0.2));
        assert!(w.iter().any(|&v| v < -0.2));
    }
}
