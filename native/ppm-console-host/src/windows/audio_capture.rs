//! The machine's sound, as its speakers play it: WASAPI loopback of the default output device
//! (security design D14: only what goes out of the speakers, never a microphone, nothing played
//! into the machine). A thread of its own captures, folds the device's mix format down to stereo
//! 48 kHz, encodes 20 ms Opus packets and hands each one to `packet`.
//!
//! Loopback hands out nothing while nothing plays, so no packets go out then. If the device goes
//! away (headphones unplugged, another default chosen) the capture opens the new default.

use crate::audio_frames::{from_i16, from_i32, Framer};
use crate::opus_encoder::OpusEncoder;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};

/// Stereo Opus at 64 kbit/s: clear for anything a desktop plays, about 8 KB a second.
const BITRATE: i32 = 64_000;
/// How long the device buffers for us between reads, in 100 ns units (100 ms).
const BUFFER_HNS: i64 = 1_000_000;
const POLL: Duration = Duration::from_millis(10);
const RETRY: Duration = Duration::from_secs(1);

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

pub type PacketSink = Box<dyn Fn(Vec<u8>) + Send>;
pub type LogSink = Box<dyn Fn(&str) + Send>;

/// Running until dropped.
pub struct AudioCapture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl AudioCapture {
    pub fn start(packet: PacketSink, log: LogSink) -> AudioCapture {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let thread = std::thread::spawn(move || run(&s, &packet, &log));
        AudioCapture { stop, thread: Some(thread) }
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(stop: &AtomicBool, packet: &PacketSink, log: &LogSink) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut last_error = String::new();
    while !stop.load(Ordering::SeqCst) {
        match unsafe { capture_device(stop, packet, log) } {
            Ok(()) => break,
            Err(e) => {
                // Said once, not every second while the machine has no output device.
                if e != last_error {
                    log(&format!("sound capture: {e}; trying again"));
                    last_error = e;
                }
                std::thread::sleep(RETRY);
            }
        }
    }
    unsafe { CoUninitialize() };
}

/// What one sample of the device's mix format is.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Sample {
    F32,
    I16,
    I32,
    /// 24-bit integers packed in three bytes.
    I24,
}

unsafe fn sample_kind(fmt: *const WAVEFORMATEX) -> Result<Sample, String> {
    let f = std::ptr::read_unaligned(fmt);
    let (tag, bits) = (f.wFormatTag, f.wBitsPerSample);
    let float = match tag {
        WAVE_FORMAT_IEEE_FLOAT => true,
        WAVE_FORMAT_PCM => false,
        WAVE_FORMAT_EXTENSIBLE => {
            let ext = std::ptr::read_unaligned(fmt as *const WAVEFORMATEXTENSIBLE);
            // The sub-format GUIDs share their tail; the first field is the old format tag.
            match ext.SubFormat.data1 as u16 {
                WAVE_FORMAT_IEEE_FLOAT => true,
                WAVE_FORMAT_PCM => false,
                other => return Err(format!("unsupported sub-format {other}")),
            }
        }
        other => return Err(format!("unsupported format tag {other:#x}")),
    };
    match (float, bits) {
        (true, 32) => Ok(Sample::F32),
        (false, 16) => Ok(Sample::I16),
        (false, 32) => Ok(Sample::I32),
        (false, 24) => Ok(Sample::I24),
        _ => Err(format!("unsupported sample size: {bits} bits, float {float}")),
    }
}

/// The samples of `frames` frames at `data`, as `f32`.
unsafe fn to_f32(data: *const u8, frames: usize, channels: usize, kind: Sample) -> Vec<f32> {
    let n = frames * channels;
    match kind {
        Sample::F32 => std::slice::from_raw_parts(data as *const f32, n).to_vec(),
        Sample::I16 => from_i16(std::slice::from_raw_parts(data as *const i16, n)),
        Sample::I32 => from_i32(std::slice::from_raw_parts(data as *const i32, n)),
        Sample::I24 => {
            let b = std::slice::from_raw_parts(data, n * 3);
            b.chunks_exact(3).map(|s| i32::from_le_bytes([0, s[0], s[1], s[2]]) as f32 / 2_147_483_648.0).collect()
        }
    }
}

/// Captures from the current default output device until stopped (`Ok`) or the device fails.
unsafe fn capture_device(stop: &AtomicBool, packet: &PacketSink, log: &LogSink) -> Result<(), String> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| format!("device list: {e}"))?;
    let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).map_err(|e| format!("no default output device: {e}"))?;
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(|e| format!("activating the output device: {e}"))?;
    let fmt = client.GetMixFormat().map_err(|e| format!("mix format: {e}"))?;
    let format = std::ptr::read_unaligned(fmt);
    let kind = sample_kind(fmt);
    let init = client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, BUFFER_HNS, 0, fmt, None);
    CoTaskMemFree(Some(fmt as *const _));
    let kind = kind?;
    init.map_err(|e| format!("starting loopback: {e}"))?;
    let (rate, channels) = (format.nSamplesPerSec, format.nChannels as usize);
    let mut framer = Framer::new(rate, channels)?;
    let mut encoder = OpusEncoder::new(2, BITRATE)?;
    let capture: IAudioCaptureClient = client.GetService().map_err(|e| format!("capture client: {e}"))?;
    client.Start().map_err(|e| format!("starting capture: {e}"))?;
    log(&format!("sound capture: {rate} Hz, {channels} channels, {kind:?}"));
    let result = (|| {
        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(POLL);
            loop {
                let next = capture.GetNextPacketSize().map_err(|e| format!("reading the device: {e}"))?;
                if next == 0 {
                    break;
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let (mut frames, mut flags) = (0u32, 0u32);
                capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None).map_err(|e| format!("reading the device: {e}"))?;
                let samples = if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null() {
                    vec![0.0; frames as usize * channels]
                } else {
                    to_f32(data, frames as usize, channels, kind)
                };
                capture.ReleaseBuffer(frames).map_err(|e| format!("reading the device: {e}"))?;
                for frame in framer.push(&samples) {
                    packet(encoder.encode(&frame)?);
                }
            }
        }
        Ok(())
    })();
    let _ = client.Stop();
    result
}
