//! Tests of `colour` (and of `hevc::hvcc_from_annexb`, which shares its bit reader) against the
//! reference ffmpeg: files made at test time in temp dirs, the colour values `-vf showinfo`
//! prints for the first decoded frame taken as the truth.

use std::path::Path;

use super::*;
use crate::demux::any::Demuxer;
use crate::filter::reftool::{RefFfmpeg, ffmpeg};
use crate::types::{Packet, Rational, TrackKind};

const SPACES: [&str; 18] = [
    "gbr", "bt709", "unknown", "reserved", "fcc", "bt470bg", "smpte170m", "smpte240m", "ycgco", "bt2020nc", "bt2020c", "smpte2085",
    "chroma-derived-nc", "chroma-derived-c", "ictcp", "ipt-c2", "ycgco-re", "ycgco-ro",
];
const LOCS: [&str; 7] = ["unspecified", "left", "center", "topleft", "top", "bottomleft", "bottom"];

/// What showinfo reports for the first frame of `path`.
fn showinfo(ff: &RefFfmpeg, path: &str) -> Colour {
    let log = ff.run_log(&["-i", path, "-vf", "showinfo", "-frames:v", "1", "-f", "null", "-"]);
    let mut lines = log.lines().skip_while(|l| !(l.contains("Parsed_showinfo") && l.contains(" n:") && l.contains(" cl:")));
    let first = lines.next().unwrap_or_else(|| panic!("no showinfo frame line in:\n{log}"));
    let cl = first.split(" cl:").nth(1).and_then(|s| s.split_whitespace().next()).expect("cl");
    let props = lines.find(|l| l.contains("color_range:")).unwrap_or_else(|| panic!("no colour line in:\n{log}"));
    let field = |k: &str| props.split(k).nth(1).and_then(|s| s.split_whitespace().next()).expect("field").to_string();
    let range = field("color_range:");
    let space = field("color_space:");
    Colour {
        matrix: SPACES.iter().position(|s| *s == space).unwrap_or_else(|| panic!("colour space {space}")) as u8,
        full_range: match range.as_str() {
            "pc" => Some(true),
            "tv" => Some(false),
            "unknown" => None,
            r => panic!("range {r}"),
        },
        chroma_loc: LOCS.iter().position(|s| *s == cl).unwrap_or_else(|| panic!("chroma location {cl}")) as u8,
    }
}

/// The video track, its first keyframe and the container's colour values.
fn read(path: &str) -> (Track, Option<Vec<u8>>, ContainerColour) {
    let mut d = Demuxer::open(Path::new(path)).expect("open").expect("a container read here");
    let vi = d.tracks().iter().position(|t| t.is_video()).expect("a video track");
    let track = d.tracks()[vi].clone();
    let cont = container_colour(&d, vi);
    let mut kf = None;
    while let Some((p, _)) = d.next().expect("packet") {
        if p.track == vi && p.keyframe {
            kf = Some(p.data);
            break;
        }
    }
    (track, kf, cont)
}

/// Checks `path` and records a mismatch in `fails`.
fn check_file(ff: &RefFfmpeg, label: &str, path: &str, fails: &mut Vec<String>) {
    let truth = showinfo(ff, path);
    let (track, kf, cont) = read(path);
    let got = stream_colour_with(&track, kf.as_deref(), &cont, Av1Decoder::Libaom);
    let bare = stream_colour(&track, kf.as_deref());
    eprintln!("{label}: ffmpeg {truth:?}, ours {got:?}, container {cont:?}");
    if got != truth {
        fails.push(format!("{label}: ffmpeg {truth:?}, ours {got:?} (container {cont:?})"));
    }
    // Without container colour, stream_colour alone must match too.
    if cont == ContainerColour::default() && bare != truth {
        fails.push(format!("{label}: stream_colour {bare:?}, ffmpeg {truth:?}"));
    }
    // Every cut of the extradata and keyframe is handled without panicking.
    for n in 0..track.extradata.len() {
        let mut t = track.clone();
        t.extradata.truncate(n);
        stream_colour(&t, None);
    }
    if let Some(k) = &kf {
        for n in (0..k.len().min(400)).chain([k.len()]) {
            stream_colour(&track, Some(&k[..n]));
        }
    }
}

/// Encodes a short test picture with `args` (codec and colour options) into `name`.
fn make(ff: &RefFfmpeg, name: &str, size: &str, args: &[&str]) -> String {
    let out = ff.path(name);
    let src = format!("testsrc2=size={size}:rate=10");
    let mut a = vec!["-f", "lavfi", "-i", &src, "-frames:v", "3"];
    a.extend_from_slice(args);
    a.push(&out);
    ff.run(&a);
    out
}

fn run_cases(ff: &RefFfmpeg, cases: &[(&str, &[&str])], fails: &mut Vec<String>) {
    for (name, args) in cases {
        let p = make(ff, name, "64x48", args);
        check_file(ff, name, &p, fails);
    }
}

fn finish(fails: Vec<String>) {
    assert!(fails.is_empty(), "mismatches:\n{}", fails.join("\n"));
}

const X264: &[&str] = &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-preset", "ultrafast"];

#[test]
fn colour_h264_matches_ffmpeg() {
    let Some(ff) = ffmpeg() else { return };
    let mut fails = Vec::new();
    let bt709: &[&str] = &["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"];
    let mut cases: Vec<(String, Vec<&str>)> = Vec::new();
    for ext in ["mp4", "mkv"] {
        let opts: [(&str, Vec<&str>); 11] = [
            ("untagged", vec![]),
            ("bt709", bt709.to_vec()),
            ("bt709pc", [bt709, &["-color_range", "pc"]].concat()),
            ("bt470bg_pc", vec!["-colorspace", "bt470bg", "-color_range", "pc"]),
            ("smpte170m_tv", vec!["-colorspace", "smpte170m", "-color_primaries", "smpte170m", "-color_trc", "smpte170m", "-color_range", "tv"]),
            ("bt2020nc", vec!["-colorspace", "bt2020nc", "-color_primaries", "bt2020", "-color_trc", "bt2020-10"]),
            ("range_pc_only", vec!["-color_range", "pc"]),
            ("loc_left", vec!["-chroma_sample_location", "left"]),
            ("loc_center", vec!["-chroma_sample_location", "center"]),
            ("loc_topleft_bt709", [bt709, &["-chroma_sample_location", "topleft"]].concat()),
            ("x264params", vec!["-x264-params", "colormatrix=bt470bg:range=pc:chromaloc=2"]),
        ];
        for (n, o) in opts {
            cases.push((format!("h264_{n}.{ext}"), [X264, &o].concat()));
        }
    }
    // A stream with HRD parameters in its VUI, and one with interlaced coding (frame_mbs_only 0).
    cases.push(("h264_hrd.mkv".into(), [X264, &["-x264-params", "nal-hrd=vbr:vbv-maxrate=500:vbv-bufsize=500", "-colorspace", "bt709"]].concat()));
    cases.push(("h264_interlaced.mp4".into(), [X264, &["-flags", "+ildct", "-colorspace", "smpte170m", "-color_range", "tv"]].concat()));
    cases.push(("h264_high444.mkv".into(), vec!["-c:v", "libx264", "-pix_fmt", "yuv444p", "-preset", "ultrafast", "-colorspace", "bt709"]));
    let refs: Vec<(&str, &[&str])> = cases.iter().map(|(n, a)| (n.as_str(), a.as_slice())).collect();
    run_cases(&ff, &refs, &mut fails);
    finish(fails);
}

/// x264 without VUI colour description, remuxed by our muxers into containers that carry
/// colour: the decoder keeps the container's matrix and range, the chroma location stays the
/// SPS's.
#[test]
fn colour_h264_container_values_matches_ffmpeg() {
    use crate::mux::mkv::{MkvOptions, MkvTrackOptions, MkvVideoProps, MkvWriter};
    use crate::mux::mp4::{ColorInfo, Mp4Options, Mp4TrackOptions, Mp4Writer};
    let Some(ff) = ffmpeg() else { return };
    let mut fails = Vec::new();
    let src = make(&ff, "plain.mp4", "64x48", X264);
    let packets = |path: &str| -> (Vec<Track>, Vec<Packet>) {
        let mut d = Demuxer::open(Path::new(path)).unwrap().unwrap();
        let tracks = d.tracks().to_vec();
        let mut ps = Vec::new();
        while let Some((p, _)) = d.next().unwrap() {
            ps.push(p);
        }
        (tracks, ps)
    };
    let (tracks, ps) = packets(&src);
    for (name, color) in [
        ("c_bt709_pc.mp4", ColorInfo { primaries: 1, transfer: 1, matrix: 1, full_range: true }),
        ("c_bt470bg_tv.mp4", ColorInfo { primaries: 5, transfer: 6, matrix: 5, full_range: false }),
        ("c_bt2020nc_pc.mp4", ColorInfo { primaries: 9, transfer: 14, matrix: 9, full_range: true }),
    ] {
        let out = ff.path(name);
        let opts = Mp4Options { tracks: vec![Mp4TrackOptions { color: Some(color), ..Default::default() }], ..Default::default() };
        let mut w = Mp4Writer::create(&out, &tracks, opts).unwrap();
        for p in &ps {
            w.write_packet(p.clone()).unwrap();
        }
        w.finish().unwrap();
        check_file(&ff, name, &out, &mut fails);
    }
    for (name, video) in [
        ("c_bt470bg_pc_center.mkv", MkvVideoProps { color_matrix: Some(5), color_range: Some(2), chroma_siting: Some((2, 2)), ..Default::default() }),
        ("c_smpte170m_tv_topleft.mkv", MkvVideoProps { color_matrix: Some(6), color_range: Some(1), chroma_siting: Some((1, 1)), ..Default::default() }),
        ("c_bt709_only.mkv", MkvVideoProps { color_matrix: Some(1), ..Default::default() }),
    ] {
        let out = ff.path(name);
        let opts = MkvOptions { tracks: vec![MkvTrackOptions { video, ..Default::default() }], ..Default::default() };
        let mut w = MkvWriter::with_options(std::fs::File::create(&out).unwrap(), &tracks, opts).unwrap();
        for p in &ps {
            w.write_packet(p).unwrap();
        }
        w.finish().unwrap();
        check_file(&ff, name, &out, &mut fails);
    }
    finish(fails);
}

const X265: &[&str] = &["-c:v", "libx265", "-pix_fmt", "yuv420p", "-preset", "ultrafast", "-x265-params", "log-level=none"];

fn x265(params: &str) -> Vec<&str> {
    vec!["-c:v", "libx265", "-pix_fmt", "yuv420p", "-preset", "ultrafast", "-x265-params", params]
}

#[test]
fn colour_hevc_matches_ffmpeg() {
    let Some(ff) = ffmpeg() else { return };
    let mut fails = Vec::new();
    let mut cases: Vec<(String, Vec<&str>)> = Vec::new();
    for ext in ["mp4", "mkv"] {
        let opts: [(&str, Vec<&str>); 10] = [
            ("untagged", X265.to_vec()),
            ("bt709", [X265, &["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"]].concat()),
            ("bt470bg_pc", [X265, &["-colorspace", "bt470bg", "-color_range", "pc"]].concat()),
            ("range_pc_only", [X265, &["-color_range", "pc"]].concat()),
            ("loc_topleft", [X265, &["-chroma_sample_location", "topleft"]].concat()),
            ("loc_center", [X265, &["-chroma_sample_location", "center"]].concat()),
            ("vui_bt470bg_full_loc2", x265("log-level=none:colormatrix=bt470bg:range=full:chromaloc=2")),
            ("vui_smpte170m_limited", x265("log-level=none:colormatrix=smpte170m:colorprim=smpte170m:transfer=smpte170m:range=limited")),
            ("vui_bt2020nc", x265("log-level=none:colormatrix=bt2020nc:colorprim=bt2020:transfer=bt2020-10")),
            ("vui_hrd_scaling", x265("log-level=none:hrd=1:vbv-bufsize=500:vbv-maxrate=500:scaling-list=default:colormatrix=bt709:range=full")),
        ];
        for (n, o) in opts {
            cases.push((format!("hevc_{n}.{ext}"), o));
        }
    }
    cases.push(("hevc_444_rgbmatrix.mkv".into(), vec!["-c:v", "libx265", "-pix_fmt", "yuv444p", "-preset", "ultrafast", "-x265-params", "log-level=none:colormatrix=bt709:chromaloc=1"]));
    cases.push(("hevc_10bit_medium.mkv".into(), vec!["-c:v", "libx265", "-pix_fmt", "yuv420p10le", "-preset", "medium", "-x265-params", "log-level=none:colormatrix=bt2020nc:range=limited"]));
    cases.push(("hevc_hev1.mp4".into(), [X265, &["-tag:v", "hev1", "-colorspace", "smpte170m"]].concat()));
    let refs: Vec<(&str, &[&str])> = cases.iter().map(|(n, a)| (n.as_str(), a.as_slice())).collect();
    run_cases(&ff, &refs, &mut fails);
    finish(fails);
}

const VP9: &[&str] = &["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-b:v", "200k"];

#[test]
fn colour_vp9_matches_ffmpeg() {
    let Some(ff) = ffmpeg() else { return };
    let mut fails = Vec::new();
    let mut cases: Vec<(String, Vec<&str>)> = Vec::new();
    for ext in ["webm", "mkv", "mp4"] {
        let opts: [(&str, Vec<&str>); 7] = [
            ("untagged", vec!["-pix_fmt", "yuv420p"]),
            ("bt709_pc", vec!["-pix_fmt", "yuv420p", "-colorspace", "bt709", "-color_range", "pc"]),
            ("bt470bg", vec!["-pix_fmt", "yuv420p", "-colorspace", "bt470bg"]),
            ("smpte170m_tv", vec!["-pix_fmt", "yuv420p", "-colorspace", "smpte170m", "-color_range", "tv"]),
            ("bt2020nc", vec!["-pix_fmt", "yuv420p", "-colorspace", "bt2020nc"]),
            ("loc_center", vec!["-pix_fmt", "yuv420p", "-chroma_sample_location", "center"]),
            ("loc_topleft_bt709", vec!["-pix_fmt", "yuv420p", "-colorspace", "bt709", "-chroma_sample_location", "topleft"]),
        ];
        for (n, o) in opts {
            cases.push((format!("vp9_{n}.{ext}"), [VP9, &o].concat()));
        }
    }
    cases.push(("vp9_444_profile1.mkv".into(), [VP9, &["-pix_fmt", "yuv444p", "-colorspace", "bt709"]].concat()));
    cases.push(("vp9_10bit_profile2.webm".into(), [VP9, &["-pix_fmt", "yuv420p10le", "-colorspace", "bt2020nc", "-color_range", "pc"]].concat()));
    cases.push(("vp9_altref.webm".into(), vec!["-c:v", "libvpx-vp9", "-deadline", "good", "-cpu-used", "8", "-auto-alt-ref", "1", "-lag-in-frames", "16", "-pix_fmt", "yuv420p", "-colorspace", "smpte170m"]));
    let refs: Vec<(&str, &[&str])> = cases.iter().map(|(n, a)| (n.as_str(), a.as_slice())).collect();
    run_cases(&ff, &refs, &mut fails);
    finish(fails);
}

const VP8: &[&str] = &["-c:v", "libvpx", "-deadline", "realtime", "-cpu-used", "8", "-b:v", "200k", "-pix_fmt", "yuv420p"];

#[test]
fn colour_vp8_matches_ffmpeg() {
    let Some(ff) = ffmpeg() else { return };
    let mut fails = Vec::new();
    let mut cases: Vec<(String, Vec<&str>)> = Vec::new();
    // ffmpeg's mp4 muxer refuses VP8.
    for ext in ["webm", "mkv"] {
        let opts: [(&str, Vec<&str>); 5] = [
            ("untagged", vec![]),
            ("bt709_pc", vec!["-colorspace", "bt709", "-color_range", "pc"]),
            ("bt470bg_tv", vec!["-colorspace", "bt470bg", "-color_range", "tv"]),
            ("smpte170m", vec!["-colorspace", "smpte170m"]),
            ("loc_center", vec!["-chroma_sample_location", "center"]),
        ];
        for (n, o) in opts {
            cases.push((format!("vp8_{n}.{ext}"), [VP8, &o].concat()));
        }
    }
    let refs: Vec<(&str, &[&str])> = cases.iter().map(|(n, a)| (n.as_str(), a.as_slice())).collect();
    run_cases(&ff, &refs, &mut fails);
    finish(fails);
}

const AOM: &[&str] = &["-c:v", "libaom-av1", "-cpu-used", "8", "-usage", "realtime", "-b:v", "200k"];

#[test]
fn colour_av1_matches_ffmpeg() {
    let Some(ff) = ffmpeg() else { return };
    let mut fails = Vec::new();
    let mut cases: Vec<(String, Vec<&str>)> = Vec::new();
    for ext in ["mp4", "mkv", "webm"] {
        let opts: [(&str, Vec<&str>); 7] = [
            ("untagged", vec!["-pix_fmt", "yuv420p"]),
            ("bt709", vec!["-pix_fmt", "yuv420p", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"]),
            ("bt470bg_pc", vec!["-pix_fmt", "yuv420p", "-colorspace", "bt470bg", "-color_range", "pc"]),
            ("smpte170m_tv", vec!["-pix_fmt", "yuv420p", "-colorspace", "smpte170m", "-color_range", "tv"]),
            ("bt2020nc", vec!["-pix_fmt", "yuv420p", "-colorspace", "bt2020nc", "-color_primaries", "bt2020", "-color_trc", "smpte2084"]),
            ("loc_left", vec!["-pix_fmt", "yuv420p", "-chroma_sample_location", "left"]),
            ("loc_topleft_bt709", vec!["-pix_fmt", "yuv420p", "-colorspace", "bt709", "-chroma_sample_location", "topleft"]),
        ];
        for (n, o) in opts {
            cases.push((format!("av1_{n}.{ext}"), [AOM, &o].concat()));
        }
    }
    cases.push(("av1_444.mkv".into(), [AOM, &["-pix_fmt", "yuv444p", "-colorspace", "bt709"]].concat()));
    cases.push(("av1_10bit.mp4".into(), [AOM, &["-pix_fmt", "yuv420p10le", "-colorspace", "bt2020nc", "-color_range", "pc"]].concat()));
    let refs: Vec<(&str, &[&str])> = cases.iter().map(|(n, a)| (n.as_str(), a.as_slice())).collect();
    run_cases(&ff, &refs, &mut fails);
    finish(fails);
}

// ---------------------------------------------------------------------------------------------
// Without the reference ffmpeg

/// A bit writer for hand-made parameter sets.
#[derive(Default)]
struct Bw {
    bits: Vec<bool>,
}

impl Bw {
    fn u(&mut self, n: u32, v: u64) -> &mut Self {
        for i in (0..n).rev() {
            self.bits.push((v >> i) & 1 == 1);
        }
        self
    }

    fn ue(&mut self, v: u64) -> &mut Self {
        let x = v + 1;
        let n = 64 - x.leading_zeros();
        self.u(n - 1, 0).u(n, x)
    }

    fn se(&mut self, v: i64) -> &mut Self {
        self.ue(if v > 0 { (2 * v - 1) as u64 } else { (-2 * v) as u64 })
    }

    /// rbsp_trailing_bits, emulation prevention, an Annex B start code before `header`.
    fn nal(&mut self, header: &[u8]) -> Vec<u8> {
        self.bits.push(true);
        while !self.bits.len().is_multiple_of(8) {
            self.bits.push(false);
        }
        let raw: Vec<u8> = self.bits.chunks(8).map(|c| c.iter().fold(0u8, |a, &b| (a << 1) | b as u8)).collect();
        let mut out = vec![0, 0, 0, 1];
        out.extend_from_slice(header);
        let mut zeros = 0;
        for b in raw {
            if zeros >= 2 && b <= 3 {
                out.push(3);
                zeros = 0;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            out.push(b);
        }
        out
    }
}

fn video_track(codec: Codec, extradata: Vec<u8>) -> Track {
    Track {
        codec,
        kind: TrackKind::Video { width: 64, height: 64, frame_rate: None },
        time_base: Rational::new(1, 1000),
        extradata,
        duration: None,
        codec_tag: String::new(),
    }
}

/// An HEVC SPS with scaling lists, short-term RPS sets (one inter-predicted), long-term refs and
/// then the VUI: the VUI values come out right only if everything before is walked exactly.
#[test]
fn colour_hevc_sps_full_walk() {
    let mut w = Bw::default();
    w.u(4, 0).u(3, 0).u(1, 1); // vps id, max_sub_layers_minus1, temporal_id_nesting
    w.u(2, 0).u(1, 0).u(5, 1).u(32, 0x6000_0000).u(4, 0b1001).u(43, 0).u(1, 0).u(8, 93); // PTL
    w.ue(0).ue(1).ue(64).ue(64).u(1, 0).ue(0).ue(0).ue(4); // id, 4:2:0, 64x64, depths, log2_poc 8
    w.u(1, 1).ue(4).ue(0).ue(0); // sub-layer ordering
    w.ue(0).ue(1).ue(0).ue(1).ue(1).ue(1); // cb 3+1, tb 2+1, depths
    w.u(1, 1).u(1, 1); // scaling lists, with data
    for size_id in 0..4 {
        let mut m = 0;
        while m < 6 {
            if size_id == 1 && m == 0 {
                w.u(1, 1);
                for i in 0..64 {
                    w.se(if i == 0 { 8 } else { 1 });
                }
            } else if size_id == 2 && m == 1 {
                w.u(1, 1).se(4);
                for _ in 0..64 {
                    w.se(-1);
                }
            } else if size_id == 3 && m == 3 {
                w.u(1, 0).ue(1); // copy from matrix 0
            } else {
                w.u(1, 0).ue(0);
            }
            m += if size_id == 3 { 3 } else { 1 };
        }
    }
    w.u(1, 1).u(1, 1).u(1, 0); // amp, sao, no pcm
    w.ue(3);
    w.ue(2).ue(1).ue(0).u(1, 1).ue(1).u(1, 1).ue(0).u(1, 1); // set 0: 3 pictures
    w.u(1, 1).u(1, 0).ue(0).u(1, 1).u(1, 0).u(1, 1).u(1, 0).u(1, 0).u(1, 1); // set 1: predicted, 3 used
    w.u(1, 0).ue(1).ue(0).ue(0).u(1, 1); // set 2
    w.u(1, 1).ue(2).u(8, 3).u(1, 1).u(8, 7).u(1, 0); // long-term refs
    w.u(1, 1).u(1, 1); // tmvp, strong intra smoothing
    w.u(1, 1); // VUI
    w.u(1, 0).u(1, 0).u(1, 1).u(3, 5).u(1, 1).u(1, 1).u(8, 9).u(8, 16).u(8, 9).u(1, 1).ue(2).ue(2);
    w.u(3, 0).u(1, 0).u(1, 0).u(1, 0).u(1, 0); // rest of the VUI: nothing
    w.u(1, 0); // no extensions
    let sps = w.nal(&[0x42, 0x01]);
    let t = video_track(Codec::Hevc, sps.clone());
    assert_eq!(stream_colour(&t, None), Colour { matrix: 9, full_range: Some(true), chroma_loc: 3 });
    // A wrong count in the predicted set shifts everything after it.
    let nal = &sps[4..];
    assert!(hevc_sps(nal).is_some());
    for n in 0..sps.len() {
        stream_colour(&video_track(Codec::Hevc, sps[..n].to_vec()), None);
    }
}

/// An H.264 SPS with scaling matrices and NAL HRD in the VUI.
#[test]
fn colour_h264_sps_full_walk() {
    let mut w = Bw::default();
    w.u(8, 100).u(8, 0).u(8, 31).ue(0); // High, level 3.1, id 0
    w.ue(1).ue(0).ue(0).u(1, 0).u(1, 1); // 4:2:0 8-bit, scaling matrices present
    for i in 0..8 {
        if i == 1 || i == 6 {
            w.u(1, 1);
            for _ in 0..if i < 6 { 16 } else { 64 } {
                w.se(3);
            }
        } else {
            w.u(1, 0);
        }
    }
    w.ue(0).ue(0).ue(2).ue(3).u(1, 0).ue(3).ue(2).u(1, 1).u(1, 1).u(1, 0); // frame num, poc, refs, 64x48
    w.u(1, 1); // VUI
    w.u(1, 1).u(8, 255).u(16, 1).u(16, 1).u(1, 0); // SAR, no overscan
    w.u(1, 1).u(3, 5).u(1, 0).u(1, 1).u(8, 6).u(8, 6).u(8, 6); // tv, smpte170m
    w.u(1, 1).ue(1).ue(1); // chroma loc 1: center
    w.u(1, 1).u(32, 1).u(32, 50).u(1, 1); // timing
    w.u(1, 1).ue(0).u(4, 0).u(4, 0).ue(999).ue(999).u(1, 0).u(5, 23).u(5, 23).u(5, 23).u(5, 24); // NAL HRD
    w.u(1, 0).u(1, 0).u(1, 0); // no VCL HRD, low delay, pic struct
    w.u(1, 1).u(1, 1).ue(0).ue(0).ue(16).ue(16).ue(0).ue(1); // bitstream restriction
    let sps = w.nal(&[0x67]);
    let t = video_track(Codec::H264, sps.clone());
    let c = Colour { matrix: 6, full_range: Some(false), chroma_loc: 2 };
    assert_eq!(stream_colour(&t, None), c);
    // The container's matrix does not override a signalled one.
    let cont = ContainerColour { matrix: Some(1), full_range: Some(true), chroma_loc: Some(3) };
    assert_eq!(stream_colour_with(&t, None, &cont, Av1Decoder::Libaom), c);
}

#[test]
fn colour_malformed_input_is_unspecified() {
    for codec in [Codec::H264, Codec::Hevc, Codec::Vp8, Codec::Vp9, Codec::Av1, Codec::Aac] {
        assert_eq!(stream_colour(&video_track(codec, Vec::new()), None), Colour::UNSPECIFIED);
        let mut seed = 0x1234_5678u32;
        for len in 0..300usize {
            let data: Vec<u8> = (0..len)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 24) as u8
                })
                .collect();
            stream_colour(&video_track(codec, data.clone()), Some(&data));
            let mut avcc = vec![1, 0x64, 0, 0x1f, 0xff, 0xe1];
            avcc.extend_from_slice(&data);
            stream_colour(&video_track(codec, avcc), None);
            let mut hvcc = vec![1u8; 22];
            hvcc.push(3);
            hvcc.extend_from_slice(&data);
            stream_colour(&video_track(codec, hvcc.clone()), Some(&hvcc));
            let mut av1c = vec![0x81, 0, 0, 0];
            av1c.extend_from_slice(&data);
            stream_colour(&video_track(codec, av1c.clone()), Some(&av1c));
        }
    }
    // A VP9 superframe index pointing past the end, a VP8 header size past the end.
    stream_colour(&video_track(Codec::Vp9, Vec::new()), Some(&[0x82, 0x49, 0x83, 0x42, 0xc9, 0xff, 0xff, 0xff, 0xff, 0xc9]));
    let vp8 = [0xf0, 0xff, 0xff, 0x9d, 0x01, 0x2a, 0, 0, 0, 0, 0];
    assert_eq!(stream_colour(&video_track(Codec::Vp8, Vec::new()), Some(&vp8)), Colour::UNSPECIFIED);
}

#[test]
fn colour_av1_decoders_differ_in_chroma_location() {
    // A sequence header OBU: profile 0, reduced still picture, 4:2:0 with colocated chroma.
    let mut w = Bw::default();
    w.u(3, 0).u(1, 1).u(1, 1).u(5, 8); // profile, still, reduced, level
    w.u(4, 7).u(4, 7).u(8, 63).u(8, 63); // frame size bits and sizes
    w.u(3, 0).u(3, 0); // superblock / filters, superres / cdef / restoration
    w.u(1, 0).u(1, 0).u(1, 1).u(8, 1).u(8, 1).u(8, 1).u(1, 0).u(2, 2).u(1, 0); // colour config
    w.bits.push(true);
    while !w.bits.len().is_multiple_of(8) {
        w.bits.push(false);
    }
    let payload: Vec<u8> = w.bits.chunks(8).map(|c| c.iter().fold(0u8, |a, &b| (a << 1) | b as u8)).collect();
    let mut av1c = vec![0x81, 0, 0, 0, 0x0a, payload.len() as u8];
    av1c.extend_from_slice(&payload);
    let t = video_track(Codec::Av1, av1c);
    let cont = ContainerColour::default();
    assert_eq!(stream_colour_with(&t, None, &cont, Av1Decoder::Libaom), Colour { matrix: 1, full_range: Some(false), chroma_loc: 0 });
    assert_eq!(stream_colour_with(&t, None, &cont, Av1Decoder::Libdav1d), Colour { matrix: 1, full_range: Some(false), chroma_loc: 3 });
}

// ---------------------------------------------------------------------------------------------
// hvcC from Annex B (crate::hevc), byte for byte against what ffmpeg's muxers write

/// The payload of the first box `name` inside `data` (searching every box level).
fn find_box<'a>(data: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    let pos = data.windows(4).position(|w| w == name)?;
    let size = u32::from_be_bytes(data.get(pos - 4..pos)?.try_into().ok()?) as usize;
    data.get(pos + 4..pos - 4 + size)
}

/// The Matroska CodecPrivate of the first track.
fn codec_private(path: &str) -> Vec<u8> {
    let d = Demuxer::open(Path::new(path)).unwrap().unwrap();
    d.tracks()[0].extradata.clone()
}

#[test]
fn colour_hvcc_from_annexb_matches_ffmpeg() {
    let Some(ff) = ffmpeg() else { return };
    let mut fails = Vec::new();
    let cases: [(&str, &str, &str, &str); 6] = [
        ("veryfast", "64x48", "yuv420p", "log-level=none"),
        ("medium", "64x48", "yuv420p", "log-level=none"),
        ("veryfast", "98x62", "yuv420p", "log-level=none"),
        ("medium", "130x66", "yuv420p", "log-level=none:hrd=1:vbv-bufsize=500:vbv-maxrate=500:colormatrix=bt709"),
        ("veryfast", "66x34", "yuv420p", "log-level=none:wpp=0:info=0"),
        ("medium", "64x64", "yuv420p", "log-level=none:info=1:scaling-list=default:chromaloc=2:range=full"),
    ];
    for (i, (preset, size, pix, params)) in cases.iter().enumerate() {
        let enc: Vec<&str> = vec!["-c:v", "libx265", "-preset", preset, "-pix_fmt", pix, "-x265-params", params];
        // The encoder's global header (what the muxers get as extradata), put in front of the first
        // keyframe by dump_extra.
        let raw = make(&ff, &format!("hvcc{i}.hevc"), size, &[&enc[..], &["-flags", "+global_header", "-bsf:v", "dump_extra=freq=keyframe", "-f", "hevc"]].concat());
        let mp4 = make(&ff, &format!("hvcc{i}.mp4"), size, &[&enc[..], &["-tag:v", "hvc1"]].concat());
        let mkv = make(&ff, &format!("hvcc{i}.mkv"), size, &enc);
        let bytes = std::fs::read(&raw).unwrap();
        let nals = annexb_nals(&bytes);
        let mut header = Vec::new();
        for n in nals {
            if (n[0] >> 1) & 0x3f < 32 {
                break;
            }
            // Buffering period / picture timing SEI belong to the keyframe, not the header.
            if (n[0] >> 1) & 0x3f == 39 && matches!(n.get(2), Some(0 | 1)) {
                continue;
            }
            header.extend_from_slice(&[0, 0, 0, 1]);
            header.extend_from_slice(n);
        }
        let mp4_bytes = std::fs::read(&mp4).unwrap();
        let want_mp4 = find_box(&mp4_bytes, b"hvcC").expect("hvcC box").to_vec();
        let want_mkv = codec_private(&mkv);
        let got_mp4 = crate::hevc::hvcc_from_annexb(&header, true).unwrap();
        let got_mkv = crate::hevc::hvcc_from_annexb(&header, false).unwrap();
        eprintln!("case {i} ({preset} {size}): hvcC {} bytes, CodecPrivate {} bytes", want_mp4.len(), want_mkv.len());
        if got_mp4 != want_mp4 {
            fails.push(format!("case {i} mp4:\n ours   {got_mp4:02x?}\n ffmpeg {want_mp4:02x?}"));
        }
        if got_mkv != want_mkv {
            fails.push(format!("case {i} mkv:\n ours   {got_mkv:02x?}\n ffmpeg {want_mkv:02x?}"));
        }
        for n in 0..header.len() {
            let _ = crate::hevc::hvcc_from_annexb(&header[..n], true);
            let _ = crate::hevc::hvcc_from_annexb(&header[..n], false);
        }
    }
    assert!(crate::hevc::hvcc_from_annexb(&[0, 0, 1, 0x40], true).is_err());
    assert!(crate::hevc::hvcc_from_annexb(&[9, 9, 9, 9, 9, 9, 9], true).is_err());
    finish(fails);
}
