//! The branch's archive (`.tar.gz`), unpacked as it downloads: a file at a time is handed on,
//! and only what is not a whole file yet is held. Read whole, prod's archive - tens of MB
//! packed, and the same again unpacked - would not fit in the 128 MB an isolate has.

use miniz_oxide::inflate::stream::{inflate, InflateState};
use miniz_oxide::{DataFormat, MZError, MZFlush, MZStatus};

pub struct Unpack {
    /// The gzip header, while it is not whole yet; `None` once it is past.
    header: Option<Vec<u8>>,
    state: Box<InflateState>,
    out: Vec<u8>,
    /// Unpacked, not yet a whole file.
    tar: Vec<u8>,
    done: bool,
    pub files: usize,
}

impl Default for Unpack {
    fn default() -> Self {
        Unpack {
            header: Some(Vec::new()),
            state: InflateState::new_boxed(DataFormat::Raw),
            out: vec![0; 64 << 10],
            tar: Vec::new(),
            done: false,
            files: 0,
        }
    }
}

type File<'a> = dyn FnMut(&str, &[u8]) -> Result<(), String> + 'a;

impl Unpack {
    /// The next piece of the download; `file(path, contents)` for every file it completes -
    /// the path without its first directory (the one GitHub names after the commit).
    pub fn feed(&mut self, mut chunk: &[u8], file: &mut File) -> Result<(), String> {
        if let Some(h) = &mut self.header {
            h.extend_from_slice(chunk);
            let Some(len) = gzip_header(h)? else { return Ok(()) };
            let rest = h.split_off(len);
            self.header = None;
            return self.inflate(&rest, file);
        }
        if self.done {
            chunk = &[];
        }
        self.inflate(chunk, file)
    }

    /// The archive ended as it should: the deflate stream closed.
    pub fn finished(&self) -> bool {
        self.done
    }

    fn inflate(&mut self, mut input: &[u8], file: &mut File) -> Result<(), String> {
        while !self.done {
            let r = inflate(&mut self.state, input, &mut self.out, MZFlush::None);
            input = &input[r.bytes_consumed..];
            self.tar.extend_from_slice(&self.out[..r.bytes_written]);
            match r.status {
                Ok(MZStatus::StreamEnd) => self.done = true,
                Ok(_) | Err(MZError::Buf) => {}
                Err(e) => return Err(format!("the archive does not inflate: {e:?}")),
            }
            self.files_so_far(file)?;
            // More only when there is input left or the output was full.
            if input.is_empty() && r.bytes_written < self.out.len() {
                break;
            }
            if r.bytes_consumed == 0 && r.bytes_written == 0 {
                break;
            }
        }
        Ok(())
    }

    fn files_so_far(&mut self, file: &mut File) -> Result<(), String> {
        let mut at = 0;
        while self.tar.len() - at >= 512 {
            let head = &self.tar[at..at + 512];
            if head.iter().all(|b| *b == 0) {
                at += 512;
                continue;
            }
            let text = |r: std::ops::Range<usize>| String::from_utf8_lossy(&head[r]).trim_end_matches('\0').to_owned();
            let size = usize::from_str_radix(text(124..136).trim(), 8).unwrap_or(0);
            let whole = 512 + size.div_ceil(512) * 512;
            if self.tar.len() - at < whole {
                break;
            }
            let kind = head[156];
            if kind == b'0' || kind == 0 {
                let prefix = text(345..500);
                let name = if prefix.is_empty() { text(0..100) } else { format!("{prefix}/{}", text(0..100)) };
                if let Some((_, path)) = name.split_once('/') {
                    self.files += 1;
                    file(path, &self.tar[at + 512..at + 512 + size])?;
                }
            }
            at += whole;
        }
        self.tar.drain(..at);
        Ok(())
    }
}

/// The gzip header's length, once `h` holds all of it.
fn gzip_header(h: &[u8]) -> Result<Option<usize>, String> {
    if h.len() < 10 {
        return Ok(None);
    }
    if h[0] != 0x1f || h[1] != 0x8b || h[2] != 8 {
        return Err("the archive is not gzip".into());
    }
    let flags = h[3];
    let mut at = 10;
    if flags & 4 != 0 {
        if h.len() < at + 2 {
            return Ok(None);
        }
        at += 2 + u16::from_le_bytes([h[at], h[at + 1]]) as usize;
    }
    for bit in [8u8, 16] {
        if flags & bit != 0 {
            match h.get(at..).and_then(|r| r.iter().position(|b| *b == 0)) {
                Some(end) => at += end + 1,
                None => return Ok(None),
            }
        }
    }
    if flags & 2 != 0 {
        at += 2;
    }
    Ok(if h.len() >= at { Some(at) } else { None })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tar of `files`, gzipped - as GitHub's archive is laid out: everything under one
    /// directory.
    fn archive(files: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut tar = Vec::new();
        for (name, body) in files {
            let mut head = [0u8; 512];
            let full = format!("repo-abc/{name}");
            head[..full.len()].copy_from_slice(full.as_bytes());
            let size = format!("{:011o}\0", body.len());
            head[124..136].copy_from_slice(size.as_bytes());
            head[156] = b'0';
            tar.extend_from_slice(&head);
            tar.extend_from_slice(body);
            tar.resize(tar.len().div_ceil(512) * 512, 0);
        }
        tar.extend_from_slice(&[0u8; 1024]);
        let mut gz = vec![0x1f, 0x8b, 8, 8, 0, 0, 0, 0, 0, 3];
        gz.extend_from_slice(b"name.tar\0");
        gz.extend_from_slice(&miniz_oxide::deflate::compress_to_vec(&tar, 6));
        gz.extend_from_slice(&[0u8; 8]);
        gz
    }

    #[test]
    fn hands_on_every_file_however_the_download_is_cut() {
        let big: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let files = vec![("t/one", b"first".to_vec()), ("v/a/b", big.clone()), ("t/two", Vec::new()), ("t/three", b"last".to_vec())];
        let gz = archive(&files);
        for cut in [1, 7, 512, 4096, gz.len()] {
            let mut got: Vec<(String, Vec<u8>)> = Vec::new();
            let mut u = Unpack::default();
            for piece in gz.chunks(cut) {
                u.feed(piece, &mut |p, b| {
                    got.push((p.to_owned(), b.to_vec()));
                    Ok(())
                })
                .unwrap();
            }
            assert!(u.finished(), "cut {cut}");
            let want: Vec<(String, Vec<u8>)> = files.iter().map(|(n, b)| (n.to_string(), b.clone())).collect();
            assert_eq!(got, want, "cut {cut}");
        }
    }

    #[test]
    fn not_gzip_is_an_error() {
        let mut u = Unpack::default();
        assert!(u.feed(b"PK\x03\x04 a zip, not a tar.gz", &mut |_, _| Ok(())).is_err());
    }
}
