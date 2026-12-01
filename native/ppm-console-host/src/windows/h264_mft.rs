//! H.264 with the encoder Windows already has (Media Foundation): the GPU's own MFT (NVENC, Quick
//! Sync, AMF) when there is one, otherwise Microsoft's software MFT. Nothing is run from `PATH`
//! and nothing decodes network data: only pictures the service captured go in.
//!
//! Settings for remote control: low-latency mode, no B-frames, a keyframe every half second, one
//! constant bitrate the session can change while running. Every output sample is one complete
//! access unit (all slices of one picture), which is what the viewer's decoder needs.

use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};
use crate::picture_encoder::{H264Backend, OpenH264};
use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};
use windows::Win32::Foundation::VARIANT_BOOL;
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4};

pub use crate::picture_encoder::EncodedFrame;


pub struct H264Encoder {
    activate: IMFActivate,
    mft: IMFTransform,
    codec: Option<ICodecAPI>,
    /// Hardware MFTs work asynchronously and say when they want input or have output.
    events: Option<IMFMediaEventGenerator>,
    needs_input: u32,
    provides_samples: bool,
    output_size: u32,
    pub hardware: bool,
    pub name: String,
    fps: u32,
    frame: u64,
}

fn mf(e: windows::core::Error, what: &str) -> String {
    format!("{what}: {e}")
}

/// A value for an ICodecAPI property: a VT_UI4 for numbers, a VT_BOOL for switches. Neither owns
/// memory, so the VARIANT needs no clearing.
enum CodecValue {
    U32(u32),
    Bool(bool),
}

fn set_codec_value(codec: &ICodecAPI, api: &GUID, value: CodecValue) {
    let (vt, inner) = match value {
        CodecValue::U32(v) => (VT_UI4, VARIANT_0_0_0 { ulVal: v }),
        CodecValue::Bool(b) => (VT_BOOL, VARIANT_0_0_0 { boolVal: VARIANT_BOOL(if b { -1 } else { 0 }) }),
    };
    let variant = VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 { vt, wReserved1: 0, wReserved2: 0, wReserved3: 0, Anonymous: inner }),
        },
    };
    // A setting an encoder does not support is not an error worth failing over: the defaults
    // still produce a valid stream, only a less tuned one.
    unsafe {
        let _ = codec.SetValue(api, &variant);
    }
}

fn candidates(hardware: bool) -> Vec<IMFActivate> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
    let kind = if hardware { MFT_ENUM_FLAG_HARDWARE.0 } else { MFT_ENUM_FLAG_SYNCMFT.0 };
    let flags = MFT_ENUM_FLAG(kind | MFT_ENUM_FLAG_SORTANDFILTER.0);
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    unsafe {
        if MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &mut list, &mut count).is_err() || list.is_null() {
            return Vec::new();
        }
        let found = (0..count as usize).filter_map(|i| (*list.add(i)).take()).collect();
        CoTaskMemFree(Some(list as *const _));
        found
    }
}

fn friendly_name(a: &IMFActivate) -> String {
    unsafe {
        let mut s = PWSTR::null();
        let mut len = 0u32;
        if a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut s, &mut len).is_err() || s.is_null() {
            return "unnamed encoder".into();
        }
        let name = s.to_string().unwrap_or_default();
        CoTaskMemFree(Some(s.0 as *const _));
        name
    }
}

fn video_type(subtype: &GUID, width: u32, height: u32, fps: u32) -> Result<IMFMediaType, String> {
    unsafe {
        let t = MFCreateMediaType().map_err(|e| mf(e, "media type"))?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| mf(e, "major type"))?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype).map_err(|e| mf(e, "subtype"))?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, ((width as u64) << 32) | height as u64).map_err(|e| mf(e, "frame size"))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1).map_err(|e| mf(e, "frame rate"))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1).map_err(|e| mf(e, "aspect"))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(|e| mf(e, "interlace"))?;
        Ok(t)
    }
}

impl H264Encoder {
    /// The first encoder that accepts the settings: hardware ones first unless `software_only`.
    pub fn open(width: u32, height: u32, fps: u32, kbps: u32, software_only: bool) -> Result<Self, String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).map_err(|e| mf(e, "MFStartup"))?;
        }
        let mut errors = Vec::new();
        let tiers: &[bool] = if software_only { &[false] } else { &[true, false] };
        for &hardware in tiers {
            for activate in candidates(hardware) {
                let name = friendly_name(&activate);
                match Self::configure(activate, &name, hardware, width, height, fps, kbps) {
                    Ok(e) => return Ok(e),
                    Err(e) => errors.push(format!("{name}: {e}")),
                }
            }
        }
        unsafe {
            let _ = MFShutdown();
        }
        Err(if errors.is_empty() { "no H.264 encoder MFT on this machine".into() } else { errors.join("; ") })
    }

    fn configure(activate: IMFActivate, name: &str, hardware: bool, width: u32, height: u32, fps: u32, kbps: u32) -> Result<Self, String> {
        unsafe {
            let mft: IMFTransform = activate.ActivateObject().map_err(|e| mf(e, "activate"))?;
            let mut events = None;
            if hardware {
                let attrs = mft.GetAttributes().map_err(|e| mf(e, "attributes"))?;
                attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1).map_err(|e| mf(e, "async unlock"))?;
                events = Some(mft.cast::<IMFMediaEventGenerator>().map_err(|e| mf(e, "event generator"))?);
            }
            let codec = mft.cast::<ICodecAPI>().ok();
            if let Some(c) = &codec {
                set_codec_value(c, &CODECAPI_AVLowLatencyMode, CodecValue::Bool(true));
                set_codec_value(c, &CODECAPI_AVEncCommonRateControlMode, CodecValue::U32(eAVEncCommonRateControlMode_CBR.0 as u32));
                set_codec_value(c, &CODECAPI_AVEncCommonMeanBitRate, CodecValue::U32(kbps * 1000));
                set_codec_value(c, &CODECAPI_AVEncMPVDefaultBPictureCount, CodecValue::U32(0));
                set_codec_value(c, &CODECAPI_AVEncMPVGOPSize, CodecValue::U32((fps / 2).max(1)));
            }
            let out = video_type(&MFVideoFormat_H264, width, height, fps)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, kbps * 1000).map_err(|e| mf(e, "bitrate"))?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32).map_err(|e| mf(e, "profile"))?;
            mft.SetOutputType(0, &out, 0).map_err(|e| mf(e, "output type"))?;
            let inp = video_type(&MFVideoFormat_NV12, width, height, fps)?;
            mft.SetInputType(0, &inp, 0).map_err(|e| mf(e, "input type"))?;
            let info = mft.GetOutputStreamInfo(0).map_err(|e| mf(e, "output info"))?;
            let provides = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(|e| mf(e, "begin streaming"))?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(|e| mf(e, "start of stream"))?;
            Ok(Self { activate, mft, codec, events, needs_input: 0, provides_samples: provides, output_size: info.cbSize.max(1 << 20), hardware, name: name.into(), fps, frame: 0 })
        }
    }

    /// A new bitrate, applied from the next frame without restarting the encoder.
    pub fn set_bitrate(&mut self, kbps: u32) {
        if let Some(c) = &self.codec {
            set_codec_value(c, &CODECAPI_AVEncCommonMeanBitRate, CodecValue::U32(kbps * 1000));
        }
    }

    fn sample_from(&self, data: &[u8]) -> Result<IMFSample, String> {
        unsafe {
            let buffer = MFCreateMemoryBuffer(data.len() as u32).map_err(|e| mf(e, "buffer"))?;
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None).map_err(|e| mf(e, "lock"))?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
            buffer.Unlock().map_err(|e| mf(e, "unlock"))?;
            buffer.SetCurrentLength(data.len() as u32).map_err(|e| mf(e, "length"))?;
            let sample = MFCreateSample().map_err(|e| mf(e, "sample"))?;
            sample.AddBuffer(&buffer).map_err(|e| mf(e, "add buffer"))?;
            let duration = 10_000_000 / self.fps.max(1) as i64;
            sample.SetSampleTime(self.frame as i64 * duration).map_err(|e| mf(e, "time"))?;
            sample.SetSampleDuration(duration).map_err(|e| mf(e, "duration"))?;
            Ok(sample)
        }
    }

    /// One output sample, `None` when the encoder needs more input.
    fn pull(&mut self) -> Result<Option<EncodedFrame>, String> {
        unsafe {
            let own = if self.provides_samples {
                None
            } else {
                let s = MFCreateSample().map_err(|e| mf(e, "out sample"))?;
                s.AddBuffer(&MFCreateMemoryBuffer(self.output_size).map_err(|e| mf(e, "out buffer"))?).map_err(|e| mf(e, "out add"))?;
                Some(s)
            };
            let mut buf = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(own), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
            let mut status = 0u32;
            let result = self.mft.ProcessOutput(0, &mut buf, &mut status);
            let sample = ManuallyDrop::take(&mut buf[0].pSample);
            drop(ManuallyDrop::take(&mut buf[0].pEvents));
            match result {
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(None),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let t = self.mft.GetOutputAvailableType(0, 0).map_err(|e| mf(e, "renegotiate"))?;
                    self.mft.SetOutputType(0, &t, 0).map_err(|e| mf(e, "renegotiate set"))?;
                    self.pull()
                }
                Err(e) => Err(mf(e, "ProcessOutput")),
                Ok(()) => {
                    let sample = sample.ok_or("encoder returned no sample")?;
                    let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) == 1;
                    let b = sample.ConvertToContiguousBuffer().map_err(|e| mf(e, "contiguous"))?;
                    let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
                    b.Lock(&mut ptr, None, Some(&mut len)).map_err(|e| mf(e, "out lock"))?;
                    let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
                    let _ = b.Unlock();
                    Ok(Some(EncodedFrame { data, key }))
                }
            }
        }
    }

    /// Async MFTs: handle every event that is waiting, collecting output; true once an input slot is free.
    fn pump_events(&mut self, out: &mut Vec<EncodedFrame>) -> Result<(), String> {
        let Some(ev) = self.events.clone() else { return Ok(()) };
        unsafe {
            loop {
                let event = match ev.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Ok(e) => e,
                    Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                    Err(e) => return Err(mf(e, "GetEvent")),
                };
                let kind = event.GetType().map_err(|e| mf(e, "event type"))?;
                if kind == METransformNeedInput.0 as u32 {
                    self.needs_input += 1;
                } else if kind == METransformHaveOutput.0 as u32 {
                    if let Some(f) = self.pull()? {
                        out.push(f);
                    }
                }
            }
        }
    }

    /// Encode one NV12 picture. Returns what the encoder produced for it (normally one access unit).
    pub fn encode(&mut self, nv12: &[u8], force_key: bool) -> Result<Vec<EncodedFrame>, String> {
        join_mta();
        if force_key {
            if let Some(c) = &self.codec {
                set_codec_value(c, &CODECAPI_AVEncVideoForceKeyFrame, CodecValue::U32(1));
            }
        }
        let sample = self.sample_from(nv12)?;
        self.frame += 1;
        let mut out = Vec::new();
        if self.events.is_some() {
            let until = Instant::now() + Duration::from_millis(500);
            while self.needs_input == 0 {
                self.pump_events(&mut out)?;
                if self.needs_input == 0 {
                    if Instant::now() > until {
                        return Err("hardware encoder asked for no input within 500 ms".into());
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            unsafe { self.mft.ProcessInput(0, &sample, 0) }.map_err(|e| mf(e, "ProcessInput"))?;
            self.needs_input -= 1;
            // Low-latency encoders answer within a frame; wait that long for this picture's output.
            let until = Instant::now() + Duration::from_millis(1000 / self.fps.max(1) as u64 + 20);
            while out.is_empty() && Instant::now() < until {
                self.pump_events(&mut out)?;
                std::thread::sleep(Duration::from_millis(1));
            }
        } else {
            unsafe { self.mft.ProcessInput(0, &sample, 0) }.map_err(|e| mf(e, "ProcessInput"))?;
            while let Some(f) = self.pull()? {
                out.push(f);
            }
        }
        Ok(out)
    }
}

/// The encoder's objects live in the multithreaded apartment, so any thread of that apartment may
/// call them; a thread that has not joined it yet joins once here.
fn join_mta() {
    thread_local!(static JOINED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    JOINED.with(|j| {
        if !j.get() {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            j.set(true);
        }
    });
}

// SAFETY: created in the multithreaded apartment (`open` joins it) and only ever used by one thread
// at a time (`&mut self`); every thread that calls it joins the same apartment first.
unsafe impl Send for H264Encoder {}

impl H264Backend for H264Encoder {
    fn encode(&mut self, nv12: &[u8], force_key: bool) -> Result<Vec<EncodedFrame>, String> {
        H264Encoder::encode(self, nv12, force_key)
    }
    fn set_bitrate(&mut self, kbps: u32) {
        H264Encoder::set_bitrate(self, kbps)
    }
    fn name(&self) -> String {
        self.name.clone()
    }
}

/// The machine's preferred encoder (hardware first), for [`crate::picture_encoder::PictureEncoder`].
pub fn opener() -> OpenH264 {
    Box::new(|w, h, fps, kbps| H264Encoder::open(w, h, fps, kbps, false).map(|e| Box::new(e) as Box<dyn H264Backend>))
}

impl Drop for H264Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.activate.ShutdownObject();
            let _ = MFShutdown();
        }
    }
}
