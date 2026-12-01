//! FMOD FSB5 sound banks: header parsing and lossless stream rebuilding.
//!
//! - **Vorbis** streams are rewrapped into Ogg without re-encoding: FMOD
//!   strips the three Vorbis headers, so they are rebuilt (the setup header
//!   is looked up by the CRC32 FMOD stores) and the original audio packets are
//!   copied into Ogg pages unchanged.
//! - **PCM** streams are wrapped in a RIFF WAVE header.
//! - **IMA ADPCM** streams are decoded to 16-bit PCM WAV.
//!
//! The Vorbis setup-header table (`vorbis_setups.bin`) was extracted from the
//! `fsbex` crate (MIT OR Apache-2.0), whose table derives from the
//! python-fsb5 project.

use crate::error::{Error, Result};

/// Audio codec of a bank (the same for every stream in it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Pcm8,
    Pcm16,
    Pcm24,
    Pcm32,
    PcmFloat,
    ImaAdpcm,
    Vorbis,
    /// Any other FMOD codec (GC ADPCM, VAG, XMA, MPEG, Opus, ...).
    Other(u32),
}

impl Codec {
    fn from_id(id: u32) -> Self {
        match id {
            1 => Codec::Pcm8,
            2 => Codec::Pcm16,
            3 => Codec::Pcm24,
            4 => Codec::Pcm32,
            5 => Codec::PcmFloat,
            7 => Codec::ImaAdpcm,
            15 => Codec::Vorbis,
            other => Codec::Other(other),
        }
    }

    pub fn name(self) -> String {
        let name = match self {
            Codec::Pcm8 => "PCM8",
            Codec::Pcm16 => "PCM16",
            Codec::Pcm24 => "PCM24",
            Codec::Pcm32 => "PCM32",
            Codec::PcmFloat => "PCM float",
            Codec::ImaAdpcm => "IMA ADPCM",
            Codec::Vorbis => "Vorbis",
            Codec::Other(id) => {
                let known = match id {
                    6 => "GC ADPCM",
                    8 => "VAG",
                    9 => "HEVAG",
                    10 => "XMA",
                    11 => "MPEG",
                    12 => "CELT",
                    13 => "ATRAC9",
                    14 => "xWMA",
                    16 => "FADPCM",
                    17 => "Opus",
                    _ => return format!("unknown codec {id}"),
                };
                return known.to_owned();
            }
        };
        name.to_owned()
    }
}

/// One stream of a bank.
#[derive(Debug, Clone)]
pub struct StreamInfo<'a> {
    pub sample_rate: u32,
    pub channels: u8,
    pub num_samples: u32,
    pub vorbis_crc32: Option<u32>,
    pub data: &'a [u8],
}

/// A parsed FSB5 bank.
#[derive(Debug, Clone)]
pub struct Bank<'a> {
    pub codec: Codec,
    /// Header flags (bit 0: big-endian PCM16).
    pub flags: u32,
    pub streams: Vec<StreamInfo<'a>>,
}

/// Upper bound on the number of streams accepted from a header.
const MAX_STREAMS: u32 = 1 << 20;

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| Error::malformed("FSB5 offset overflow"))?;
        let bytes = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| Error::malformed("FSB5 header is truncated"))?;
        self.pos = end;
        Ok(bytes)
    }

    fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64> {
        let lo = u64::from(self.u32()?);
        let hi = u64::from(self.u32()?);
        Ok(lo | (hi << 32))
    }
}

fn to_usize(v: u32) -> Result<usize> {
    usize::try_from(v).map_err(|_| Error::malformed("FSB5 size does not fit in memory"))
}

impl<'a> Bank<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self> {
        let mut c = Cursor { data, pos: 0 };
        if c.take(4)? != b"FSB5" {
            return Err(Error::Unsupported(
                "audio resource is not an FSB5 bank".into(),
            ));
        }
        let version = c.u32()?;
        let num_streams = c.u32()?;
        let headers_size = to_usize(c.u32()?)?;
        let names_size = to_usize(c.u32()?)?;
        let data_size = to_usize(c.u32()?)?;
        let codec = Codec::from_id(c.u32()?);
        let (flags, base) = match version {
            0 => (0, 64usize),
            1 => {
                c.take(4)?;
                (c.u32()?, 60usize)
            }
            v => return Err(Error::Unsupported(format!("FSB5 version {v}"))),
        };
        if num_streams == 0 || num_streams > MAX_STREAMS {
            return Err(Error::malformed(format!("FSB5 stream count {num_streams}")));
        }
        c.pos = base;

        // (sample_rate, channels, num_samples, data_offset, crc)
        let mut raw = Vec::new();
        for _ in 0..num_streams {
            let mode = c.u64()?;
            let mut has_chunks = mode & 1 == 1;
            let mut sample_rate = match (mode >> 1) & 0xF {
                0 => 4000,
                1 => 8000,
                2 => 11000,
                3 => 11025,
                4 => 16000,
                5 => 22050,
                6 => 24000,
                7 => 32000,
                8 => 44100,
                9 => 48000,
                10 => 96000,
                // Unknown index: a sample-rate chunk usually follows.
                _ => 0,
            };
            let mut channels: u8 = match (mode >> 5) & 0x3 {
                0 => 1,
                1 => 2,
                2 => 6,
                _ => 8,
            };
            let offset = ((mode >> 7) & 0x07FF_FFFF) * 32;
            let num_samples = u32::try_from((mode >> 34) & 0x3FFF_FFFF).unwrap_or(0);
            let mut crc = None;
            while has_chunks {
                let chunk = c.u32()?;
                has_chunks = chunk & 1 == 1;
                let size = to_usize((chunk >> 1) & 0x00FF_FFFF)?;
                let kind = chunk >> 25;
                let body = c.take(size)?;
                let le32 = || {
                    body.get(..4)
                        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                };
                match kind {
                    1 => {
                        if let Some(&n) = body.first() {
                            channels = n;
                        }
                    }
                    2 => {
                        if let Some(rate) = le32() {
                            sample_rate = rate;
                        }
                    }
                    11 => crc = le32(),
                    14 => {
                        if let Some(layers) = le32() {
                            channels = u8::try_from(layers)
                                .ok()
                                .and_then(|l| l.checked_mul(channels))
                                .ok_or_else(|| Error::malformed("FSB5 Vorbis layer count"))?;
                        }
                    }
                    _ => {}
                }
            }
            raw.push((sample_rate, channels, num_samples, offset, crc));
        }

        let data_start = base
            .checked_add(headers_size)
            .and_then(|v| v.checked_add(names_size))
            .ok_or_else(|| Error::malformed("FSB5 header sizes overflow"))?;
        let data_end = data_start
            .checked_add(data_size)
            .ok_or_else(|| Error::malformed("FSB5 data size overflow"))?
            .min(data.len());
        let body = data
            .get(data_start..data_end)
            .ok_or_else(|| Error::malformed("FSB5 stream data is truncated"))?;

        let mut streams = Vec::with_capacity(raw.len());
        for (i, &(sample_rate, channels, num_samples, offset, crc)) in raw.iter().enumerate() {
            let start = usize::try_from(offset).unwrap_or(usize::MAX);
            let end = match raw.get(i + 1) {
                Some(next) => usize::try_from(next.3).unwrap_or(usize::MAX),
                None => body.len(),
            }
            .min(body.len());
            let stream_data = body.get(start..end).unwrap_or(&[]);
            streams.push(StreamInfo {
                sample_rate,
                channels,
                num_samples,
                vorbis_crc32: crc,
                data: stream_data,
            });
        }
        Ok(Bank {
            codec,
            flags,
            streams,
        })
    }
}

/// Validate the basic stream parameters shared by every codec.
fn check_stream(s: &StreamInfo) -> Result<()> {
    if s.sample_rate == 0 || s.channels == 0 {
        return Err(Error::malformed(format!(
            "FSB5 stream has {} Hz / {} channels",
            s.sample_rate, s.channels
        )));
    }
    if s.data.is_empty() {
        return Err(Error::malformed("FSB5 stream has no data"));
    }
    Ok(())
}

// ---------------------------------------------------------------- WAV

fn wav_header(out: &mut Vec<u8>, format: u16, channels: u16, rate: u32, bits: u16, len: u32) {
    let block_align = channels.saturating_mul(bits / 8);
    let byte_rate = rate.saturating_mul(u32::from(block_align));
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&len.saturating_add(36).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&format.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&len.to_le_bytes());
}

fn wav_len(len: usize) -> Result<u32> {
    u32::try_from(len).map_err(|_| Error::malformed("audio stream exceeds 4 GiB"))
}

/// Wrap a PCM stream in a WAV file, trimmed to its sample count.
pub fn pcm_to_wav(codec: Codec, flags: u32, s: &StreamInfo) -> Result<Vec<u8>> {
    check_stream(s)?;
    let (bytes, format) = match codec {
        Codec::Pcm8 => (1usize, 1u16),
        Codec::Pcm16 => (2, 1),
        Codec::Pcm24 => (3, 1),
        Codec::Pcm32 => (4, 1),
        Codec::PcmFloat => (4, 3),
        other => return Err(Error::Unsupported(format!("{} is not PCM", other.name()))),
    };
    let frame = bytes * usize::from(s.channels);
    let wanted = to_usize(s.num_samples)?.saturating_mul(frame);
    let mut len = s
        .data
        .len()
        .min(if wanted == 0 { usize::MAX } else { wanted });
    len -= len % frame;
    let samples = s.data.get(..len).unwrap_or(&[]);

    let mut out = Vec::with_capacity(44 + len);
    let bits = u16::try_from(bytes * 8).unwrap_or(16);
    wav_header(
        &mut out,
        format,
        u16::from(s.channels),
        s.sample_rate,
        bits,
        wav_len(len)?,
    );
    match codec {
        // FMOD stores signed 8-bit; WAV wants unsigned.
        Codec::Pcm8 => out.extend(samples.iter().map(|b| b ^ 0x80)),
        Codec::Pcm16 if flags & 1 == 1 => {
            out.extend(samples.as_chunks::<2>().0.iter().flat_map(|p| [p[1], p[0]]));
        }
        _ => out.extend_from_slice(samples),
    }
    Ok(out)
}

// ---------------------------------------------------------------- IMA ADPCM

const IMA_STEPS: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
const IMA_INDEX: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

struct ImaChannel {
    sample: i32,
    index: i32,
}

impl ImaChannel {
    fn step(&mut self, nibble: u8) -> i16 {
        let step = IMA_STEPS[self.index.clamp(0, 88) as usize];
        let mut diff = step >> 3;
        if nibble & 1 != 0 {
            diff += step >> 2;
        }
        if nibble & 2 != 0 {
            diff += step >> 1;
        }
        if nibble & 4 != 0 {
            diff += step;
        }
        if nibble & 8 != 0 {
            diff = -diff;
        }
        self.sample = (self.sample + diff).clamp(-32768, 32767);
        self.index = (self.index + IMA_INDEX[usize::from(nibble & 7)]).clamp(0, 88);
        self.sample as i16
    }
}

/// Bytes per channel in one FMOD IMA ADPCM block (4-byte header + 64 nibbles).
const IMA_BLOCK: usize = 36;
const IMA_SAMPLES_PER_BLOCK: usize = 65;

/// Decode an IMA ADPCM stream (Microsoft/Xbox block layout: 36 bytes per
/// channel, 4-byte interleave) to a 16-bit PCM WAV.
pub fn ima_to_wav(s: &StreamInfo) -> Result<Vec<u8>> {
    check_stream(s)?;
    let ch = usize::from(s.channels);
    let block = IMA_BLOCK * ch;
    let blocks = s.data.len() / block;
    if blocks == 0 {
        return Err(Error::malformed(
            "IMA ADPCM stream is shorter than one block",
        ));
    }
    let max = blocks * IMA_SAMPLES_PER_BLOCK;
    let total = match to_usize(s.num_samples)? {
        0 => max,
        n => n.min(max),
    };
    let mut pcm: Vec<i16> = Vec::with_capacity(total * ch);
    let mut decoded = vec![0i16; IMA_SAMPLES_PER_BLOCK * ch];
    for b in s.data.chunks_exact(block) {
        // Headers: per channel i16 sample, u8 step index, u8 reserved.
        let mut states: Vec<ImaChannel> = b
            .as_chunks::<4>()
            .0
            .iter()
            .take(ch)
            .map(|h| ImaChannel {
                sample: i32::from(i16::from_le_bytes([h[0], h[1]])),
                index: i32::from(h[2]).min(88),
            })
            .collect();
        for (c, st) in states.iter().enumerate() {
            decoded[c] = st.sample as i16;
        }
        // Then 8 rounds of 4 bytes (8 samples) per channel.
        let body = b.get(4 * ch..).unwrap_or(&[]);
        for (word_index, word) in body.as_chunks::<4>().0.iter().enumerate() {
            let c = word_index % ch;
            let round = word_index / ch;
            let Some(st) = states.get_mut(c) else { break };
            for (k, &byte) in word.iter().enumerate() {
                let n = 1 + round * 8 + k * 2;
                for (j, nibble) in [byte & 0xF, byte >> 4].into_iter().enumerate() {
                    if let Some(slot) = decoded.get_mut((n + j) * ch + c) {
                        *slot = st.step(nibble);
                    }
                }
            }
        }
        pcm.extend_from_slice(&decoded);
        if pcm.len() >= total * ch {
            break;
        }
    }
    pcm.truncate(total * ch);

    let len = pcm.len() * 2;
    let mut out = Vec::with_capacity(44 + len);
    wav_header(
        &mut out,
        1,
        u16::from(s.channels),
        s.sample_rate,
        16,
        wav_len(len)?,
    );
    out.extend(pcm.iter().flat_map(|v| v.to_le_bytes()));
    Ok(out)
}

// ---------------------------------------------------------------- Vorbis

static VORBIS_SETUPS: &[u8] = include_bytes!("vorbis_setups.bin");

/// Look up FMOD's stripped Vorbis setup header by its CRC32.
fn vorbis_setup(crc: u32) -> Option<&'static [u8]> {
    let mut rest = VORBIS_SETUPS;
    while rest.len() >= 8 {
        let key = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]);
        let len = usize::try_from(u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]])).ok()?;
        let body = rest.get(8..8usize.checked_add(len)?)?;
        if key == crc {
            return Some(body);
        }
        rest = rest.get(8 + len..)?;
    }
    None
}

const BLOCKSIZE_SHORT_EXP: u8 = 8;
const BLOCKSIZE_LONG_EXP: u8 = 11;

fn vorbis_ident(channels: u8, rate: u32) -> Vec<u8> {
    let mut p = Vec::with_capacity(30);
    p.push(1);
    p.extend_from_slice(b"vorbis");
    p.extend_from_slice(&0u32.to_le_bytes()); // version
    p.push(channels);
    p.extend_from_slice(&rate.to_le_bytes());
    p.extend_from_slice(&0i32.to_le_bytes()); // bitrate max
    p.extend_from_slice(&0i32.to_le_bytes()); // nominal
    p.extend_from_slice(&0i32.to_le_bytes()); // min
    p.push((BLOCKSIZE_LONG_EXP << 4) | BLOCKSIZE_SHORT_EXP);
    p.push(1); // framing
    p
}

fn vorbis_comment() -> Vec<u8> {
    const VENDOR: &[u8] = b"unity-explorer";
    let mut p = Vec::new();
    p.push(3);
    p.extend_from_slice(b"vorbis");
    p.extend_from_slice(&(VENDOR.len() as u32).to_le_bytes());
    p.extend_from_slice(VENDOR);
    p.extend_from_slice(&0u32.to_le_bytes());
    p.push(1);
    p
}

/// Split FMOD's `u16 length + packet` sequence into packets. Stops at a zero
/// or `0xFFFF` length and at trailing padding too short for a length.
fn vorbis_packets(data: &[u8]) -> Result<Vec<&[u8]>> {
    let mut packets = Vec::new();
    let mut pos = 0usize;
    while let Some(len) = data.get(pos..pos + 2) {
        let len = usize::from(u16::from_le_bytes([len[0], len[1]]));
        if len == 0 || len == 0xFFFF {
            break;
        }
        let start = pos + 2;
        let Some(packet) = data.get(start..start + len) else {
            // A length running past the end is padding, unless nothing came before it.
            if packets.is_empty() {
                return Err(Error::malformed("Vorbis packet runs past the stream"));
            }
            break;
        };
        packets.push(packet);
        pos = start + len;
    }
    if packets.is_empty() {
        return Err(Error::malformed("Vorbis stream has no packets"));
    }
    Ok(packets)
}

/// Rebuild a stream as Ogg Vorbis, copying audio packets without re-encoding.
pub fn vorbis_to_ogg(s: &StreamInfo) -> Result<Vec<u8>> {
    check_stream(s)?;
    let crc = s.vorbis_crc32.ok_or_else(|| {
        Error::Unsupported("FSB5 Vorbis stream without a setup-header CRC".into())
    })?;
    let setup = vorbis_setup(crc)
        .ok_or_else(|| Error::Unsupported(format!("unknown FMOD Vorbis setup header {crc:08X}")))?;
    let ident = vorbis_ident(s.channels, s.sample_rate);
    let ident_h = lewton::header::read_header_ident(&ident)
        .map_err(|e| Error::parse("Vorbis identification header", e))?;
    let setup_h = lewton::header::read_header_setup(
        setup,
        s.channels,
        (BLOCKSIZE_SHORT_EXP, BLOCKSIZE_LONG_EXP),
    )
    .map_err(|e| Error::parse("Vorbis setup header", e))?;

    let packets = vorbis_packets(s.data)?;
    let mut ogg = OggWriter::new(1);
    ogg.packet(&ident, 0, true, false);
    ogg.packet(&vorbis_comment(), 0, false, false);
    ogg.packet(setup, 0, true, false);

    let limit = u64::from(s.num_samples);
    let mut granule = 0u64;
    let last = packets.len() - 1;
    for (i, packet) in packets.iter().enumerate() {
        let count = lewton::audio::get_decoded_sample_count(&ident_h, &setup_h, packet)
            .map_err(|e| Error::parse("Vorbis audio packet", e))?;
        // The first packet only primes the overlap window.
        if i > 0 {
            granule = granule.saturating_add(count as u64);
        }
        let eos = i == last;
        let g = if eos && limit > 0 {
            granule.min(limit)
        } else {
            granule
        };
        ogg.packet(packet, g, false, eos);
    }
    Ok(ogg.finish())
}

/// Minimal Ogg page writer for a single logical stream.
struct OggWriter {
    out: Vec<u8>,
    serial: u32,
    seq: u32,
    lacing: Vec<u8>,
    body: Vec<u8>,
    /// Granule of the last packet completed on the current page.
    granule: Option<u64>,
    /// The current page starts with the continuation of a packet.
    continued: bool,
    bos_done: bool,
}

/// Flush a page once its body passes this size.
const OGG_PAGE_TARGET: usize = 4096;

impl OggWriter {
    fn new(serial: u32) -> Self {
        Self {
            out: Vec::new(),
            serial,
            seq: 0,
            lacing: Vec::new(),
            body: Vec::new(),
            granule: None,
            continued: false,
            bos_done: false,
        }
    }

    fn packet(&mut self, data: &[u8], granule: u64, flush: bool, eos: bool) {
        let mut rest = data;
        loop {
            if self.lacing.len() == 255 {
                // Packet continues on the next page.
                self.emit(false);
                self.continued = true;
            }
            let n = rest.len().min(255);
            self.lacing.push(n as u8);
            self.body.extend_from_slice(&rest[..n]);
            rest = &rest[n..];
            if n < 255 {
                break;
            }
        }
        self.granule = Some(granule);
        if eos {
            self.emit(true);
        } else if flush || self.body.len() >= OGG_PAGE_TARGET {
            self.emit(false);
        }
    }

    fn emit(&mut self, eos: bool) {
        let mut flags = 0u8;
        if self.continued {
            flags |= 1;
        }
        if !self.bos_done {
            flags |= 2;
            self.bos_done = true;
        }
        if eos {
            flags |= 4;
        }
        let granule = self.granule.unwrap_or(u64::MAX);
        let start = self.out.len();
        self.out.extend_from_slice(b"OggS");
        self.out.push(0);
        self.out.push(flags);
        self.out.extend_from_slice(&granule.to_le_bytes());
        self.out.extend_from_slice(&self.serial.to_le_bytes());
        self.out.extend_from_slice(&self.seq.to_le_bytes());
        self.out.extend_from_slice(&0u32.to_le_bytes());
        self.out.push(self.lacing.len() as u8);
        self.out.extend_from_slice(&self.lacing);
        self.out.extend_from_slice(&self.body);
        let crc = ogg_crc(&self.out[start..]);
        self.out[start + 22..start + 26].copy_from_slice(&crc.to_le_bytes());
        self.seq += 1;
        self.lacing.clear();
        self.body.clear();
        self.granule = None;
        self.continued = false;
    }

    fn finish(self) -> Vec<u8> {
        self.out
    }
}

fn ogg_crc(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let mut r = (i as u32) << 24;
            for _ in 0..8 {
                r = if r & 0x8000_0000 != 0 {
                    (r << 1) ^ 0x04C1_1DB7
                } else {
                    r << 1
                };
            }
            *slot = r;
        }
        t
    });
    data.iter().fold(0u32, |crc, &b| {
        (crc << 8) ^ table[usize::from(((crc >> 24) as u8) ^ b)]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_table_is_well_formed() {
        let mut rest = VORBIS_SETUPS;
        let mut count = 0;
        while !rest.is_empty() {
            let len = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]) as usize;
            assert_eq!(&rest[8..15], b"\x05vorbis");
            rest = &rest[8 + len..];
            count += 1;
        }
        assert_eq!(count, 161);
        assert!(vorbis_setup(0xA722_97FF).is_some());
        assert!(vorbis_setup(0).is_none());
    }

    #[test]
    fn ogg_crc_matches_reference() {
        // CRC-32/OGG ("123456789") check value.
        assert_eq!(ogg_crc(b"123456789"), 0x89A1_897F);
    }

    #[test]
    fn packets_tolerate_short_padding() {
        let data = [3, 0, 1, 2, 3, 2, 0, 9, 9, 0xAB];
        let p = vorbis_packets(&data).expect("packets");
        assert_eq!(p, vec![&[1u8, 2, 3][..], &[9, 9][..]]);
        assert!(vorbis_packets(&[0xFF, 0x00, 1]).is_err());
    }

    #[test]
    fn ogg_pages_split_long_packets() {
        let mut w = OggWriter::new(7);
        w.packet(&vec![0u8; 70_000], 10, false, true);
        let out = w.finish();
        // 70000 bytes need 275 lacing values: two pages.
        assert_eq!(out.windows(4).filter(|w| w == b"OggS").count(), 2);
    }

    #[test]
    fn ima_decodes_header_sample() {
        let mut data = vec![0u8; IMA_BLOCK];
        data[0..2].copy_from_slice(&1000i16.to_le_bytes());
        let s = StreamInfo {
            sample_rate: 22050,
            channels: 1,
            num_samples: 65,
            vorbis_crc32: None,
            data: &data,
        };
        let wav = ima_to_wav(&s).expect("wav");
        assert_eq!(wav.len(), 44 + 65 * 2);
        assert_eq!(i16::from_le_bytes([wav[44], wav[45]]), 1000);
    }

    #[test]
    fn rejects_garbage() {
        assert!(Bank::parse(b"RIFF....").is_err());
        assert!(Bank::parse(b"FSB5\x01\x00\x00\x00").is_err());
    }
}
