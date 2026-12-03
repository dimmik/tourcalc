//! Reads the archives named on the command line with the Worker's own reader, in small pieces
//! as a download comes, and prints what came out of each: how many files, and each path's
//! length and start. See `../Cargo.toml`.

#[path = "../../worker/src/unpack.rs"]
mod unpack;

fn main() {
    for path in std::env::args().skip(1) {
        let bytes = std::fs::read(&path).unwrap();
        let mut u = unpack::Unpack::default();
        let mut names = Vec::new();
        for chunk in bytes.chunks(777) {
            u.feed(chunk, &mut |p: &str, d: &[u8]| {
                names.push(format!("{} chars, {} bytes, starts {}", p.len(), d.len(), &p[..p.len().min(8)]));
                Ok(())
            })
            .unwrap();
        }
        println!("{path}: finished={} files={}", u.finished(), u.files);
        for n in names {
            println!("  {n}");
        }
    }
}
