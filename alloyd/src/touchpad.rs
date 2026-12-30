//! the touchpad's haptic click strength.
//!
//! the googlebook's pad is a synaptics one on i2c, and how hard it clicks is
//! hid feature report 0x37: one byte, 0 to 100, 50 from the factory. nothing
//! in the kernel or the desktop knows that report, so this goes through the
//! pad's hidraw node. that node is root only and stays that way.
//!
//! nobody has checked that the pad keeps the value over a reboot or a
//! suspend, so what was picked is saved here and written again after both.

use std::fs::{self, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::Mutex;

use serde_json::{json, Value};

const HID_DEVICES: &str = "/sys/bus/hid/devices";
/// bus 0018 is i2c, then synaptics' vendor id and this pad's product id
const PAD_ID: &str = "0018:06CB:96E7.";
const REPORT: u8 = 0x37;
const MAX: u8 = 100;
const FACTORY: u8 = 50;
const NO_PAD: &str = "there's no haptic touchpad here";

/// the two things asked of the pad, apart from the hidraw calls so the rest
/// can be tested without one
trait Pad: Send {
    fn read(&mut self) -> io::Result<u8>;
    fn write(&mut self, strength: u8) -> io::Result<()>;
}

/// the report as it goes to the pad. this is the only thing ever written to
/// it, and never with more than MAX in it.
fn report(strength: u8) -> [u8; 2] {
    [REPORT, strength.min(MAX)]
}

struct Hidraw;

impl Hidraw {
    fn node() -> io::Result<PathBuf> {
        for device in fs::read_dir(HID_DEVICES)?.flatten() {
            if !device.file_name().to_string_lossy().starts_with(PAD_ID) {
                continue;
            }
            if let Some(node) = fs::read_dir(device.path().join("hidraw"))?.flatten().next() {
                return Ok(PathBuf::from("/dev").join(node.file_name()));
            }
        }
        Err(io::Error::new(io::ErrorKind::NotFound, NO_PAD))
    }

    /// HIDIOCSFEATURE (6) or HIDIOCGFEATURE (7) on the two bytes of the report
    fn feature(number: libc::c_ulong, report: &mut [u8; 2]) -> io::Result<()> {
        // _IOC(_IOC_READ | _IOC_WRITE, 'H', number, length)
        let request = (3 << 30) | ((report.len() as libc::c_ulong) << 16) | (0x48 << 8) | number;
        // the node is opened for each call: this happens a few times a day at
        // most, and a held descriptor would go stale if the pad's driver rebinds
        let device = OpenOptions::new()
            .read(true)
            .write(true)
            .open(Self::node()?)?;
        // safety: the request carries the buffer's length, and the driver stays within it
        if unsafe { libc::ioctl(device.as_raw_fd(), request as _, report.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Pad for Hidraw {
    fn read(&mut self) -> io::Result<u8> {
        let mut answer = [REPORT, 0];
        Self::feature(7, &mut answer)?;
        Ok(answer[1])
    }

    fn write(&mut self, strength: u8) -> io::Result<()> {
        Self::feature(6, &mut report(strength))
    }
}

struct Inner {
    pad: Box<dyn Pad>,
    /// what was picked through us. None until someone does, and until then
    /// the pad keeps whatever it has
    chosen: Option<u8>,
    /// what the pad last said. None while no pad has answered
    current: Option<u8>,
}

pub struct Touchpad {
    inner: Mutex<Inner>,
}

impl Touchpad {
    /// `saved` is the touchpad part of the state file
    pub fn new(saved: &Value) -> Touchpad {
        Touchpad::with(Box::new(Hidraw), saved)
    }

    fn with(pad: Box<dyn Pad>, saved: &Value) -> Touchpad {
        let chosen = saved["haptics"]
            .as_u64()
            .map(|strength| strength.min(MAX.into()) as u8);
        Touchpad {
            inner: Mutex::new(Inner {
                pad,
                chosen,
                current: None,
            }),
        }
    }

    /// writes the saved strength to the pad, or with nothing saved asks the
    /// pad for its own. false when the pad didn't answer, which at boot can
    /// just mean its driver isn't up yet.
    pub fn apply(&self) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let written = match inner.chosen {
            Some(strength) => inner.pad.write(strength),
            None => Ok(()),
        };
        match written.and_then(|()| inner.pad.read()) {
            Ok(strength) => {
                inner.current = Some(strength);
                true
            }
            Err(_) => false,
        }
    }

    /// anything over 100 counts as 100
    pub fn set(&self, strength: u8) -> Result<(), String> {
        let strength = strength.min(MAX);
        let mut inner = self.inner.lock().unwrap();
        if inner.current.is_none() {
            return Err(NO_PAD.to_string());
        }
        let wrap = |e: io::Error| format!("can't set the touchpad's haptics: {e}");
        inner.pad.write(strength).map_err(wrap)?;
        inner.chosen = Some(strength);
        // what the pad says it took, so a pad that rounds shows what it's really at
        inner.current = Some(inner.pad.read().unwrap_or(strength));
        Ok(())
    }

    pub fn available(&self) -> bool {
        self.inner.lock().unwrap().current.is_some()
    }

    pub fn strength(&self) -> u8 {
        let inner = self.inner.lock().unwrap();
        inner.current.or(inner.chosen).unwrap_or(FACTORY)
    }

    /// what goes in the state file
    pub fn saved(&self) -> Value {
        match self.inner.lock().unwrap().chosen {
            Some(strength) => json!({"haptics": strength}),
            None => json!({}),
        }
    }

    pub fn status(&self) -> Value {
        json!({"available": self.available(), "haptics": self.strength()})
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    /// a pad that remembers what it was sent, or with no value isn't there
    #[derive(Clone, Default)]
    struct Fake {
        value: Arc<Mutex<Option<u8>>>,
        writes: Arc<Mutex<Vec<u8>>>,
    }

    impl Pad for Fake {
        fn read(&mut self) -> io::Result<u8> {
            self.value
                .lock()
                .unwrap()
                .ok_or_else(|| io::Error::other("gone"))
        }

        fn write(&mut self, strength: u8) -> io::Result<()> {
            let mut value = self.value.lock().unwrap();
            if value.is_none() {
                return Err(io::Error::other("gone"));
            }
            *value = Some(report(strength)[1]);
            self.writes.lock().unwrap().push(strength);
            Ok(())
        }
    }

    fn pad(saved: Value) -> (Touchpad, Fake) {
        let fake = Fake {
            value: Arc::new(Mutex::new(Some(FACTORY))),
            ..Fake::default()
        };
        (Touchpad::with(Box::new(fake.clone()), &saved), fake)
    }

    #[test]
    fn only_the_haptics_report_goes_out_and_never_over_100() {
        assert_eq!(report(0), [0x37, 0]);
        assert_eq!(report(64), [0x37, 64]);
        assert_eq!(report(101), [0x37, 100]);
        assert_eq!(report(255), [0x37, 100]);
    }

    #[test]
    fn strength_is_clamped() {
        let (touchpad, fake) = pad(json!({}));
        assert!(touchpad.apply());
        touchpad.set(30).unwrap();
        assert_eq!(touchpad.strength(), 30);
        touchpad.set(200).unwrap();
        assert_eq!(touchpad.strength(), 100);
        assert_eq!(*fake.writes.lock().unwrap(), [30, 100]);
        assert_eq!(
            pad(json!({"haptics": 900})).0.saved(),
            json!({"haptics": 100})
        );
    }

    #[test]
    fn an_untouched_pad_is_left_alone() {
        let (touchpad, fake) = pad(json!({}));
        *fake.value.lock().unwrap() = Some(70);
        assert!(touchpad.apply());
        assert_eq!(touchpad.strength(), 70);
        assert!(fake.writes.lock().unwrap().is_empty());
        assert_eq!(touchpad.saved(), json!({}));
    }

    #[test]
    fn the_choice_survives_a_restart_and_is_written_again() {
        let (first, _) = pad(json!({}));
        first.apply();
        first.set(85).unwrap();
        let saved = first.saved();
        assert_eq!(saved, json!({"haptics": 85}));

        let (second, fake) = pad(saved.clone());
        assert_eq!(second.saved(), saved);
        // known before the pad has answered, so the property is right from the start
        assert_eq!(second.strength(), 85);
        assert!(!second.available());
        assert!(second.apply());
        assert_eq!(*fake.value.lock().unwrap(), Some(85));
        // a resume: the pad came back with the factory value
        *fake.value.lock().unwrap() = Some(FACTORY);
        assert!(second.apply());
        assert_eq!(*fake.writes.lock().unwrap(), [85, 85]);
        assert_eq!(second.strength(), 85);
    }

    #[test]
    fn without_a_pad_nothing_is_set_or_saved() {
        let (touchpad, fake) = pad(json!({}));
        *fake.value.lock().unwrap() = None;
        assert!(!touchpad.apply());
        assert!(!touchpad.available());
        assert_eq!(touchpad.set(40).unwrap_err(), NO_PAD);
        assert_eq!(touchpad.saved(), json!({}));
        assert_eq!(
            touchpad.status(),
            json!({"available": false, "haptics": 50})
        );
        // and when it turns up later
        *fake.value.lock().unwrap() = Some(60);
        assert!(touchpad.apply());
        assert_eq!(touchpad.status(), json!({"available": true, "haptics": 60}));
    }
}
