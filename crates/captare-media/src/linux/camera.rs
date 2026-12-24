//! Webcams through Video4Linux and GStreamer: their names, and their pictures as BGRA.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use super::capture::Pipe;
use super::gst::{SECOND, gst};
use crate::camera::{Camera, Sink, packed};

/// The cameras under `sys` (/sys/class/video4linux), known by their links in `by_id`, which
/// stay the same when a camera is plugged in elsewhere, or else as /dev/videoN. No camera is
/// opened for this.
fn found(sys: &Path, by_id: &Path) -> Vec<Camera> {
    let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_default().trim().to_string();
    let links: Vec<_> = std::fs::read_dir(by_id).into_iter().flatten().flatten().filter_map(|e| Some((std::fs::read_link(e.path()).ok()?.file_name()?.to_owned(), e.path()))).collect();
    let mut all: Vec<(u32, Camera)> = std::fs::read_dir(sys)
        .into_iter()
        .flatten()
        .flatten()
        // A camera's further devices only have data about its pictures.
        .filter(|e| read(&e.path().join("index")) == "0")
        .filter_map(|e| {
            let node = e.file_name();
            let n = node.to_str()?.strip_prefix("video")?.parse().ok()?;
            let id = links.iter().find(|l| l.0 == node).map_or_else(|| Path::new("/dev").join(&node), |l| l.1.clone());
            Some((n, Camera { id: id.to_str()?.to_string(), name: read(&e.path().join("name")) }))
        })
        .collect();
    all.sort_by_key(|c| c.0);
    all.into_iter().map(|c| c.1).collect()
}

pub fn list() -> Result<Vec<Camera>> {
    Ok(found(Path::new("/sys/class/video4linux"), Path::new("/dev/v4l/by-id")))
}

/// Pictures of the camera `id` (empty: the first) about `width` wide, until `sink` ends it.
pub fn run(id: &str, width: u32, sink: &mut Sink) -> Result<()> {
    let all = list()?;
    let camera = if id.is_empty() { all.first() } else { all.iter().find(|c| c.id == id) }.context("the camera was not found")?;
    if camera.id.contains(['"', '\\']) {
        bail!("the camera's name can't be used: {}", camera.id);
    }
    let size = format!("width=(int)[{width},{}],framerate=(fraction)[15/1,60/1]", width.saturating_mul(2));
    // A size near what is shown, or else what the camera likes best, made smaller.
    let wanted = format!("capsfilter caps=\"video/x-raw,{size};image/jpeg,{size}\" ! ");
    let start = |filter: &str| {
        Pipe::start(&format!(
            "v4l2src device=\"{}\" ! {filter}decodebin ! videoconvert ! videoscale ! video/x-raw,format=BGRA,width=(int)[1,{}],pixel-aspect-ratio=1/1 ! appsink name=sink sync=false max-buffers=1 drop=true",
            camera.id,
            width.saturating_mul(2)
        ))
    };
    let first = |p: &Pipe| -> Result<()> {
        let until = Instant::now() + Duration::from_secs(10);
        while p.pull(SECOND / 4, |_, _| Ok(()))?.is_none() {
            if Instant::now() > until {
                bail!("the camera gives no pictures");
            }
        }
        Ok(())
    };
    let open = |filter: &str| start(filter).and_then(|p| first(&p).map(|_| p));
    let pipe = open(&wanted).or_else(|_| open("")).with_context(|| format!("{} can't be opened", camera.name))?;
    let g = gst()?;
    let mut last = Instant::now();
    loop {
        let more = pipe.pull(SECOND / 4, |data, caps| {
            let (mut w, mut h) = (0, 0);
            // SAFETY: the sample's caps, with two numbers to write to.
            unsafe {
                let s = (g.gst_caps_get_structure)(caps, 0);
                (g.gst_structure_get_int)(s, c"width".as_ptr(), &mut w);
                (g.gst_structure_get_int)(s, c"height".as_ptr(), &mut h);
            }
            let Some(stride) = (w > 0 && h > 0).then_some(w.checked_mul(4)).flatten() else {
                return Ok(true);
            };
            match packed(data, w as u32, h as u32, stride) {
                Some(px) => sink(w as u32, h as u32, &px),
                None => Ok(true),
            }
        })?;
        match more {
            Some(true) => last = Instant::now(),
            Some(false) => return Ok(()),
            None if last.elapsed() > Duration::from_secs(10) => bail!("the camera went away"),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cameras_are_found_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let (sys, ids) = (dir.path().join("sys"), dir.path().join("ids"));
        std::fs::create_dir_all(&ids).unwrap();
        for (node, index, name) in [("video10", "0\n", "Second\n"), ("video0", "0\n", "First\n"), ("video1", "1\n", "First\n")] {
            std::fs::create_dir_all(sys.join(node)).unwrap();
            std::fs::write(sys.join(node).join("index"), index).unwrap();
            std::fs::write(sys.join(node).join("name"), name).unwrap();
        }
        let link = ids.join("usb-first");
        std::os::unix::fs::symlink("../../video0", &link).unwrap();
        let c = |id: &str, name: &str| Camera { id: id.into(), name: name.into() };
        assert_eq!(found(&sys, &ids), [c(link.to_str().unwrap(), "First"), c("/dev/video10", "Second")]);
        assert_eq!(found(&dir.path().join("none"), &ids), []);
    }
}
