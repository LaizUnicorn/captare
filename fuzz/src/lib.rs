//! What each fuzz target does with its input. The targets in `fuzz_targets` only call these.
//!
//! A target must give a picture, some sound, a text or an error for any input. A panic, a hang,
//! memory without bounds or (in the C and C++ libraries) an access outside of it is a bug.

use std::cell::RefCell;
use std::fs::File;
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};

use captare_codecs::{dav1d, de265, vpx};
use captare_media::audio;
use captare_media::demux::any::Demuxer;
use captare_media::demux::es;
use captare_media::fuzzing as media;
use captare_upload::{sxcu, syntax};

/// Packets one input may hold: more only make a run slow.
const PACKETS: usize = 200;

/// The input as packets: each a 16-bit little-endian length and its bytes, the last maybe cut
/// short. The first is the header the container has for the decoder. (`examples/seeds.rs` writes
/// them from a media file.)
fn packets(mut d: &[u8]) -> (&[u8], Vec<&[u8]>) {
    let mut v = Vec::new();
    while let [a, b, rest @ ..] = d {
        let (p, more) = rest.split_at(usize::from(u16::from_le_bytes([*a, *b])).min(rest.len()));
        v.push(p);
        d = more;
        if v.len() > PACKETS {
            break;
        }
    }
    if v.is_empty() { (&[], v) } else { (v.remove(0), v) }
}

/// Runs `f` with a file that has `data`. The file is in memory, and gone with the process.
fn with_file(data: &[u8], f: impl FnOnce(&Path)) {
    thread_local!(static FILE: RefCell<Option<(File, PathBuf)>> = const { RefCell::new(None) });
    FILE.with_borrow_mut(|slot| {
        let (file, path) = slot.get_or_insert_with(|| {
            use std::os::fd::AsRawFd;
            let name = format!("/dev/shm/captare-fuzz-{}", std::process::id());
            let file = File::options().read(true).write(true).create_new(true).open(&name).expect("a file in /dev/shm");
            std::fs::remove_file(&name).expect("the file just made");
            let path = PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
            (file, path)
        });
        file.set_len(0).and_then(|()| file.rewind()).and_then(|()| file.write_all(data)).expect("writing the input");
        f(path);
    });
}

/// libde265 with Captare's patch and threads. The input is a plain HEVC stream (Annex B).
pub fn hevc(data: &[u8]) {
    let nals = captare_media::annexb_nals(data);
    let Ok(mut d) = de265::Decoder::new() else { return };
    // The parameter sets, as from a file's header; then a unit at a time.
    let sets = nals.iter().take_while(|n| n.first().is_some_and(|b| b >> 1 & 0x3f >= 32)).count();
    let _ = d.headers(nals[..sets].iter().copied());
    let mut out = Vec::new();
    for (i, n) in nals[sets..].iter().take(PACKETS).enumerate() {
        let _ = d.decode([*n], i as i64, &mut out);
        out.clear();
    }
    let _ = d.finish(&mut out);
    // As after a seek.
    if d.reset().is_ok() {
        let _ = d.decode(nals.iter().take(8).copied(), 0, &mut out);
    }
}

pub fn av1(data: &[u8]) {
    let (header, list) = packets(data);
    let Ok(mut d) = dav1d::Decoder::new() else { return };
    let mut out = Vec::new();
    // av1C: four bytes, then the headers.
    let _ = d.decode(header.get(4..).unwrap_or_default(), 0, &mut out);
    for (i, p) in list.iter().enumerate() {
        let _ = d.decode(p, i as i64, &mut out);
        out.clear();
    }
    let _ = d.finish(&mut out);
}

/// VP8 when the first byte is even, else VP9.
pub fn vpx(data: &[u8]) {
    let [kind, data @ ..] = data else { return };
    let Ok(mut d) = vpx::Decoder::new(if kind % 2 == 0 { vpx::Codec::Vp8 } else { vpx::Codec::Vp9 }) else { return };
    for (i, p) in packets(data).1.iter().enumerate() {
        let _ = d.decode(p, i as i64);
    }
}

/// MP4, MOV, Matroska and WebM.
pub fn demux(data: &[u8]) {
    with_file(data, |path| {
        let Ok(Some(mut d)) = Demuxer::open(path) else { return };
        let _ = d.duration();
        for i in 0..d.tracks().len().min(8) {
            let _ = d.start_time(i);
            let _ = d.guessed_rate(i);
            let _ = d.parts(i);
            let _ = d.start_of(i, 0);
        }
        // Every packet has at least a byte in a table or a block of the file, or is one of a
        // repeated run, which is bounded.
        while let Ok(Some(_)) = d.next() {
            let _ = d.last_packet();
        }
        for at in [0.7, 0.0, 1e9, -1.0] {
            let _ = d.seek(at);
            let _ = d.next();
        }
    });
}

/// MPEG streams, AVI, FLV, Ogg and bare sound files.
pub fn streams(data: &[u8]) {
    with_file(data, |path| {
        let _ = es::video_start(path);
        let _ = es::sound_codec(path);
        let _ = es::declares_video(path);
        for f in [es::Frames::open(path), es::Frames::open_video(path), es::Frames::open_flv_video(path)] {
            let Ok(Some(mut f)) = f else { continue };
            while let Ok(Some(_)) = f.next() {}
            for at in [0.8, 0.0, 1e9] {
                let _ = f.seek(at);
                let _ = f.next();
            }
        }
        if let Ok(Some(mut v)) = captare_media::demux::mpeg_video::MpegVideo::open(path) {
            while let Ok(Some(_)) = v.next() {}
            let _ = v.seek(0.5);
            let _ = v.next();
        }
    });
}

/// A file's pictures, the way the player gets them.
pub fn pictures(data: &[u8]) {
    with_file(data, media::pictures);
}

/// A file's sound, the way the player gets it.
pub fn sound(data: &[u8]) {
    with_file(data, media::sound);
}

/// MPEG-1 when the first byte is even, else MPEG-2.
pub fn mpeg12(data: &[u8]) {
    let [kind, data @ ..] = data else { return };
    let (header, list) = packets(data);
    media::video(if kind % 2 == 0 { "mpeg1video" } else { "mpeg2video" }, "", header, &list);
}

/// MPEG-4 Part 2. The first byte chooses the encoder's name, which some workarounds go by.
pub fn mpeg4(data: &[u8]) {
    let [kind, data @ ..] = data else { return };
    let (header, list) = packets(data);
    media::video("mpeg4", ["mp4v", "XVID", "DX50", "DIVX"][usize::from(kind % 4)], header, &list);
}

/// The header is an AudioSpecificConfig.
pub fn aac(data: &[u8]) {
    let (header, list) = packets(data);
    let Ok(mut d) = audio::aac::dec::AacDecoder::new(header) else { return };
    for p in list {
        let _ = d.decode(p);
    }
    d.flush();
}

pub fn ac3(data: &[u8]) {
    let mut d = audio::ac3::Ac3Decoder::new();
    for p in packets(data).1 {
        let _ = audio::ac3::packet_samples(p);
        let _ = d.decode(p);
    }
    d.flush();
}

/// The header is the `fLaC` one, or its STREAMINFO.
pub fn flac(data: &[u8]) {
    let (header, list) = packets(data);
    let Ok(mut d) = audio::flac::Decoder::new(header) else { return };
    for p in list {
        let _ = d.samples(p);
        let _ = d.decode(p);
    }
}

/// The header is the three of Vorbis, as Matroska packs them.
pub fn vorbis(data: &[u8]) {
    let (header, list) = packets(data);
    let Some(h) = audio::vorbis::headers(header) else { return };
    let mut sizes = audio::vorbis::Sizes::new(h);
    let Ok(mut d) = audio::vorbis::dec::Decoder::new(h) else { return };
    for p in list {
        if let Some(s) = &mut sizes {
            let _ = s.packet(p);
        }
        let _ = d.decode(p);
    }
    d.flush();
}

pub fn jpeg2000(data: &[u8]) {
    let _ = captare_media::jpeg2000::decode(data, 1 << 20);
}

/// The boxes of a HEIC or AVIF picture that say how its colors are meant.
pub fn heif(data: &[u8]) {
    media::heif(data);
}

pub fn sxcu(data: &[u8]) {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let Ok(u) = sxcu::parse(text) else { return };
    let _ = u.to_sharex();
    let _ = u.render_data(Some("some \"text\""), "shot 1.png");
    let _ = (u.id(), u.body_type(), u.method(), u.destination_kinds(), sxcu::sharex_issues(&u));
    let ctx = syntax::Ctx { response: Some(r#"{"a":["b"]}"#), filename: Some("shot 1.png"), input: Some("x"), ..Default::default() };
    for (_, field) in u.syntax_fields() {
        let _ = syntax::eval(field, &ctx);
    }
    // What Captare writes it must read again.
    sxcu::parse(&sxcu::export(&u)).expect("an exported uploader can't be read");
}

/// The input's text in two parts, split at the first zero byte.
fn two(data: &[u8]) -> Option<(&str, &str)> {
    let text = std::str::from_utf8(data).ok()?;
    Some(text.split_once('\0').unwrap_or((text, "")))
}

/// A template, then the server's reply.
pub fn syntax(data: &[u8]) {
    let Some((template, reply)) = two(data) else { return };
    let headers = [("Location".to_string(), reply.chars().take(200).collect())];
    let ctx = syntax::Ctx { response: Some(reply), response_url: Some("https://example.com/up"), headers: &headers, filename: Some("shot 1.png"), input: Some("a b"), output_url: Some("https://example.com/1.png"), url_encode: true, interact: None };
    let _ = syntax::eval(template, &ctx);
    let _ = syntax::sharex_differences(template);
    let _ = syntax::convert_legacy(template, &["(.+)".to_string()]);
    // Escaped text means itself.
    let plain = syntax::Ctx::default();
    if template.len() < 10_000 {
        assert_eq!(syntax::eval(&syntax::escape_literal(template), &plain).expect("escaped text"), template);
    }
}

/// A path, then the JSON.
pub fn json_path(data: &[u8]) {
    let Some((path, reply)) = two(data) else { return };
    let _ = syntax::json_path(reply, path);
}

/// A path, then the XML.
pub fn xml_path(data: &[u8]) {
    let Some((path, reply)) = two(data) else { return };
    let _ = syntax::xml_path(reply, path);
}

/// Folder listings of S3, WebDAV and Azure.
pub fn xml_listing(data: &[u8]) {
    let Ok(text) = std::str::from_utf8(data) else { return };
    captare_upload::fuzzing::xml_listing(text);
}
