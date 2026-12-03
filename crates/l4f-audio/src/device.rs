use anyhow::Result;
use cpal::traits::{DeviceTrait, HostTrait};

/// The name a device is listed, saved and found by: what cpal 0.15's `name()`
/// returned, so a choice saved before cpal 0.18 still finds its device. ALSA
/// gives the PCM name ("pipewire", "hw:CARD=PCH,DEV=0"), which 0.18 calls the
/// device id (its description's name is ALSA's prose instead); WASAPI gives the
/// endpoint's FriendlyName, which 0.18 keeps as the description's name.
pub fn device_name(device: &cpal::Device) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        device.id().ok().map(|id| id.id().to_string())
    }
    #[cfg(not(target_os = "linux"))]
    {
        device.description().ok().map(|d| d.name().to_string())
    }
}

/// Whether a device belongs in the microphone and speaker lists. ALSA names
/// some PCMs that are never a device anyone means: cpal 0.15 opened every
/// device while listing, and these never opened, so they never showed; 0.18
/// lists ALSA's hints without opening anything (opening some plugins leaks a
/// descriptor). A saved name is still looked up among all of them.
fn worth_listing(name: &str) -> bool {
    !(cfg!(target_os = "linux")
        && (name == "null" || name == "oss" || name.starts_with("usbstream:")))
}

/// The sample format a stream opens with: the device's default when the
/// capture and playback code read it (f32, i16), else f32 or i16 where the
/// device offers one at the same channel count. cpal 0.15 ranked f32, then
/// i16, first; 0.18 ranks the widest integer first, so a device without float
/// that also offers 16 bits defaults to i32 or i24 now.
pub fn pick_format(
    default: cpal::SampleFormat,
    channels: u16,
    offered: &[(cpal::SampleFormat, u16)],
) -> Option<cpal::SampleFormat> {
    use cpal::SampleFormat::{F32, I16};
    if matches!(default, F32 | I16) {
        return Some(default);
    }
    [F32, I16]
        .into_iter()
        .find(|f| offered.iter().any(|&(o, c)| o == *f && c == channels))
}

/// The formats and channel counts an input device offers.
pub fn offered_input(device: &cpal::Device) -> Vec<(cpal::SampleFormat, u16)> {
    device
        .supported_input_configs()
        .map(|cfgs| cfgs.map(|c| (c.sample_format(), c.channels())).collect())
        .unwrap_or_default()
}

/// The formats and channel counts an output device offers.
pub fn offered_output(device: &cpal::Device) -> Vec<(cpal::SampleFormat, u16)> {
    device
        .supported_output_configs()
        .map(|cfgs| cfgs.map(|c| (c.sample_format(), c.channels())).collect())
        .unwrap_or_default()
}

/// Information about an audio device.
#[derive(Debug, Clone)]
pub struct AudioDeviceInfo {
    pub name: String,
    pub is_default: bool,
}

/// List available audio input (microphone) devices.
pub fn list_input_devices() -> Result<Vec<AudioDeviceInfo>> {
    let host = cpal::default_host();
    let default_name = host
        .default_input_device()
        .and_then(|d| device_name(&d))
        .unwrap_or_default();

    let mut devices = Vec::new();
    for device in host.input_devices()? {
        if let Some(name) = device_name(&device).filter(|n| worth_listing(n)) {
            devices.push(AudioDeviceInfo {
                is_default: name == default_name,
                name,
            });
        }
    }
    Ok(devices)
}

/// List available audio output (speaker) devices.
pub fn list_output_devices() -> Result<Vec<AudioDeviceInfo>> {
    let host = cpal::default_host();
    let default_name = host
        .default_output_device()
        .and_then(|d| device_name(&d))
        .unwrap_or_default();

    let mut devices = Vec::new();
    for device in host.output_devices()? {
        if let Some(name) = device_name(&device).filter(|n| worth_listing(n)) {
            devices.push(AudioDeviceInfo {
                is_default: name == default_name,
                name,
            });
        }
    }
    Ok(devices)
}

/// Find the input device the user chose by name, or the system's default when
/// they chose none.
pub fn get_input_device(name: Option<&str>) -> Result<cpal::Device> {
    let host = cpal::default_host();
    pick_input(
        name,
        || {
            Ok(host
                .input_devices()?
                .map(|d| (device_name(&d), d))
                .collect())
        },
        || host.default_input_device(),
    )
}

/// The input device for `name` among what `listed` gives, or `default` for none.
///
/// A chosen device that is not there is an error, never the default: the
/// capture's reopen after an unplug used to find the laptop's own microphone
/// (or a webcam's) in its place within a second and send from it, saying
/// nothing, and the next push-to-talk press did the same (dive 6 F8). Pulling
/// the headset's plug is a way to stop talking. The error is said, and the
/// reopen keeps trying the chosen device until it is back.
fn pick_input<D>(
    name: Option<&str>,
    listed: impl FnOnce() -> Result<Vec<(Option<String>, D)>>,
    default: impl FnOnce() -> Option<D>,
) -> Result<D> {
    let Some(name) = name else {
        return default().ok_or_else(|| anyhow::anyhow!("no input device available"));
    };
    listed()?
        .into_iter()
        .find(|(found, _)| found.as_deref() == Some(name))
        .map(|(_, device)| device)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "the microphone \"{name}\" is not connected: plug it back in, \
                 or choose another one in Settings"
            )
        })
}

/// Whether the input device can open a stream at `rate` with the given
/// sample format and channel count (checked against its advertised config
/// ranges — no throwaway stream is opened).
pub fn input_supports_rate(
    device: &cpal::Device,
    format: cpal::SampleFormat,
    channels: u16,
    rate: u32,
) -> bool {
    device
        .supported_input_configs()
        .map(|mut cfgs| {
            cfgs.any(|c| {
                c.channels() == channels
                    && c.sample_format() == format
                    && c.min_sample_rate() <= rate
                    && rate <= c.max_sample_rate()
            })
        })
        .unwrap_or(false)
}

/// Whether the output device can open a stream at `rate` with the given
/// sample format and channel count.
pub fn output_supports_rate(
    device: &cpal::Device,
    format: cpal::SampleFormat,
    channels: u16,
    rate: u32,
) -> bool {
    device
        .supported_output_configs()
        .map(|mut cfgs| {
            cfgs.any(|c| {
                c.channels() == channels
                    && c.sample_format() == format
                    && c.min_sample_rate() <= rate
                    && rate <= c.max_sample_rate()
            })
        })
        .unwrap_or(false)
}

/// Find an output device by name, falling back to default.
pub fn get_output_device(name: Option<&str>) -> Result<cpal::Device> {
    let host = cpal::default_host();

    if let Some(name) = name {
        for device in host.output_devices()? {
            if device_name(&device).as_deref() == Some(name) {
                return Ok(device);
            }
        }
    }

    host.default_output_device()
        .ok_or_else(|| anyhow::anyhow!("no output device available"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(names: &[&'static str]) -> Result<Vec<(Option<String>, &'static str)>> {
        Ok(names.iter().map(|n| (Some(n.to_string()), *n)).collect())
    }

    /// The headset the user chose is unplugged: the capture's reopen found the laptop's own
    /// microphone instead, opened it within a second and said nothing (dive 6 F8).
    #[test]
    fn a_chosen_microphone_that_is_gone_is_not_replaced() {
        let picked = pick_input(
            Some("Headset"),
            || listed(&["Built-in"]),
            || Some("Built-in"),
        );
        let err = picked.expect_err("the default stood in for the chosen microphone");
        assert!(err.to_string().contains("Headset"), "{err}");
        // Controls: the chosen one when it is there; the default when none is chosen
        let picked = pick_input(
            Some("Headset"),
            || listed(&["Built-in", "Headset"]),
            || Some("Built-in"),
        );
        assert_eq!(picked.unwrap(), "Headset");
        let picked = pick_input(
            None,
            || panic!("no list read for no name"),
            || Some("Built-in"),
        );
        assert_eq!(picked.unwrap(), "Built-in");
        assert!(pick_input::<&str>(None, || listed(&[]), || None).is_err());
    }

    /// cpal 0.18 lists ALSA's hints without opening them, so the lists would show PCMs
    /// that never open and that 0.15 left out by trying them.
    #[cfg(target_os = "linux")]
    #[test]
    fn alsa_pcms_that_are_never_a_device_stay_out_of_the_lists() {
        for gone in ["null", "oss", "usbstream:CARD=PCH", "usbstream:CARD=NVidia"] {
            assert!(!worth_listing(gone), "{gone}");
        }
        for kept in [
            "default",
            "pipewire",
            "pulse",
            "sysdefault:CARD=PCH",
            "hw:CARD=0,DEV=0",
            "jack",
        ] {
            assert!(worth_listing(kept), "{kept}");
        }
    }

    /// cpal 0.18 ranks a device's widest integer format first: one without float that offers
    /// 16 and 32 bits now defaults to i32, which the capture and playback code do not read,
    /// and used to default to i16.
    #[test]
    fn a_default_format_the_stream_code_cannot_read_falls_back_to_one_it_can() {
        use cpal::SampleFormat::{F32, I16, I24, I32};
        assert_eq!(pick_format(I32, 2, &[(I16, 2), (I32, 2)]), Some(I16));
        assert_eq!(
            pick_format(I24, 1, &[(I24, 1), (F32, 1), (I16, 1)]),
            Some(F32)
        );
        // Only at the default's channel count; nothing readable at all is none
        assert_eq!(pick_format(I32, 2, &[(I16, 1), (I32, 2)]), None);
        assert_eq!(pick_format(I24, 2, &[(I24, 2)]), None);
        // Controls: a default the code reads stays
        assert_eq!(pick_format(F32, 2, &[(I16, 2), (F32, 2)]), Some(F32));
        assert_eq!(pick_format(I16, 2, &[(I16, 2), (F32, 2)]), Some(I16));
    }
}
