//! Ogg/Opus to the 16 kHz mono WAV whisper reads, in-process: a Telegram voice note is Ogg/Opus, and decoding it here
//! means voice works on a host with no ffmpeg (the only thing ffmpeg was ever needed for in that path). Opus decodes
//! straight to 16 kHz, so nothing is resampled. Measured on a real 7.3 s voice note: the same length as ffmpeg's
//! output to the sample, and whisper wrote the same transcript, word for word, from both.
use opus_pure::{OggOpusReader, Trim, MAX_PACKET_SAMPLES};

const RATE: i32 = 16_000;

/// An Ogg stream whose first packet is an `OpusHead`, by its first page: what [`to_wav`] can read.
pub fn is_ogg_opus(b: &[u8]) -> bool {
    // The first page's header is 27 bytes plus one byte per lacing value; `OpusHead` opens its first packet.
    if b.len() < 36 || &b[0..4] != b"OggS" {
        return false;
    }
    let body = 27 + b[26] as usize;
    b.len() >= body + 8 && &b[body..body + 8] == b"OpusHead"
}

/// Decodes at most `limit_sec` seconds of `audio` (Ogg/Opus) to a 16 kHz mono 16-bit PCM WAV.
pub fn to_wav(audio: &[u8], limit_sec: u64) -> Result<Vec<u8>, String> {
    let mut reader = OggOpusReader::new(std::io::Cursor::new(audio)).map_err(|e| e.to_string())?;
    let channels = (reader.head().channel_count as usize).max(1);
    let mut decoder = reader.head().decoder(RATE).map_err(|e| e.to_string())?;
    let mut trim = Trim::new(reader.head(), RATE, channels).map_err(|e| e.to_string())?;
    let mut block = vec![0.0f32; MAX_PACKET_SAMPLES * channels];
    let limit = limit_sec as usize * RATE as usize;
    let mut mono: Vec<i16> = Vec::new();
    for packet in reader.packets() {
        let packet = packet.map_err(|e| e.to_string())?;
        let n = decoder.decode(&packet.data, MAX_PACKET_SAMPLES, &mut block).map_err(|e| e.to_string())?;
        for frame in trim.keep(&packet, &block[..n * channels]).chunks(channels) {
            let sample = frame.iter().sum::<f32>() / channels as f32;
            mono.push((sample.clamp(-1.0, 1.0) * 32767.0).round() as i16);
        }
        if mono.len() >= limit {
            mono.truncate(limit);
            break;
        }
    }
    if mono.is_empty() {
        return Err("no audio in this voice note".into());
    }
    Ok(wav(&mono))
}

fn wav(samples: &[i16]) -> Vec<u8> {
    let data = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&(RATE as u32).to_le_bytes());
    out.extend_from_slice(&(RATE as u32 * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::{Application, OggOpusWriter, OpusEncoder, OpusHead, MAX_PACKET_BYTES};

    /// A voice-like Ogg/Opus note as Telegram sends one (48 kHz mono, 20 ms packets), made with the same crate.
    fn voice_note(seconds: f32) -> Vec<u8> {
        let rate = 48_000;
        let mut encoder = OpusEncoder::new(rate, 1, Application::Voip).unwrap();
        encoder.bitrate_bps = 24_000;
        let head = OpusHead::for_encoder(&encoder, rate as u32);
        let mut out = Vec::new();
        {
            let mut writer = OggOpusWriter::new(&mut out, head).unwrap();
            let samples: Vec<f32> = (0..(rate as f32 * seconds) as usize)
                .map(|i| 0.4 * (2.0 * std::f32::consts::PI * 220.0 * i as f32 / rate as f32).sin())
                .collect();
            let mut packet = vec![0u8; MAX_PACKET_BYTES];
            for block in samples.chunks_exact((rate / 50) as usize) {
                let n = encoder.encode(block, (rate / 50) as usize, &mut packet).unwrap();
                writer.write_packet(&packet[..n]).unwrap();
            }
            writer.finish().unwrap();
        }
        out
    }

    #[test]
    fn a_voice_note_decodes_to_16k_mono_wav_of_its_length() {
        let note = voice_note(2.0);
        assert!(is_ogg_opus(&note));
        let wav = to_wav(&note, 600).unwrap();
        assert!(crate::assistant::telegram::voice_live::is_wav(&wav));
        let seconds = crate::assistant::telegram::voice_live::wav_duration_sec(&wav).unwrap();
        assert!((seconds - 2.0).abs() < 0.05, "{seconds}");
        // Not silence: the tone survived the round trip.
        let peak = wav[44..].chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs()).max().unwrap();
        assert!(peak > 5_000, "{peak}");
    }

    #[test]
    fn the_decode_limit_cuts_a_long_note_and_other_formats_are_not_taken() {
        let wav = to_wav(&voice_note(3.0), 1).unwrap();
        let seconds = crate::assistant::telegram::voice_live::wav_duration_sec(&wav).unwrap();
        assert!((seconds - 1.0).abs() < 0.01, "{seconds}");
        assert!(!is_ogg_opus(b"RIFF....WAVEfmt "));
        assert!(!is_ogg_opus(b"OggS"));
        // An Ogg Vorbis stream is Ogg but not Opus.
        let mut vorbis = vec![0u8; 64];
        vorbis[..4].copy_from_slice(b"OggS");
        vorbis[26] = 1;
        vorbis[28..35].copy_from_slice(b"\x01vorbis");
        assert!(!is_ogg_opus(&vorbis));
    }
}
