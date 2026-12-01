//! `AudioClip` → FSB5 bank (from `.resource`) → `.ogg` / `.wav`.

use super::common::{FlexI64, FlexU64};
use crate::asset_file::AssetFile;
use crate::error::{Error, Result};
use crate::guard::contain;
use fsbex::{AudioFormat, Bank};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct AudioClipData {
    m_Name: String,
    m_Length: Option<f32>,
    m_SubsoundIndex: Option<FlexI64>,
    m_Resource: Option<StreamedResource>,
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct StreamedResource {
    m_Source: String,
    m_Offset: FlexU64,
    m_Size: FlexU64,
}

/// Output container of an extracted clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum AudioContainer {
    /// Ogg Vorbis.
    Ogg,
    /// RIFF WAVE (PCM).
    Wav,
}

impl AudioContainer {
    pub fn extension(self) -> &'static str {
        match self {
            AudioContainer::Ogg => "ogg",
            AudioContainer::Wav => "wav",
        }
    }
}

/// An `AudioClip` rebuilt into a playable file.
#[derive(Debug, Clone)]
pub struct ExtractedAudio {
    pub name: String,
    pub container: AudioContainer,
    pub sample_rate: u32,
    pub channels: u8,
    /// Clip length in seconds as recorded by Unity (`m_Length`).
    pub length_secs: Option<f32>,
    pub bytes: Vec<u8>,
}

/// Extract the `AudioClip` with `path_id`.
pub fn extract_audio(file: &AssetFile, path_id: i64) -> Result<ExtractedAudio> {
    let info = file.object_info(path_id)?;
    let mut reader = file.open_reader()?;
    let clip: AudioClipData = file.read_object(info, &mut reader)?;

    let resource = clip.m_Resource.ok_or_else(|| {
        Error::Unsupported("AudioClip without m_Resource (pre-Unity 5 audio)".into())
    })?;
    if resource.m_Size.0 == 0 || resource.m_Source.is_empty() {
        return Err(Error::malformed(format!(
            "AudioClip '{}' has no streamed audio data",
            clip.m_Name
        )));
    }
    let data = file.read_resource(&resource.m_Source, resource.m_Offset.0, resource.m_Size.0)?;
    let subsound = clip
        .m_SubsoundIndex
        .map(|i| i.0)
        .and_then(|i| usize::try_from(i).ok())
        .unwrap_or(0);

    let (container, sample_rate, channels, bytes) = decode_fsb5(&data, subsound)?;
    Ok(ExtractedAudio {
        name: clip.m_Name,
        container,
        sample_rate,
        channels,
        length_secs: clip.m_Length.filter(|l| l.is_finite() && *l >= 0.0),
        bytes,
    })
}

/// Rebuild stream `subsound` (falling back to stream 0) of an FSB5 bank.
pub fn decode_fsb5(data: &[u8], subsound: usize) -> Result<(AudioContainer, u32, u8, Vec<u8>)> {
    if !data.starts_with(b"FSB5") {
        return Err(Error::Unsupported(
            "audio resource is not an FSB5 bank".into(),
        ));
    }
    contain("FSB5 decoder", || {
        let bank = Bank::new(data).map_err(|e| Error::parse("FSB5 bank", e))?;
        let format = bank.format();
        let container = match format {
            AudioFormat::Vorbis => AudioContainer::Ogg,
            AudioFormat::Pcm8
            | AudioFormat::Pcm16
            | AudioFormat::Pcm24
            | AudioFormat::Pcm32
            | AudioFormat::PcmFloat => AudioContainer::Wav,
            other => {
                return Err(Error::Unsupported(format!("FSB5 audio format {other}")));
            }
        };
        let count = usize::try_from(bank.num_streams().get()).unwrap_or(usize::MAX);
        let index = if subsound < count { subsound } else { 0 };
        let stream = bank
            .into_iter()
            .nth(index)
            .ok_or_else(|| Error::malformed(format!("FSB5 stream {index} is truncated")))?;
        let sample_rate = stream.sample_rate().get();
        let channels = stream.channels().get();
        let bytes = stream.write(Vec::new()).map_err(|e| Error::Encode {
            format: container.extension(),
            detail: error_chain(&e),
        })?;
        Ok((container, sample_rate, channels, bytes))
    })
}

fn error_chain(e: &dyn std::error::Error) -> String {
    let mut msg = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        source = s.source();
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_fsb() {
        assert!(decode_fsb5(b"RIFF....", 0).is_err());
    }

    #[test]
    fn truncated_fsb_is_error() {
        assert!(decode_fsb5(b"FSB5\x01\x00\x00\x00", 0).is_err());
    }
}
