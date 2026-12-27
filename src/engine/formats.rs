//! Which reader a file goes to. The content decides; its name is only a hint, for what the content doesn't tell.

use std::io::Read;
use std::path::Path;

use filmcraft_codecs::{apv, avi, mkv, mp4, mpeg, mxf, y4m};

use super::decoder;
use super::error::EngineError;
use super::file::MediaFile;

/// What can open a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reader {
    /// The vendored containers: video, and the sound that comes with it.
    Container,
    /// The files of sound alone ([`super::decoder`]).
    Sound,
}

/// How much of the start of the file is looked at: a transport stream repeats its mark every 188 or 192 bytes.
const HEAD: usize = 64 * 1024;

/// The extension of `path`, in lower case.
pub(super) fn extension(path: &str) -> String {
    Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

/// A `.ts` is a transport stream or a TypeScript source, and a folder of the second is no folder of films.
pub fn is_transport_stream(path: &Path) -> bool {
    let mut head = Vec::new();
    let read = std::fs::File::open(path).and_then(|file| file.take(4096).read_to_end(&mut head));
    read.is_ok() && mpeg::sniff(&head)
}

/// The mark of a container that only [`Reader::Container`] has.
fn is_container(head: &[u8]) -> bool {
    mkv::sniff(head) || avi::sniff(head) || mpeg::sniff(head) || mxf::sniff(head) || apv::sniff(head) || y4m::sniff(head)
}

/// The mark of a file of sound. MPEG audio with no tag has none.
fn is_sound(head: &[u8]) -> bool {
    [&b"ID3"[..], b"fLaC", b"OggS", b"FORM", b"RIFF"].iter().any(|mark| head.starts_with(mark)) && !is_container(head)
}

/// The reader to try first, and the other one.
fn order(head: &[u8], ext: &str) -> [Reader; 2] {
    let mp4 = mp4::sniff(head);
    let container = if mp4 {
        // The same container for both: the sound reader has the ALAC that the other one lacks.
        !matches!(ext, "m4a" | "m4b")
    } else {
        is_container(head)
            || !is_sound(head) && matches!(ext, "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "m2ts" | "mts" | "ts" | "mpg" | "mpeg")
    };
    if container { [Reader::Container, Reader::Sound] } else { [Reader::Sound, Reader::Container] }
}

/// Opens `file` with the reader its content asks for and, when that one can't, with the other (AAC in 5.1 in an `.m4a`,
/// ALAC in an `.mp4`). When neither can, the reason is the first one's, unless that one only looked for something it knows
/// and found nothing.
pub(super) fn open<T>(path: &str, file: &MediaFile, mut with: impl FnMut(Reader) -> Result<T, EngineError>) -> Result<T, EngineError> {
    let head = file.head(HEAD).map_err(|e| EngineError::Open(format!("{path}: {e}")))?;
    let [first, other] = order(&head, &extension(path));
    let why = match with(first) {
        Err(why @ (EngineError::Open(_) | EngineError::Unsupported(_))) => why,
        done => return done,
    };
    // The sound reader looks for MPEG audio anywhere in a file, and finds what looks like it inside a film, also in one whose
    // start was lost.
    if is_container(&head) || first == Reader::Container && !mp4::sniff(&head) && !decoder::starts_with_a_frame(&head) {
        return Err(why);
    }
    with(other).map_err(|no| match no {
        EngineError::Unsupported(_) if first == Reader::Sound && !head.is_empty() && !is_sound(&head) => no,
        _ => why,
    })
}

#[cfg(test)]
mod tests {
    use super::super::error::ErrorKind;
    use super::super::file::Wanted;
    use super::*;

    fn transport_stream() -> Vec<u8> {
        (0..188 * 20).map(|n| if n % 188 == 0 { 0x47 } else { 0xFF }).collect()
    }

    fn file(name: &str, bytes: &[u8]) -> MediaFile {
        let path = crate::scratch::folder("formats").join(name);
        std::fs::write(&path, bytes).unwrap();
        MediaFile::open(&path, Wanted::default()).unwrap()
    }

    /// A file with the wrong extension opens all the same.
    #[test]
    fn the_content_decides() {
        let mp4 = b"\0\0\0\x18ftypisom\0\0\0\0isommp42".to_vec();
        let mkv = b"\x1A\x45\xDF\xA3\x01\0\0\0\0\0\0\0".to_vec();
        let avi = b"RIFF\0\0\0\0AVI LIST".to_vec();
        for head in [&mp4, &mkv, &avi, &transport_stream()] {
            for ext in ["mp4", "mkv", "mp3", "wav", ""] {
                assert_eq!(order(head, ext)[0], Reader::Container, "{:?} as {ext:?}", &head[..12]);
            }
        }
        for head in [&b"ID3\x04\0\0\0\0\0\0"[..], b"fLaC\0\0\0\x22", b"OggS\0\x02\0\0", b"RIFF\0\0\0\0WAVEfmt ", b"FORM\0\0\0\0AIFF"] {
            for ext in ["mp4", "mkv", "mp3", "wav", ""] {
                assert_eq!(order(head, ext)[0], Reader::Sound, "{head:?} as {ext:?}");
            }
        }
        assert_eq!(order(&mp4, "m4a")[0], Reader::Sound);
    }

    /// MPEG audio with no tag starts with eleven bits that say little, and a damaged start with nothing.
    #[test]
    fn the_name_decides_when_the_content_does_not() {
        for (ext, first) in
            [("mp3", Reader::Sound), ("aac", Reader::Sound), ("", Reader::Sound), ("mkv", Reader::Container), ("ts", Reader::Container)]
        {
            let [tried, other] = order(&[0xFF, 0xFB, 0x90, 0x00, 1, 2, 3, 4, 5, 6, 7, 8], ext);
            assert_eq!(tried, first, "{ext:?}");
            assert_ne!(other, tried);
        }
    }

    #[test]
    fn a_ts_may_be_a_source_file() {
        let folder = crate::scratch::folder("ts");
        let (film, source) = (folder.join("film.ts"), folder.join("main.ts"));
        std::fs::write(&film, transport_stream()).unwrap();
        std::fs::write(&source, "export const answer = 42;\n".repeat(200)).unwrap();
        assert!(is_transport_stream(&film));
        assert!(!is_transport_stream(&source) && !is_transport_stream(&folder.join("none.ts")));
    }

    #[test]
    fn the_other_reader_is_tried_and_the_first_reason_stays() {
        let file = file("a.mp4", b"\0\0\0\x18ftypisom\0\0\0\0isommp42");
        let open = |answer: fn(Reader) -> Result<Reader, EngineError>| {
            let mut tried = Vec::new();
            let done = open("a.mp4", &file, |reader| {
                tried.push(reader);
                answer(reader)
            });
            (done.map_err(|e| e.to_string()), tried.len())
        };
        let refused = |reader| Err(EngineError::Open(format!("{reader:?}")));
        assert_eq!(open(Ok), (Ok(Reader::Container), 1));
        assert_eq!(open(|reader| if reader == Reader::Sound { Ok(reader) } else { Err(EngineError::Open("no".into())) }), (Ok(Reader::Sound), 2));
        assert_eq!(open(refused), (Err(EngineError::Open("Container".into()).to_string()), 2));
        let (too_large, tried) = open(|_| Err(EngineError::TooLarge("16384×16384".into())));
        assert!(too_large.is_err() && tried == 1, "the other reader would not make it smaller");
    }

    /// Interlaced H.264 in a transport stream: the sound reader took it for MPEG audio, and the window said it was damaged.
    #[test]
    fn a_film_that_is_refused_is_not_opened_as_sound() {
        let mut tried = Vec::new();
        let refused = open("a.ts", &file("a.ts", &transport_stream()), |reader| {
            tried.push(reader);
            if reader == Reader::Sound { Ok(()) } else { Err(EngineError::Unsupported("interlaced".into())) }
        });
        assert!(matches!(refused, Err(EngineError::Unsupported(why)) if why == "interlaced"));
        assert_eq!(tried, [Reader::Container]);
    }

    /// AC-3, DTS, WMV: no reader knows them, and that is what is said, not that the file could not be read.
    #[test]
    fn a_format_nobody_knows_is_not_a_damaged_file() {
        let kind = |name: &str, bytes: &[u8]| {
            let said = open::<()>(name, &file(name, bytes), |reader| {
                Err(if reader == Reader::Sound { EngineError::Open("end of stream".into()) } else { EngineError::Unsupported("unrecognised".into()) })
            });
            said.expect_err("refused").kind()
        };
        assert_eq!(kind("a.ac3", &[0x0B, 0x77, 1, 2, 3, 4]), ErrorKind::Unsupported);
        assert_eq!(kind("a.flac", b"fLaC\0\0\0\x22"), ErrorKind::Open, "it is one, and it was cut");
        assert_eq!(kind("a.mp3", b""), ErrorKind::Open);
    }
}
