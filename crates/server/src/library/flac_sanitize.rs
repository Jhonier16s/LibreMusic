use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
};

use symphonia::{
    core::{
        codecs::{Decoder, DecoderOptions},
        errors::Error as SymphError,
        formats::{FormatOptions, FormatReader},
        io::{MediaSourceStream, ReadBytes, ReadOnlySource},
    },
    default::{codecs::FlacDecoder, formats::FlacReader},
};

use crate::library::scan::ScanError;

pub(crate) const MIN_FLAC_BYTES: u64 = 128;
pub(crate) const MAX_FLAC_BYTES: u64 = 512 * 1024 * 1024;
pub(crate) const MAX_METADATA_TOTAL_BYTES: u64 = 16 * 1024 * 1024;
pub(crate) const MAX_COVER_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_TAG_CHARS: usize = 200;

const ALLOWED_TAGS: &[&str] = &["TITLE", "ARTIST", "ALBUM", "TRACKNUMBER", "DATE", "GENRE"];

pub(crate) struct CleanFlac {
    pub(crate) title: Option<String>,
    pub(crate) artist: Option<String>,
    pub(crate) album: Option<String>,
    pub(crate) track: Option<i64>,
    pub(crate) year: Option<i64>,
    pub(crate) cover: Option<Vec<u8>>,
    pub(crate) sample_rate: i64,
    pub(crate) bit_depth: i64,
    pub(crate) duration_secs: f64,
    pub(crate) file_size: i64,
}

pub(crate) fn is_bidi_or_format(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Strips control characters (`Cc`) and BiDi/format characters (`Cf`) and caps length.
pub(crate) fn sanitize_tag_text(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|&c| !c.is_control() && !is_bidi_or_format(c))
        .take(MAX_TAG_CHARS)
        .collect()
}

/// Parses FLAC metadata blocks without allocating oversized `PICTURE` or non-standard blocks,
/// strips all blocks except `STREAMINFO` and a whitelisted `VORBIS_COMMENT`, writes the clean
/// container to `output`, and verifies every audio frame with Symphonia (`verify: true`).
pub(crate) fn sanitize_and_verify_flac(
    input: &mut File,
    output: &mut File,
) -> Result<CleanFlac, ScanError> {
    let total_len = input.metadata()?.len();
    if !(MIN_FLAC_BYTES..=MAX_FLAC_BYTES).contains(&total_len) {
        return Err("FLAC size out of allowed bounds".into());
    }
    input.rewind()?;

    let mut magic = [0u8; 4];
    input.read_exact(&mut magic)?;
    if &magic != b"fLaC" {
        return Err("invalid FLAC magic bytes".into());
    }

    let mut streaminfo: Option<[u8; 34]> = None;
    let mut whitelisted_tags: Vec<(String, String)> = Vec::new();
    let mut cover: Option<Vec<u8>> = None;
    let mut metadata_budget: u64 = 4;

    loop {
        let mut hdr = [0u8; 4];
        input.read_exact(&mut hdr)?;
        let is_last = (hdr[0] & 0x80) != 0;
        let block_type = hdr[0] & 0x7F;
        let block_len = u32::from_be_bytes([0, hdr[1], hdr[2], hdr[3]]) as u64;

        metadata_budget = metadata_budget
            .checked_add(4 + block_len)
            .ok_or("metadata size overflow")?;
        if metadata_budget > MAX_METADATA_TOTAL_BYTES || metadata_budget > total_len {
            return Err("FLAC metadata exceeds safety budget".into());
        }
        if block_type >= 7 {
            return Err("invalid or reserved FLAC metadata block type".into());
        }

        match block_type {
            0 => {
                if streaminfo.is_some() || block_len != 34 {
                    return Err("invalid STREAMINFO block".into());
                }
                let mut buf = [0u8; 34];
                input.read_exact(&mut buf)?;
                streaminfo = Some(buf);
            }
            4 => {
                if block_len > 256 * 1024 {
                    return Err("VORBIS_COMMENT block too large".into());
                }
                let mut buf = vec![0u8; block_len as usize];
                input.read_exact(&mut buf)?;
                parse_whitelisted_vorbis(&buf, &mut whitelisted_tags)?;
            }
            6 => {
                if block_len as usize > MAX_COVER_BYTES + 4096 {
                    return Err("embedded PICTURE block exceeds MAX_COVER_BYTES".into());
                }
                if cover.is_none() {
                    let mut buf = vec![0u8; block_len as usize];
                    input.read_exact(&mut buf)?;
                    cover = extract_picture_payload(&buf)?;
                } else {
                    input.seek(SeekFrom::Current(i64::try_from(block_len)?))?;
                }
            }
            1..=3 | 5 => {
                // Discard PADDING, APPLICATION, SEEKTABLE, CUESHEET without allocating.
                input.seek(SeekFrom::Current(i64::try_from(block_len)?))?;
            }
            _ => unreachable!(),
        }

        if is_last {
            break;
        }
    }

    let streaminfo = streaminfo.ok_or("missing STREAMINFO block")?;
    let audio_offset = input.stream_position()?;
    if audio_offset >= total_len {
        return Err("FLAC contains no audio frames".into());
    }

    output.rewind()?;
    output.set_len(0)?;
    output.write_all(b"fLaC")?;

    let vorbis_block = encode_vorbis_comment(&whitelisted_tags)?;
    output.write_all(&[0x00, 0x00, 0x00, 34])?;
    output.write_all(&streaminfo)?;

    let vlen = u32::try_from(vorbis_block.len())?;
    if vlen > 0x00FF_FFFF {
        return Err("sanitized VORBIS_COMMENT overflow".into());
    }
    output.write_all(&[
        0x80 | 0x04,
        ((vlen >> 16) & 0xFF) as u8,
        ((vlen >> 8) & 0xFF) as u8,
        (vlen & 0xFF) as u8,
    ])?;
    output.write_all(&vorbis_block)?;

    input.seek(SeekFrom::Start(audio_offset))?;
    let expected_audio = total_len - audio_offset;
    let copied = io::copy(&mut input.take(expected_audio), output)?;
    if copied != expected_audio {
        return Err("unexpected EOF copying FLAC audio frames".into());
    }
    output.flush()?;

    output.rewind()?;
    let verify_file = output.try_clone()?;
    let (sample_rate, bit_depth, duration_secs) = verify_full_flac_stream(verify_file)?;
    let file_size = i64::try_from(output.metadata()?.len())?;

    let get_tag = |k: &str| {
        whitelisted_tags
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.clone())
    };
    let track = get_tag("TRACKNUMBER")
        .and_then(|v| {
            v.split('/')
                .next()
                .and_then(|n| n.trim().parse::<i64>().ok())
        })
        .filter(|&n| (0..=9999).contains(&n));
    let year = get_tag("DATE")
        .and_then(|v| v.get(..4).and_then(|y| y.parse::<i64>().ok()))
        .filter(|&y| (1900..=2100).contains(&y));

    Ok(CleanFlac {
        title: get_tag("TITLE"),
        artist: get_tag("ARTIST"),
        album: get_tag("ALBUM"),
        track,
        year,
        cover,
        sample_rate,
        bit_depth,
        duration_secs,
        file_size,
    })
}

fn verify_full_flac_stream(mut file: File) -> Result<(i64, i64, f64), ScanError> {
    let expected_len = file.metadata()?.len();
    file.rewind()?;
    let mss = MediaSourceStream::new(Box::new(ReadOnlySource::new(file)), Default::default());
    let mut reader = FlacReader::try_new(mss, &FormatOptions::default())?;
    let track = reader
        .default_track()
        .ok_or("FLAC has no audio track")?
        .clone();
    let params = &track.codec_params;
    let rate = params
        .sample_rate
        .filter(|&r| r > 0)
        .ok_or("invalid sample rate")?;
    let depth = params
        .bits_per_sample
        .filter(|&b| b > 0)
        .ok_or("invalid bit depth")?;
    let expected_frames = params.n_frames;

    let mut decoder = FlacDecoder::try_new(params, &DecoderOptions { verify: true })?;
    let mut decoded_frames: u64 = 0;

    loop {
        match reader.next_packet() {
            Ok(packet) => {
                let decoded = decoder.decode(&packet)?;
                decoded_frames = decoded_frames.saturating_add(decoded.frames() as u64);
            }
            Err(SymphError::IoError(err)) if err.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(err) => return Err(format!("corrupt or polyglot FLAC stream: {err}").into()),
        }
    }
    if decoded_frames == 0 {
        return Err("FLAC decoded zero audio frames".into());
    }
    if let Some(n) = expected_frames
        && decoded_frames != n
    {
        return Err("FLAC frame count mismatch".into());
    }
    let consumed = Box::new(reader).into_inner().pos();
    if consumed != expected_len {
        return Err("trailing non-FLAC bytes detected".into());
    }
    let duration_secs = decoded_frames as f64 / f64::from(rate);
    Ok((i64::from(rate), i64::from(depth), duration_secs))
}

fn parse_whitelisted_vorbis(buf: &[u8], out: &mut Vec<(String, String)>) -> Result<(), ScanError> {
    let mut cursor = io::Cursor::new(buf);
    let read_u32 = |c: &mut io::Cursor<&[u8]>| -> io::Result<u32> {
        let mut b = [0u8; 4];
        c.read_exact(&mut b)?;
        Ok(u32::from_le_bytes(b))
    };
    let vendor_len = read_u32(&mut cursor)? as usize;
    cursor.seek(SeekFrom::Current(i64::try_from(vendor_len)?))?;
    let count = read_u32(&mut cursor)?.min(256);
    for _ in 0..count {
        let len = read_u32(&mut cursor)? as usize;
        if len > 4096 {
            cursor.seek(SeekFrom::Current(i64::try_from(len)?))?;
            continue;
        }
        let mut raw = vec![0u8; len];
        cursor.read_exact(&mut raw)?;
        if let Ok(entry) = std::str::from_utf8(&raw)
            && let Some((k, v)) = entry.split_once('=')
        {
            let key = k.trim().to_ascii_uppercase();
            if ALLOWED_TAGS.contains(&key.as_str()) && !out.iter().any(|(ek, _)| ek == &key) {
                let clean = sanitize_tag_text(v);
                if !clean.is_empty() {
                    out.push((key, clean));
                }
            }
        }
    }
    Ok(())
}

fn encode_vorbis_comment(tags: &[(String, String)]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let vendor = b"LibreMusic";
    out.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    out.extend_from_slice(vendor);
    out.extend_from_slice(&(tags.len() as u32).to_le_bytes());
    for (k, v) in tags {
        let line = format!("{k}={v}");
        out.extend_from_slice(&(line.len() as u32).to_le_bytes());
        out.extend_from_slice(line.as_bytes());
    }
    Ok(out)
}

fn extract_picture_payload(buf: &[u8]) -> Result<Option<Vec<u8>>, ScanError> {
    let mut c = io::Cursor::new(buf);
    let read_u32 = |c: &mut io::Cursor<&[u8]>| -> io::Result<u32> {
        let mut b = [0u8; 4];
        c.read_exact(&mut b)?;
        Ok(u32::from_be_bytes(b))
    };
    let _pic_type = read_u32(&mut c)?;
    let mime_len = read_u32(&mut c)? as usize;
    c.seek(SeekFrom::Current(i64::try_from(mime_len)?))?;
    let desc_len = read_u32(&mut c)? as usize;
    c.seek(SeekFrom::Current(i64::try_from(desc_len)?))?;
    c.seek(SeekFrom::Current(16))?;
    let data_len = read_u32(&mut c)? as usize;
    if data_len == 0 || data_len > MAX_COVER_BYTES {
        return Err("invalid embedded picture length".into());
    }
    let mut data = vec![0u8; data_len];
    c.read_exact(&mut data)?;
    Ok(Some(data))
}
