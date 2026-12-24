//! The sound devices of the pulse server (PipeWire's too), through GStreamer.

use anyhow::{Result, bail};

use super::gst::{G_TYPE_STRING, GValue, Gst, Ptr, gst, text};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// Plays sound (then `id` records what it plays), or records it.
    pub output: bool,
    /// The pulse source.
    pub id: String,
    pub name: String,
}

/// What pulse calls the device.
///
/// # Safety
/// `d` is a GstPulseDevice.
unsafe fn internal_name(g: &Gst, d: Ptr) -> Option<String> {
    let mut v = GValue::default();
    // SAFETY: the property is a string, which the value owns until it is unset.
    unsafe {
        (g.g_value_init)(&mut v, G_TYPE_STRING);
        (g.g_object_get_property)(d, c"internal-name".as_ptr(), &mut v);
        let s = text((g.g_value_get_string)(&v));
        (g.g_value_unset)(&mut v);
        s
    }
}

pub fn list() -> Result<Vec<Device>> {
    let g = gst()?;
    let mut all = Vec::new();
    // SAFETY: the provider and each device of the list (a GList: data, next, prev) are ours and
    // released; strings are copied and freed.
    unsafe {
        let provider = (g.gst_device_provider_factory_get_by_name)(c"pulsedeviceprovider".as_ptr());
        if provider.is_null() {
            bail!("GStreamer's PulseAudio plugin is not installed (gst-plugins-good)");
        }
        let devices = (g.gst_device_provider_get_devices)(provider);
        let mut at = devices as *const [Ptr; 3];
        while !at.is_null() {
            let [d, next, _] = *at;
            at = next as *const [Ptr; 3];
            let shown = (g.gst_device_get_display_name)(d);
            let name = text(shown);
            (g.g_free)(shown.cast());
            let output = (g.gst_device_has_classes)(d, c"Audio/Sink".as_ptr()) != 0;
            if let Some(id) = internal_name(g, d) {
                let name = name.filter(|n| !n.is_empty()).unwrap_or_else(|| id.clone());
                // An output's own source is its monitor; those are listed as inputs too.
                if output {
                    all.push(Device { output, id: format!("{id}.monitor"), name });
                } else if !id.ends_with(".monitor") {
                    all.push(Device { output, id, name });
                }
            }
            (g.gst_object_unref)(d);
        }
        (g.g_list_free)(devices);
        (g.gst_object_unref)(provider);
    }
    Ok(all)
}
