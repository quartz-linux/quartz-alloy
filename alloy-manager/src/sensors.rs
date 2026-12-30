//! temperatures straight from sysfs. it's all world-readable, so no daemon needed.

use std::fs;
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub name: &'static str,
    pub max: f64,
    pub sensors: Vec<(String, f64)>,
}

/// in the order the page shows them. the bool is whether the group starts opened: the long
/// lists are noise most of the time and the group's maximum is enough
pub const GROUPS: &[(&str, bool)] = &[
    ("CPU", false),
    ("GPU", false),
    ("NPU", false),
    ("SoC", false),
    ("Power chips", false),
    ("Board", true),
    ("SSD", true),
    ("Wi-Fi", true),
    ("Battery", true),
    ("Other", false),
];

fn read(path: impl AsRef<Path>) -> Option<String> {
    Some(fs::read_to_string(path).ok()?.trim().to_string())
}

fn millidegrees(path: impl AsRef<Path>) -> Option<f64> {
    Some(read(path)?.parse::<f64>().ok()? / 1000.0)
}

fn zone_group(name: &str) -> &'static str {
    const PREFIXES: &[(&str, &str)] = &[
        ("cpu", "CPU"),
        ("gpu", "GPU"),
        ("nsp", "NPU"),
        ("pm", "Power chips"),
        ("aoss", "SoC"),
        ("mem", "SoC"),
        ("video", "SoC"),
    ];
    PREFIXES
        .iter()
        .find(|(prefix, _)| name.starts_with(prefix))
        .map_or("Other", |(_, group)| group)
}

fn hwmon_group(chip: &str) -> Option<&'static str> {
    Some(match chip {
        "cros_ec" => "Board",
        "nvme" => "SSD",
        "ath12k_hwmon" => "Wi-Fi",
        "qcom_battmgr_bat" => "Battery",
        _ => return None,
    })
}

fn entries(dir: &str, prefix: &str) -> Vec<std::path::PathBuf> {
    let Ok(listing) = fs::read_dir(dir) else {
        return Vec::new();
    };
    listing
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(prefix))
        })
        .collect()
}

/// splits "cpu10" into ("cpu", 10) so cpu2 sorts before cpu10
fn natural(name: &str) -> (String, u64, String) {
    let digits = name
        .find(|c: char| c.is_ascii_digit())
        .unwrap_or(name.len());
    let rest = &name[digits..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    (
        name[..digits].to_string(),
        rest[..end].parse().unwrap_or(0),
        rest[end..].to_string(),
    )
}

pub fn read_all() -> Vec<Group> {
    let mut found: Vec<(&'static str, String, f64)> = Vec::new();

    for zone in entries("/sys/class/thermal", "thermal_zone") {
        let name = read(zone.join("type")).unwrap_or_default();
        // reading a speaker amp's zone wakes the amp and takes seconds while it's idle.
        // the battery shows up under hwmon as well, with a better label
        if name.starts_with("wsa") || name.starts_with("qcom-battmgr") {
            continue;
        }
        if let Some(temp) = millidegrees(zone.join("temp")) {
            let label = name.strip_suffix("-thermal").unwrap_or(&name);
            found.push((zone_group(&name), label.to_string(), temp));
        }
    }

    for hwmon in entries("/sys/class/hwmon", "hwmon") {
        let chip = read(hwmon.join("name")).unwrap_or_default();
        let Some(group) = hwmon_group(&chip) else {
            continue;
        };
        let Ok(files) = fs::read_dir(&hwmon) else {
            continue;
        };
        for file in files.flatten() {
            let file = file.file_name().to_string_lossy().into_owned();
            let Some(input) = file
                .strip_prefix("temp")
                .and_then(|rest| rest.strip_suffix("_input"))
            else {
                continue;
            };
            if let Some(temp) = millidegrees(hwmon.join(&file)) {
                let label = read(hwmon.join(format!("temp{input}_label")))
                    .unwrap_or_else(|| format!("temp{input}"));
                found.push((group, label, temp));
            }
        }
    }

    GROUPS
        .iter()
        .filter_map(|(group, _)| {
            let mut sensors: Vec<(String, f64)> = found
                .iter()
                .filter(|(of, _, _)| of == group)
                .map(|(_, name, temp)| (name.clone(), *temp))
                .collect();
            sensors.sort_by_key(|(name, _)| natural(name));
            let max = sensors.iter().map(|(_, temp)| *temp).reduce(f64::max)?;
            Some(Group {
                name: group,
                max,
                sensors,
            })
        })
        .collect()
}

pub fn kernel() -> String {
    read("/proc/sys/kernel/osrelease").unwrap_or_else(|| "unknown".into())
}
