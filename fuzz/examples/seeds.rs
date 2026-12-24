//! Writes the packets of a media file's first track of a kind as a seed for the targets that take
//! packets (`av1`, `vpx`, `mpeg12`, `mpeg4`, `aac`, `ac3`, `flac`, `vorbis`):
//!
//! `cargo run --example seeds -- <video|sound> <file.mkv> <seed> [first byte]`

use captare_media::demux::any::Demuxer;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [kind, from, to, rest @ ..] = args.as_slice() else { return Err("usage: seeds <video|sound> <file.mkv> <seed> [first byte]".into()) };
    let mut d = Demuxer::open_known(from.as_ref())?;
    let track = d.tracks().iter().position(|t| if kind == "video" { t.is_video() } else { t.is_audio() }).ok_or("no such track")?;
    let mut out: Vec<u8> = rest.first().map(|b| b.parse()).transpose()?.into_iter().collect();
    let mut put = |p: &[u8]| {
        out.extend(u16::try_from(p.len()).expect("a packet over 64 KB").to_le_bytes());
        out.extend(p);
    };
    put(&d.tracks()[track].extradata);
    while let Some((p, _)) = d.next()? {
        if p.track == track {
            put(&p.data);
        }
    }
    Ok(std::fs::write(to, out)?)
}
