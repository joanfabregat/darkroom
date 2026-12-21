//! A cheap `+faststart` check: walk the top-level ISO BMFF boxes and see whether `moov`
//! comes before `mdat`. Only box headers are read; box bodies are skipped with seeks.

use std::io::{self, Read, Seek, SeekFrom};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// The index comes first: playback can start before the whole file is downloaded.
    MoovFirst,
    MdatFirst,
    /// Neither box was found among the top-level boxes.
    Missing,
}

/// Give up after this many top-level boxes (a normal MP4 has 3 to 5).
const MAX_BOXES: usize = 64;

pub fn layout<R: Read + Seek>(r: &mut R) -> io::Result<Layout> {
    for _ in 0..MAX_BOXES {
        let mut head = [0u8; 8];
        match r.read_exact(&mut head) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(Layout::Missing),
            Err(e) => return Err(e),
        }
        let size32 = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        let kind = [head[4], head[5], head[6], head[7]];
        match &kind {
            b"moov" => return Ok(Layout::MoovFirst),
            b"mdat" => return Ok(Layout::MdatFirst),
            _ => {}
        }
        let (size, header_len) = match size32 {
            // Box extends to the end of the file: nothing after it.
            0 => return Ok(Layout::Missing),
            1 => {
                let mut large = [0u8; 8];
                r.read_exact(&mut large)?;
                (u64::from_be_bytes(large), 16u64)
            }
            n => (n as u64, 8u64),
        };
        if size < header_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "box size smaller than its header",
            ));
        }
        let skip = i64::try_from(size - header_len)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "box too large"))?;
        r.seek(SeekFrom::Current(skip))?;
    }
    Ok(Layout::Missing)
}

/// Check a file on disk.
pub fn file_layout(path: &std::path::Path) -> io::Result<Layout> {
    let mut f = io::BufReader::new(std::fs::File::open(path)?);
    layout(&mut f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn boxed(kind: &[u8; 4], body_len: usize) -> Vec<u8> {
        let mut v = ((body_len + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend(std::iter::repeat_n(0xAA, body_len));
        v
    }

    fn check(bytes: Vec<u8>) -> io::Result<Layout> {
        layout(&mut Cursor::new(bytes))
    }

    #[test]
    fn moov_first() {
        let mut f = boxed(b"ftyp", 16);
        f.extend(boxed(b"free", 0));
        f.extend(boxed(b"moov", 100));
        f.extend(boxed(b"mdat", 1000));
        assert_eq!(check(f).unwrap(), Layout::MoovFirst);
    }

    #[test]
    fn mdat_first() {
        let mut f = boxed(b"ftyp", 16);
        f.extend(boxed(b"mdat", 1000));
        f.extend(boxed(b"moov", 100));
        assert_eq!(check(f).unwrap(), Layout::MdatFirst);
    }

    #[test]
    fn large_size_boxes_are_skipped() {
        let mut f = boxed(b"ftyp", 16);
        // 64-bit size: header 16 + body 32.
        f.extend(1u32.to_be_bytes());
        f.extend(b"wide");
        f.extend(48u64.to_be_bytes());
        f.extend([0u8; 32]);
        f.extend(boxed(b"moov", 4));
        assert_eq!(check(f).unwrap(), Layout::MoovFirst);
    }

    #[test]
    fn missing_or_broken() {
        assert_eq!(check(boxed(b"ftyp", 16)).unwrap(), Layout::Missing);
        assert_eq!(check(Vec::new()).unwrap(), Layout::Missing);
        let mut f = boxed(b"ftyp", 16);
        f.extend(0u32.to_be_bytes());
        f.extend(b"free");
        assert_eq!(check(f).unwrap(), Layout::Missing);
        let mut f = 4u32.to_be_bytes().to_vec();
        f.extend(b"junk");
        assert!(check(f).is_err());
    }
}
