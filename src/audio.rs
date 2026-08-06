use thiserror::Error;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WavMetadata {
    pub sample_rate_hz: u32,
    pub channels: u16,
    pub data_bytes: u32,
}

#[derive(Debug, Error)]
#[error("response is not a valid PCM16 RIFF/WAVE file")]
pub struct WavError;

/// Validate a complete RIFF/WAVE byte string against the provider's PCM16 contract.
///
/// # Errors
///
/// Returns [`WavError`] when the container, sizes, format, or sample layout is invalid.
pub fn validate_pcm16_wav(bytes: &[u8]) -> Result<WavMetadata, WavError> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(WavError);
    }
    let riff_size = read_u32(bytes, 4)? as usize;
    if riff_size.checked_add(8) != Some(bytes.len()) {
        return Err(WavError);
    }

    let mut position = 12_usize;
    let mut format = None;
    let mut data_bytes = None;
    while position < bytes.len() {
        let header_end = position.checked_add(8).ok_or(WavError)?;
        if header_end > bytes.len() {
            return Err(WavError);
        }
        let id = &bytes[position..position + 4];
        let size = read_u32(bytes, position + 4)? as usize;
        let payload_start = header_end;
        let payload_end = payload_start.checked_add(size).ok_or(WavError)?;
        if payload_end > bytes.len() {
            return Err(WavError);
        }

        if id == b"fmt " {
            if format.is_some() || size < 16 {
                return Err(WavError);
            }
            let audio_format = read_u16(bytes, payload_start)?;
            let channels = read_u16(bytes, payload_start + 2)?;
            let sample_rate_hz = read_u32(bytes, payload_start + 4)?;
            let byte_rate = read_u32(bytes, payload_start + 8)?;
            let block_align = read_u16(bytes, payload_start + 12)?;
            let bits_per_sample = read_u16(bytes, payload_start + 14)?;
            let expected_align = channels.checked_mul(2).ok_or(WavError)?;
            let expected_rate = sample_rate_hz
                .checked_mul(u32::from(expected_align))
                .ok_or(WavError)?;
            if audio_format != 1
                || !(1..=2).contains(&channels)
                || !(8_000..=96_000).contains(&sample_rate_hz)
                || bits_per_sample != 16
                || block_align != expected_align
                || byte_rate != expected_rate
            {
                return Err(WavError);
            }
            format = Some((sample_rate_hz, channels, expected_align));
        } else if id == b"data"
            && data_bytes
                .replace(u32::try_from(size).map_err(|_| WavError)?)
                .is_some()
        {
            return Err(WavError);
        }

        position = payload_end.checked_add(size & 1).ok_or(WavError)?;
        if position > bytes.len() {
            return Err(WavError);
        }
    }
    if position != bytes.len() {
        return Err(WavError);
    }

    let (sample_rate_hz, channels, block_align) = format.ok_or(WavError)?;
    let data_bytes = data_bytes.ok_or(WavError)?;
    if data_bytes == 0 || data_bytes % u32::from(block_align) != 0 {
        return Err(WavError);
    }
    Ok(WavMetadata {
        sample_rate_hz,
        channels,
        data_bytes,
    })
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, WavError> {
    let value = bytes.get(offset..offset + 2).ok_or(WavError)?;
    Ok(u16::from_le_bytes([value[0], value[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, WavError> {
    let value = bytes.get(offset..offset + 4).ok_or(WavError)?;
    Ok(u32::from_le_bytes([value[0], value[1], value[2], value[3]]))
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn wav(sample_rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
        let data_size = u32::try_from(samples.len() * 2).unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_size).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * u32::from(channels) * 2).to_le_bytes());
        bytes.extend_from_slice(&(channels * 2).to_le_bytes());
        bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_size.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn validates_pcm16() {
        let bytes = wav(24_000, 1, &[0, 1, -1]);
        assert_eq!(
            validate_pcm16_wav(&bytes).unwrap(),
            WavMetadata {
                sample_rate_hz: 24_000,
                channels: 1,
                data_bytes: 6
            }
        );
    }

    #[test]
    fn rejects_trailing_and_compressed_data() {
        let mut trailing = wav(24_000, 1, &[0]);
        trailing.push(0);
        assert!(validate_pcm16_wav(&trailing).is_err());

        let mut compressed = wav(24_000, 1, &[0]);
        compressed[20..22].copy_from_slice(&3_u16.to_le_bytes());
        assert!(validate_pcm16_wav(&compressed).is_err());
    }
}
