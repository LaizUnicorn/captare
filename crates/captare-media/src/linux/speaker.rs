//! Plays sound on the default output, through GStreamer (PulseAudio, or PipeWire in its place).

use std::ffi::c_uint;
use std::io::{Error, Result as IoResult, Write};
use std::time::Duration;

use anyhow::{Result, bail};

use super::gst::*;

const RATE: u64 = 48_000;
/// Two channels of 16 bits.
const ALIGN: u64 = 4;
/// The most sound handed over ahead of its time: 0.3 s.
const AHEAD: u64 = RATE * ALIGN * 3 / 10;

/// An open output taking 48 kHz stereo s16le.
pub struct Speaker {
    g: &'static Gst,
    pipeline: Ptr,
    src: Ptr,
    /// What is left of a sample cut in two by a write.
    rest: Vec<u8>,
    /// Samples handed over.
    given: u64,
}

impl Speaker {
    pub fn open() -> Result<Speaker> {
        let g = gst()?;
        match ["autoaudiosink", "pulsesink", "pipewiresink", "alsasink"].into_iter().find(|s| has_element(g, s)) {
            Some(sink) => Speaker::to(g, sink),
            None => bail!("GStreamer has no sound output (its \"good\" plugins are not installed)"),
        }
    }

    fn to(g: &'static Gst, sink: &str) -> Result<Speaker> {
        let desc = format!("appsrc name=src format=time caps=audio/x-raw,format=S16LE,layout=interleaved,rate={RATE},channels=2 ! audioconvert ! audioresample ! {sink}");
        // SAFETY: the pipeline and its appsrc are released in `drop`, the error by `error_text`.
        unsafe {
            let mut err = std::ptr::null_mut();
            let pipeline = (g.gst_parse_launch)(cstr(&desc).as_ptr(), &mut err);
            if pipeline.is_null() || !err.is_null() {
                if !pipeline.is_null() {
                    (g.gst_object_unref)(pipeline);
                }
                bail!("no sound output: {}", error_text(g, err));
            }
            let src = (g.gst_bin_get_by_name)(pipeline, c"src".as_ptr());
            let s = Speaker { g, pipeline, src, rest: Vec::new(), given: 0 };
            if src.is_null() || (g.gst_element_set_state)(pipeline, STATE_PLAYING) == STATE_CHANGE_FAILURE {
                bail!("no sound output: {}", s.error().unwrap_or_else(|| "it can't be opened".into()));
            }
            Ok(s)
        }
    }

    fn error(&self) -> Option<String> {
        // SAFETY: a valid pipeline.
        unsafe { bus_error(self.g, self.pipeline, 0) }
    }

    /// Wait until everything given has been heard.
    pub fn finish(self) -> Result<()> {
        // SAFETY: a valid pipeline and appsrc; the bus and the message are released.
        unsafe {
            (self.g.gst_app_src_end_of_stream)(self.src);
            let bus = (self.g.gst_element_get_bus)(self.pipeline);
            let msg = (self.g.gst_bus_timed_pop_filtered)(bus, 5 * SECOND, MESSAGE_EOS as c_uint | MESSAGE_ERROR as c_uint);
            if !msg.is_null() {
                (self.g.gst_mini_object_unref)(msg);
            }
            (self.g.gst_object_unref)(bus);
        }
        Ok(())
    }
}

impl Write for Speaker {
    fn write(&mut self, data: &[u8]) -> IoResult<usize> {
        // SAFETY: a valid appsrc.
        while unsafe { (self.g.gst_app_src_get_current_level_bytes)(self.src) } > AHEAD {
            if let Some(e) = self.error() {
                return Err(Error::other(e));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // At most as much at a time, so the wait above keeps its measure.
        let n = data.len().min(AHEAD as usize);
        self.rest.extend_from_slice(&data[..n]);
        let whole = self.rest.len() as u64 / ALIGN;
        if whole == 0 {
            return Ok(n);
        }
        let time = |samples: u64| samples * SECOND / RATE;
        let bytes: Vec<u8> = self.rest.drain(..(whole * ALIGN) as usize).collect();
        // SAFETY: a new buffer handed over to a valid appsrc.
        let r = unsafe {
            let buf = new_buffer(self.g, &bytes, Some(time(self.given)), None, Some(time(whole)), true);
            if buf.is_null() {
                return Err(Error::other("GStreamer is out of memory"));
            }
            (self.g.gst_app_src_push_buffer)(self.src, buf)
        };
        self.given += whole;
        if r != 0 {
            return Err(Error::other(self.error().unwrap_or_else(|| "the sound output stopped".into())));
        }
        Ok(n)
    }

    fn flush(&mut self) -> IoResult<()> {
        Ok(())
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        // SAFETY: both references are ours, and not used again.
        unsafe {
            (self.g.gst_element_set_state)(self.pipeline, STATE_NULL);
            if !self.src.is_null() {
                (self.g.gst_object_unref)(self.src);
            }
            (self.g.gst_object_unref)(self.pipeline);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// At the speed of the sound, not as fast as it comes; to an output nobody hears.
    #[test]
    fn plays_in_real_time() {
        let Ok(g) = gst() else {
            eprintln!("no GStreamer here; skipping");
            return;
        };
        if !["fakesink", "audioconvert", "audioresample"].iter().all(|e| has_element(g, e)) {
            eprintln!("GStreamer's base plugins are missing; skipping");
            return;
        }
        let start = std::time::Instant::now();
        let mut s = Speaker::to(g, "fakesink sync=true").unwrap();
        // One second, in writes that cut samples in two.
        for part in vec![1u8; (RATE * ALIGN) as usize].chunks(4999) {
            s.write_all(part).unwrap();
        }
        assert_eq!((s.given, s.rest.len()), (RATE, 0));
        s.finish().unwrap();
        let took = start.elapsed().as_secs_f64();
        assert!(took > 0.8, "{took}");
        assert!(Speaker::to(g, "nosuchsink").is_err());
    }
}
