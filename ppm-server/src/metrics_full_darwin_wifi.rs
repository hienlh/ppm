//! The Wi-Fi radio's live facts — signal, channel, transmit rate — from CoreWLAN over the Objective-C runtime
//! (`wifi-darwin.ts`). Not `system_profiler SPAirPortDataType`, which scans for networks on every run (3.8 s, and the
//! link's ping doubles while it does); CoreWLAN answers from the association the radio already has, in 5-10 ms.
//!
//! Since macOS 14 CoreWLAN withholds the SSID from a process without Location Services permission; it is then
//! reported as unknown, not guessed.

use serde_json::{json, Map, Value};

/// Signal and rate move slowly; a read is a blocking call.
pub(crate) const WIFI_MEMO_MS: u64 = 5000;

const BAND_2GHZ: i64 = 1;
const BAND_5GHZ: i64 = 2;
const BAND_6GHZ: i64 = 3;

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct WifiStatus {
    pub interface_name: String,
    pub rssi_dbm: Option<i64>,
    pub transmit_rate_mbps: Option<f64>,
    pub channel: Option<i64>,
    pub band: Option<i64>,
    pub ssid: Option<String>,
}

/// NetworkManager's `nm_wifi_utils_level_to_quality`: -40 dBm and stronger is 100 %, -100 dBm and weaker 0 %,
/// truncated as NM truncates.
pub(crate) fn signal_percent(rssi_dbm: i64) -> i64 {
    let distance = (rssi_dbm.clamp(-100, -40) + 40).abs();
    (100 - (100 * distance) / 60).clamp(0, 100)
}

/// Centre frequency of a channel, MHz (IEEE 802.11 numbering).
pub(crate) fn channel_frequency_mhz(channel: i64, band: i64) -> Option<i64> {
    if channel <= 0 {
        return None;
    }
    match band {
        BAND_2GHZ if channel == 14 => Some(2484),
        BAND_2GHZ if channel <= 13 => Some(2407 + 5 * channel),
        BAND_5GHZ => Some(5000 + 5 * channel),
        // Channel 2 is the one 6 GHz channel off the 5 MHz grid.
        BAND_6GHZ if channel == 2 => Some(5935),
        BAND_6GHZ => Some(5950 + 5 * channel),
        _ => None,
    }
}

/// What a NIC row carries. A radio that is off or not associated reports zeroes, which are left out.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct WirelessFacts {
    pub ssid: Option<String>,
    pub signal_percent: Option<i64>,
    pub frequency_mhz: Option<i64>,
    pub link_mbps: Option<f64>,
}

pub(crate) fn wireless_facts(s: &WifiStatus) -> WirelessFacts {
    WirelessFacts {
        ssid: s.ssid.clone().filter(|x| !x.is_empty()),
        signal_percent: s.rssi_dbm.filter(|r| *r < 0).map(signal_percent),
        frequency_mhz: s.channel.zip(s.band).and_then(|(c, b)| channel_frequency_mhz(c, b)),
        link_mbps: s.transmit_rate_mbps.filter(|r| *r > 0.0).map(f64::round),
    }
}

/// The radio's facts onto a NIC row built by `to_nic_metrics`.
pub(crate) fn add_wireless_facts(row: &mut Map<String, Value>, f: &WirelessFacts) {
    if let Some(v) = &f.ssid {
        row.insert("ssid".into(), json!(v));
    }
    if let Some(v) = f.signal_percent {
        row.insert("signalPercent".into(), json!(v));
    }
    if let Some(v) = f.frequency_mhz {
        row.insert("frequencyMHz".into(), json!(v));
    }
}

#[cfg(target_os = "macos")]
pub(crate) mod native {
    //! Three things keep this from taking the process down: every message is preceded by `class_respondsToSelector`
    //! (an Objective-C exception unwinding through this frame would abort), each read runs in its own autorelease pool
    //! (or every `ssid` returned would leak), and `objc_msgSend` is called through a pointer typed for each return
    //! register.
    use super::*;
    use std::ffi::{c_char, c_int, c_void, CStr};
    use std::sync::Mutex;
    use std::time::Instant;

    type Id = *mut c_void;
    type Sel = *const c_void;

    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn object_getClass(obj: Id) -> Id;
        fn class_respondsToSelector(cls: Id, sel: Sel) -> u8;
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(token: *mut c_void);
        fn objc_msgSend();
    }

    extern "C" {
        fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
    }

    fn sel(name: &CStr) -> Sel {
        // SAFETY: a NUL-terminated selector name.
        unsafe { sel_registerName(name.as_ptr()) }
    }

    fn answers(obj: Id, s: Sel) -> bool {
        // SAFETY: `obj` is a live object (non-nil checked first).
        !obj.is_null() && unsafe { class_respondsToSelector(object_getClass(obj), s) } != 0
    }

    fn send_id(obj: Id, name: &CStr) -> Option<Id> {
        let s = sel(name);
        if !answers(obj, s) {
            return None;
        }
        // SAFETY: objc_msgSend called with the signature of an object-returning, argument-less method it answers.
        let f: extern "C" fn(Id, Sel) -> Id = unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        let r = f(obj, s);
        (!r.is_null()).then_some(r)
    }

    fn send_i64(obj: Id, name: &CStr) -> Option<i64> {
        let s = sel(name);
        // SAFETY: as `send_id`, for an NSInteger-returning method.
        answers(obj, s).then(|| unsafe { std::mem::transmute::<_, extern "C" fn(Id, Sel) -> i64>(objc_msgSend as *const ())(obj, s) })
    }

    fn send_f64(obj: Id, name: &CStr) -> Option<f64> {
        let s = sel(name);
        // SAFETY: as `send_id`, for a double-returning method (plain objc_msgSend returns a double on arm64 and x86_64).
        answers(obj, s).then(|| unsafe { std::mem::transmute::<_, extern "C" fn(Id, Sel) -> f64>(objc_msgSend as *const ())(obj, s) })
    }

    fn utf8(obj: Id) -> Option<String> {
        let s = sel(c"UTF8String");
        if !answers(obj, s) {
            return None;
        }
        // SAFETY: as `send_id`; the C string lives in the current autorelease pool and is copied at once.
        let p = unsafe { std::mem::transmute::<_, extern "C" fn(Id, Sel) -> *const c_char>(objc_msgSend as *const ())(obj, s) };
        // SAFETY: a non-null pointer from -UTF8String is NUL-terminated.
        (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
    }

    fn read_now() -> Option<WifiStatus> {
        // SAFETY: CoreWLAN is a system framework; RTLD_LAZY (1). A handle is reference-counted, so asking again is free.
        if unsafe { dlopen(c"/System/Library/Frameworks/CoreWLAN.framework/CoreWLAN".as_ptr(), 1) }.is_null() {
            return None;
        }
        // SAFETY: push/pop bracket every object this read touches.
        let token = unsafe { objc_autoreleasePoolPush() };
        let status = (|| {
            // SAFETY: a NUL-terminated class name.
            let cls = unsafe { objc_getClass(c"CWWiFiClient".as_ptr()) };
            let client = send_id(cls, c"sharedWiFiClient")?;
            let iface = send_id(client, c"interface")?;
            let interface_name = utf8(send_id(iface, c"interfaceName")?).filter(|n| !n.is_empty())?;
            let channel = send_id(iface, c"wlanChannel");
            Some(WifiStatus {
                interface_name,
                rssi_dbm: send_i64(iface, c"rssiValue"),
                transmit_rate_mbps: send_f64(iface, c"transmitRate"),
                channel: channel.and_then(|c| send_i64(c, c"channelNumber")),
                band: channel.and_then(|c| send_i64(c, c"channelBand")),
                ssid: send_id(iface, c"ssid").and_then(utf8),
            })
        })();
        // SAFETY: the token pushed above.
        unsafe { objc_autoreleasePoolPop(token) };
        status
    }

    struct Memo(Option<(Instant, Option<WifiStatus>)>);
    static MEMO: Mutex<Memo> = Mutex::new(Memo(None));

    /// The default Wi-Fi interface's facts, read at most once per `WIFI_MEMO_MS` (a failure included).
    pub(crate) fn read() -> Option<WifiStatus> {
        let mut memo = MEMO.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, v)) = &memo.0 {
            if at.elapsed().as_millis() < WIFI_MEMO_MS as u128 {
                return v.clone();
            }
        }
        let v = read_now();
        memo.0 = Some((Instant::now(), v.clone()));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_percent_follows_network_manager() {
        assert_eq!(signal_percent(-30), 100);
        assert_eq!(signal_percent(-40), 100);
        assert_eq!(signal_percent(-55), 75);
        assert_eq!(signal_percent(-67), 55, "truncated, not rounded");
        assert_eq!(signal_percent(-100), 0);
        assert_eq!(signal_percent(-120), 0);
    }

    #[test]
    fn channel_frequencies_per_band() {
        assert_eq!(channel_frequency_mhz(1, BAND_2GHZ), Some(2412));
        assert_eq!(channel_frequency_mhz(14, BAND_2GHZ), Some(2484));
        assert_eq!(channel_frequency_mhz(36, BAND_5GHZ), Some(5180));
        assert_eq!(channel_frequency_mhz(2, BAND_6GHZ), Some(5935));
        assert_eq!(channel_frequency_mhz(5, BAND_6GHZ), Some(5975));
        assert_eq!(channel_frequency_mhz(0, BAND_5GHZ), None);
        assert_eq!(channel_frequency_mhz(20, BAND_2GHZ), None);
        assert_eq!(channel_frequency_mhz(36, 9), None);
    }

    #[test]
    fn an_unassociated_radio_reports_nothing() {
        let off = WifiStatus { interface_name: "en0".into(), rssi_dbm: Some(0), transmit_rate_mbps: Some(0.0), channel: Some(0), band: Some(0), ssid: None };
        assert_eq!(wireless_facts(&off), WirelessFacts::default());
        let on = WifiStatus { rssi_dbm: Some(-55), transmit_rate_mbps: Some(866.7), channel: Some(36), band: Some(BAND_5GHZ), ssid: Some("Home".into()), ..off };
        let f = wireless_facts(&on);
        assert_eq!(f, WirelessFacts { ssid: Some("Home".into()), signal_percent: Some(75), frequency_mhz: Some(5180), link_mbps: Some(867.0) });
        let mut row = Map::new();
        add_wireless_facts(&mut row, &f);
        assert_eq!(Value::Object(row), json!({"ssid": "Home", "signalPercent": 75, "frequencyMHz": 5180}));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reads_this_macs_radio_without_crashing() {
        let status = native::read();
        eprintln!("wifi: {status:?}");
        if let Some(s) = &status {
            assert!(!s.interface_name.is_empty());
        }
        assert_eq!(native::read(), status, "memoised for WIFI_MEMO_MS");
    }
}
