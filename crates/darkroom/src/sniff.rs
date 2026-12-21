//! Format detection from the first bytes of a file, never from its name.
//!
//! RAW files are rejected (contract amendment 2), including TIFF-based ones (DNG, NEF,
//! ARW, …), which are told apart from ordinary TIFF by their structure.

use crate::error::JobError;
use crate::schema::JobKind;

/// How many leading bytes `sniff` wants. Shorter inputs are fine.
pub const SNIFF_LEN: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sniffed {
    pub kind: JobKind,
    /// Short name for `source.format`.
    pub format: &'static str,
    pub mime: &'static str,
}

const fn photo(format: &'static str, mime: &'static str) -> Sniffed {
    Sniffed {
        kind: JobKind::Photo,
        format,
        mime,
    }
}
const fn video(format: &'static str, mime: &'static str) -> Sniffed {
    Sniffed {
        kind: JobKind::Video,
        format,
        mime,
    }
}

fn raw(name: &str) -> JobError {
    JobError::unsupported(format!(
        "{name} RAW files are not supported; upload a JPEG or HEIC instead"
    ))
}

/// Identify `head` (the first bytes of a file).
pub fn sniff(head: &[u8]) -> Result<Sniffed, JobError> {
    let starts = |sig: &[u8]| head.starts_with(sig);
    let at = |off: usize, sig: &[u8]| {
        head.len() >= off + sig.len() && &head[off..off + sig.len()] == sig
    };

    if starts(&[0xFF, 0xD8, 0xFF]) {
        return Ok(photo("jpeg", "image/jpeg"));
    }
    if starts(b"\x89PNG\r\n\x1a\n") {
        return Ok(photo("png", "image/png"));
    }
    if starts(b"GIF87a") || starts(b"GIF89a") {
        return Ok(photo("gif", "image/gif"));
    }
    if starts(b"RIFF") && at(8, b"WEBP") {
        return Ok(photo("webp", "image/webp"));
    }
    if starts(b"RIFF") && at(8, b"AVI ") {
        return Ok(video("avi", "video/x-msvideo"));
    }
    if starts(b"FUJIFILMCCD-RAW") {
        return Err(raw("Fujifilm RAF"));
    }
    if starts(b"IIRO") || starts(b"IIRS") || starts(b"MMOR") {
        return Err(raw("Olympus ORF"));
    }
    if starts(b"IIU\0") {
        return Err(raw("Panasonic RW2"));
    }
    if starts(b"II*\0") || starts(b"MM\0*") {
        if at(8, b"CR") {
            return Err(raw("Canon CR2"));
        }
        if let Some(name) = tiff_raw_kind(head) {
            return Err(raw(name));
        }
        return Ok(photo("tiff", "image/tiff"));
    }
    if at(4, b"ftyp") {
        return sniff_isobmff(head);
    }
    if starts(&[0x1A, 0x45, 0xDF, 0xA3]) {
        // Matroska / WebM. Best effort: ffmpeg decides whether it can read it.
        return Ok(video("matroska", "video/x-matroska"));
    }
    if head.len() >= 189 && head[0] == 0x47 && head[188] == 0x47 {
        return Ok(video("mpegts", "video/mp2t"));
    }
    if starts(&[0x00, 0x00, 0x01, 0xBA]) {
        return Ok(video("mpeg", "video/mpeg"));
    }
    Err(JobError::unsupported("unrecognised file format"))
}

fn sniff_isobmff(head: &[u8]) -> Result<Sniffed, JobError> {
    // Box size (big-endian u32), "ftyp", major brand, minor version, compatible brands.
    let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let end = size.clamp(16, head.len().max(16)).min(head.len());
    let mut brands: Vec<&[u8]> = Vec::new();
    if head.len() >= 12 {
        brands.push(&head[8..12]);
    }
    let mut off = 16;
    while off + 4 <= end {
        brands.push(&head[off..off + 4]);
        off += 4;
    }
    let has = |b: &[u8]| brands.contains(&b);
    let major = brands.first().copied().unwrap_or(b"    ");

    if has(b"crx ") {
        return Err(raw("Canon CR3"));
    }
    // Image brands first: an AVIF/HEIF still also lists `mif1`.
    if major == b"avif" || major == b"avis" || (has(b"avif") && !has(b"qt  ")) {
        return Ok(photo("avif", "image/avif"));
    }
    for b in [b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx"] {
        if major == b {
            return Ok(photo("heic", "image/heic"));
        }
    }
    if major == b"mif1" || major == b"msf1" {
        return Ok(photo("heif", "image/heif"));
    }
    if major == b"qt  " {
        return Ok(video("mov", "video/quicktime"));
    }
    if major.starts_with(b"3g") {
        return Ok(video("3gp", "video/3gpp"));
    }
    // isom, iso2..iso9, mp41, mp42, avc1, M4V , dash, MSNV, …
    Ok(video("mp4", "video/mp4"))
}

/// Inspect a TIFF header's first IFD for DNG or camera-maker RAW markers.
fn tiff_raw_kind(head: &[u8]) -> Option<&'static str> {
    let le = head.starts_with(b"II");
    let u16_at = |o: usize| -> Option<u16> {
        let b = head.get(o..o + 2)?;
        Some(if le {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    };
    let u32_at = |o: usize| -> Option<u32> {
        let b = head.get(o..o + 4)?;
        Some(if le {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        })
    };
    let ifd = u32_at(4)? as usize;
    let count = u16_at(ifd)? as usize;
    let mut make: Option<String> = None;
    for i in 0..count.min(512) {
        let e = ifd + 2 + i * 12;
        let tag = u16_at(e)?;
        match tag {
            0xC612 => return Some("DNG"), // DNGVersion
            0x010F => {
                // Make (ASCII).
                let n = u32_at(e + 4)? as usize;
                let bytes = if n <= 4 {
                    head.get(e + 8..e + 8 + n)?
                } else {
                    let o = u32_at(e + 8)? as usize;
                    head.get(o..o + n.min(64))?
                };
                make = Some(
                    String::from_utf8_lossy(bytes)
                        .trim_end_matches('\0')
                        .trim()
                        .to_ascii_uppercase(),
                );
            }
            _ => {}
        }
    }
    // An ordinary TIFF straight from a camera maker is rare; these makers' TIFF-based
    // files without DNGVersion are their RAW formats (NEF, ARW, PEF, …).
    let make = make?;
    const RAW_MAKERS: [(&str, &str); 6] = [
        ("NIKON", "Nikon NEF"),
        ("SONY", "Sony ARW"),
        ("PENTAX", "Pentax PEF"),
        ("SAMSUNG", "Samsung SRW"),
        ("HASSELBLAD", "Hasselblad"),
        ("PHASE ONE", "Phase One IIQ"),
    ];
    RAW_MAKERS
        .iter()
        .find(|(m, _)| make.starts_with(m))
        .map(|(_, name)| *name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    fn ftyp(major: &[u8; 4], compat: &[&[u8; 4]]) -> Vec<u8> {
        let size = 16 + 4 * compat.len();
        let mut v = (size as u32).to_be_bytes().to_vec();
        v.extend_from_slice(b"ftyp");
        v.extend_from_slice(major);
        v.extend_from_slice(&[0, 0, 0, 0]);
        for c in compat {
            v.extend_from_slice(*c);
        }
        v
    }

    fn tiff_with_entries(entries: &[(u16, u16, u32, [u8; 4])], extra: &[u8]) -> Vec<u8> {
        let mut v = b"II*\0".to_vec();
        v.extend_from_slice(&8u32.to_le_bytes());
        v.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for (tag, typ, count, val) in entries {
            v.extend_from_slice(&tag.to_le_bytes());
            v.extend_from_slice(&typ.to_le_bytes());
            v.extend_from_slice(&count.to_le_bytes());
            v.extend_from_slice(val);
        }
        v.extend_from_slice(&0u32.to_le_bytes());
        v.extend_from_slice(extra);
        v
    }

    fn kind(head: &[u8]) -> (JobKind, &'static str) {
        let s = sniff(head).unwrap();
        (s.kind, s.format)
    }

    fn is_unsupported(head: &[u8]) -> bool {
        matches!(sniff(head), Err(e) if e.code == ErrorCode::UnsupportedFormat)
    }

    #[test]
    fn simple_magics() {
        assert_eq!(kind(&[0xFF, 0xD8, 0xFF, 0xE1]), (JobKind::Photo, "jpeg"));
        assert_eq!(kind(b"\x89PNG\r\n\x1a\n...."), (JobKind::Photo, "png"));
        assert_eq!(kind(b"GIF89a..."), (JobKind::Photo, "gif"));
        assert_eq!(kind(b"RIFF\0\0\0\0WEBPVP8 "), (JobKind::Photo, "webp"));
        assert_eq!(
            kind(&[0x1A, 0x45, 0xDF, 0xA3, 0]),
            (JobKind::Video, "matroska")
        );
    }

    #[test]
    fn isobmff_brands() {
        assert_eq!(
            kind(&ftyp(b"heic", &[b"mif1", b"heic"])),
            (JobKind::Photo, "heic")
        );
        assert_eq!(
            kind(&ftyp(b"mif1", &[b"mif1", b"heic"])),
            (JobKind::Photo, "heif")
        );
        assert_eq!(
            kind(&ftyp(b"avif", &[b"mif1", b"avif"])),
            (JobKind::Photo, "avif")
        );
        assert_eq!(kind(&ftyp(b"qt  ", &[b"qt  "])), (JobKind::Video, "mov"));
        assert_eq!(
            kind(&ftyp(b"isom", &[b"isom", b"avc1"])),
            (JobKind::Video, "mp4")
        );
        assert_eq!(
            kind(&ftyp(b"mp42", &[b"mp42", b"isom"])),
            (JobKind::Video, "mp4")
        );
        assert!(is_unsupported(&ftyp(b"crx ", &[b"crx "])));
    }

    #[test]
    fn plain_tiff_is_a_photo() {
        let head = tiff_with_entries(&[(0x0100, 3, 1, [0x10, 0, 0, 0])], &[]);
        assert_eq!(kind(&head), (JobKind::Photo, "tiff"));
    }

    #[test]
    fn tiff_based_raw_is_rejected() {
        // DNGVersion tag.
        let dng = tiff_with_entries(&[(0xC612, 1, 4, [1, 4, 0, 0])], &[]);
        assert!(is_unsupported(&dng));
        // Make = "NIKON CORPORATION" stored out of line at offset 26.
        let make = b"NIKON CORPORATION\0";
        let off = 8 + 2 + 12 + 4;
        let nef = tiff_with_entries(
            &[(0x010F, 2, make.len() as u32, (off as u32).to_le_bytes())],
            make,
        );
        assert!(is_unsupported(&nef));
        // CR2 marker.
        let mut cr2 = b"II*\0\x10\0\0\0CR\x02\0".to_vec();
        cr2.resize(32, 0);
        assert!(is_unsupported(&cr2));
    }

    #[test]
    fn other_raw_magics_are_rejected() {
        assert!(is_unsupported(b"FUJIFILMCCD-RAW 0201"));
        assert!(is_unsupported(b"IIRO\x08\0\0\0"));
        assert!(is_unsupported(b"IIU\0\x08\0\0\0"));
    }

    #[test]
    fn garbage_is_rejected() {
        assert!(is_unsupported(b""));
        assert!(is_unsupported(b"hello world"));
        assert!(is_unsupported(b"<svg xmlns"));
    }

    #[test]
    fn text_formats_that_reference_other_files_are_rejected() {
        // Playlists, concat lists, SVG and HTML can point decoders at other files or
        // URLs. None of them is ever handed to a tool.
        for head in [
            &b"#EXTM3U\n#EXT-X-VERSION:3\n"[..],
            b"ffconcat version 1.0\nfile '/etc/passwd'\n",
            b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\">",
            b"<!DOCTYPE html><img src=x>",
            b"[playlist]\nFile1=http://example.com/x\n",
            b"P6\n4 4\n255\n",
        ] {
            assert!(is_unsupported(head), "{:?}", String::from_utf8_lossy(head));
        }
    }
}
