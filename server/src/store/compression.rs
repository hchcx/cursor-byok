//! Per-payload SQLite encoding; byte counts and CAS keys always describe the original bytes.
use std::{
    borrow::Cow,
    io::{Read, Write},
};

use flate2::{bufread::GzDecoder, write::GzEncoder, Compression};

use crate::{Error, Result};

const MAX_INFLATED_BYTES: usize = 64 * 1024 * 1024;

pub(super) struct Encoded<'a> {
    pub data: Cow<'a, [u8]>,
    pub encoding: &'static str,
}

pub(super) fn encode(data: &[u8]) -> Result<Encoded<'_>> {
    // Never emit a compressed value that our reader would refuse to inflate.
    if (256..=MAX_INFLATED_BYTES).contains(&data.len()) {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(data)?;
        let compressed = encoder.finish()?;
        // Require at least 5% savings to justify decoding on every detail read.
        if compressed.len() <= data.len() - data.len().div_ceil(20) {
            return Ok(Encoded {
                data: Cow::Owned(compressed),
                encoding: "gzip",
            });
        }
    }
    Ok(Encoded {
        data: Cow::Borrowed(data),
        encoding: "raw",
    })
}

pub(super) fn decode(data: Vec<u8>, encoding: &str) -> Result<Vec<u8>> {
    match encoding {
        "raw" => Ok(data),
        "gzip" => inflate(&data, MAX_INFLATED_BYTES),
        _ => Err(Error::Store("unsupported storage encoding".into())),
    }
}

fn inflate(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut decoder = GzDecoder::new(data);
    let mut decoded = Vec::new();
    decoder
        .by_ref()
        .take(limit as u64 + 1)
        .read_to_end(&mut decoded)
        .map_err(|error| Error::Store(format!("corrupt gzip payload: {error}")))?;
    if decoded.len() > limit {
        return Err(Error::Store(format!("gzip payload exceeds {limit} bytes")));
    }
    if !decoder.into_inner().is_empty() {
        return Err(Error::Store("trailing bytes in gzip payload".into()));
    }
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_small_and_incompressible_values() {
        assert_eq!(encode(&[0; 255]).unwrap().encoding, "raw");
        let bytes: Vec<u8> = (0..=255).collect();
        let encoded = encode(&bytes).unwrap();
        assert_eq!(encoded.encoding, "raw");
        assert_eq!(
            decode(encoded.data.into_owned(), encoded.encoding).unwrap(),
            bytes
        );
        assert!(decode(bytes, "unknown").is_err());
    }

    #[test]
    fn enforces_inflated_limit_and_validates_the_entire_stream() {
        let source = vec![b'a'; 8192];
        let encoded = encode(&source).unwrap();
        assert_eq!(encoded.encoding, "gzip");
        let mut data = encoded.data.into_owned();
        assert_eq!(inflate(&data, source.len()).unwrap(), source);
        assert!(inflate(&data, source.len() - 1).is_err());
        assert!(inflate(&data[..data.len() - 1], source.len()).is_err());
        data.push(0);
        assert!(inflate(&data, source.len()).is_err());
        data.pop();
        let crc = data.len() - 8;
        data[crc] ^= 1;
        assert!(inflate(&data, source.len()).is_err());
    }
}
