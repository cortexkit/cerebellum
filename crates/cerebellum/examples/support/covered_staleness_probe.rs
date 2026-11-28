//! Text-free measurements of a single covered window, without changing the desk.

use std::collections::BTreeSet;
use std::time::Duration;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[cfg(target_os = "macos")]
use std::path::{Path, PathBuf};

pub(super) const FLAG: &str = "--covered-staleness";

#[derive(Clone, Copy)]
pub(super) struct Frame {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

impl Frame {
    pub(super) fn new(x: f64, y: f64, width: f64, height: f64) -> Option<Self> {
        let right = x + width;
        let bottom = y + height;
        ([x, y, right, bottom].into_iter().all(f64::is_finite) && right > x && bottom > y)
            .then_some(Self {
                left: x,
                top: y,
                right,
                bottom,
            })
    }

    fn area(self) -> f64 {
        (self.right - self.left) * (self.bottom - self.top)
    }

    fn intersection(self, other: Self) -> Option<Self> {
        let left = self.left.max(other.left);
        let top = self.top.max(other.top);
        let right = self.right.min(other.right);
        let bottom = self.bottom.min(other.bottom);
        (right > left && bottom > top).then_some(Self {
            left,
            top,
            right,
            bottom,
        })
    }

    #[cfg(target_os = "macos")]
    fn coordinates(self) -> [f64; 4] {
        [
            self.left,
            self.top,
            self.right - self.left,
            self.bottom - self.top,
        ]
    }
}

pub(super) struct Window {
    pub(super) pid: Option<u32>,
    pub(super) owner_name: Option<String>,
    pub(super) id: Option<u32>,
    pub(super) layer: Option<f64>,
    pub(super) alpha: Option<f64>,
    pub(super) frame: Frame,
    pub(super) title_length: Option<isize>,
}

fn largest_normal_window(windows: &[Window], pid: u32) -> Option<&Window> {
    // `CK_STALENESS_PICK=frontmost` samples the target's frontmost normal
    // window instead, so a scratch window opened for the run can be chosen
    // over a larger document the person has open.
    if std::env::var_os("CK_STALENESS_PICK").is_some_and(|v| v == "frontmost") {
        return windows.iter().find(|window| {
            window.pid == Some(pid) && window.id.is_some() && window.layer == Some(0.0)
        });
    }
    windows
        .iter()
        .rev() // In an area tie, keep the frontmost window.
        .filter(|window| {
            window.pid == Some(pid) && window.id.is_some() && window.layer == Some(0.0)
        })
        .max_by(|a, b| a.frame.area().total_cmp(&b.frame.area()))
}

type Owners<'a> = BTreeSet<(Option<u32>, Option<&'a str>)>;

type ProbeCover<'a> = (f64, bool, Owners<'a>);

/// Measure the union of the opaque intersections. Splitting on the x edges
/// lets each strip merge its y intervals without counting any overlap twice.
fn probe_cover(windows: &[Window], pid: u32, id: u32) -> Option<ProbeCover<'_>> {
    let index = windows
        .iter()
        .position(|window| window.id == Some(id) && window.pid == Some(pid))?;
    let target = windows[index].frame;
    let mut owners = Owners::new();
    let mut rectangles = Vec::new();
    let mut edges = vec![target.left, target.right];
    for window in &windows[..index] {
        if window.alpha == Some(1.0) {
            if let Some(rect) = target.intersection(window.frame) {
                owners.insert((window.pid, window.owner_name.as_deref()));
                edges.extend([rect.left, rect.right]);
                rectangles.push(rect);
            }
        }
    }
    edges.sort_by(f64::total_cmp);
    edges.dedup();
    let mut area = 0.0;
    let mut fully_overlaid = true;
    for strip in edges.windows(2) {
        let [left, right] = [strip[0], strip[1]];
        let mut spans = rectangles
            .iter()
            .filter(|rect| rect.left <= left && rect.right >= right)
            .map(|rect| (rect.top, rect.bottom))
            .collect::<Vec<_>>();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut end = target.top;
        let mut height = 0.0;
        for (top, bottom) in spans {
            fully_overlaid &= top <= end;
            height += (bottom - top.max(end)).max(0.0);
            end = end.max(bottom);
        }
        fully_overlaid &= end == target.bottom;
        area += height * (right - left);
    }
    Some((
        (100.0 * (area / target.area())).min(100.0),
        fully_overlaid,
        owners,
    ))
}

struct Pixels<'a> {
    width: usize,
    height: usize,
    bgra: &'a [u8],
}

#[cfg(target_os = "macos")]
impl<'a> From<&'a cerebellum_macos::RawCapture> for Pixels<'a> {
    fn from(frame: &'a cerebellum_macos::RawCapture) -> Self {
        Self {
            width: frame.width,
            height: frame.height,
            bgra: &frame.bgra,
        }
    }
}

/// Compare corresponding coordinates. Pixels added or removed by a resize
/// count as changed; strides are tight and all four channels are significant.
fn changed_pixels(previous: &Pixels<'_>, current: &Pixels<'_>) -> usize {
    let width = previous.width.min(current.width);
    let height = previous.height.min(current.height);
    let changed_in_overlap: usize = previous
        .bgra
        .chunks_exact(previous.width * 4)
        .zip(current.bgra.chunks_exact(current.width * 4))
        .take(height)
        .map(|(before, after)| {
            before
                .as_chunks::<4>()
                .0
                .iter()
                .zip(after.as_chunks::<4>().0)
                .take(width)
                .filter(|(a, b)| a != b)
                .count()
        })
        .sum();
    (previous.width * previous.height - width * height)
        + (current.width * current.height - width * height)
        + changed_in_overlap
}

fn owners_json(owners: &Owners<'_>) -> Vec<Value> {
    owners
        .iter()
        .map(|(pid, name)| json!({"pid": pid, "name": name}))
        .collect()
}

fn cover_json(
    cover: Option<ProbeCover<'_>>,
    visibility: &str,
    rule: &str,
    owners: &Owners<'_>,
) -> Value {
    let derived = cover.map(|(percent, fully_overlaid, owners)| {
        json!({
            "percent": percent,
            "fully_overlaid": fully_overlaid,
            "covering_owners": owners_json(&owners),
        })
    });
    json!({
        "probe_cover": derived,
        "cerebellum_visibility": { "state": visibility, "rule": rule, "covering_owners": owners_json(owners) },
    })
}

fn sample_line(
    index: u32,
    elapsed: Duration,
    cover: Value,
    previous: Option<&Pixels<'_>>,
    current: &Pixels<'_>,
) -> String {
    let changed = previous.map(|before| changed_pixels(before, current));
    format!(
        "covered_staleness_sample {}",
        json!({
            "sample": index,
            "elapsed_ms": elapsed.as_millis(),
            "cover": cover,
            "sha256": format!("{:x}", Sha256::digest(current.bgra)),
            "differs": changed.map(|count| count != 0),
            "changed_pixels": changed,
        })
    )
}

#[cfg(target_os = "macos")]
pub(super) struct Options {
    pid: u32,
    seconds: u32,
    out: PathBuf,
}

#[cfg(target_os = "macos")]
impl Options {
    pub(super) fn parse(arguments: &[String]) -> Result<Self, &'static str> {
        const USAGE: &str = "expected --approve-desk-probe --covered-staleness --pid <pid> --seconds <n> --out <dir>";
        let (mut pid, mut seconds, mut out) = (None, None, None);
        let mut args = arguments.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            match arg {
                super::APPROVAL_FLAG | FLAG => {}
                "--pid" if pid.is_none() => {
                    pid = Some(
                        args.next()
                            .and_then(|n| n.parse::<i32>().ok())
                            .filter(|&n| n > 0)
                            .ok_or(USAGE)? as u32,
                    );
                }
                "--seconds" if seconds.is_none() => {
                    seconds = Some(
                        args.next()
                            .and_then(|n| n.parse::<u32>().ok())
                            .filter(|&n| n > 0)
                            .ok_or(USAGE)?,
                    );
                }
                "--out" if out.is_none() => {
                    out = Some(PathBuf::from(args.next().ok_or(USAGE)?));
                }
                _ => return Err(USAGE),
            }
        }
        Ok(Self {
            pid: pid.ok_or(USAGE)?,
            seconds: seconds.ok_or(USAGE)?,
            out: out.ok_or(USAGE)?,
        })
    }
}

#[cfg(target_os = "macos")]
fn create_output(out: &Path, data_home: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::DirBuilderExt;

    // The already validated scratch home is itself a direct child of the root.
    let root = data_home
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let root = root.parent().ok_or("scratch data home has no parent")?;
    let parent = out.parent().and_then(|path| path.canonicalize().ok());
    let name = out
        .file_name()
        .filter(|_| out.is_absolute() && parent.as_deref() == Some(root))
        .ok_or("--out must be a new direct child of /tmp/cereb-desk/")?;
    // Use the canonical parent so a symlink in the supplied path is not followed again.
    let path = root.join(name);
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .map_err(|error| format!("cannot create new output directory: {error}"))?;
    Ok(path)
}

#[cfg(target_os = "macos")]
fn read_cover(windows: &[Window], pid: u32, id: u32) -> Value {
    let native = cerebellum_macos::sample_window_overlap_for_probe(pid, id);
    let native_owners = native
        .rectangles
        .iter()
        .map(|window| (window.owner_pid, window.owner_name.as_deref()))
        .collect();
    cover_json(
        probe_cover(windows, pid, id),
        &format!("{:?}", native.visibility),
        &format!("{:?}", native.rule),
        &native_owners,
    )
}

#[cfg(target_os = "macos")]
pub(super) fn run(
    options: Options,
    data_home: &Path,
    windows: impl Fn(Option<u32>) -> Option<Vec<Window>>,
) -> i32 {
    match measure(options, data_home, windows) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("covered_staleness: {error}");
            1
        }
    }
}

#[cfg(target_os = "macos")]
fn measure(
    options: Options,
    data_home: &Path,
    windows: impl Fn(Option<u32>) -> Option<Vec<Window>>,
) -> Result<(), String> {
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::time::Instant;

    use cerebellum_macos::{
        capture_window_owned_by, encode_png, process_start_time_micros, RawCapture,
    };

    let Options { pid, seconds, out } = options;
    let out = create_output(&out, data_home)?;
    let generation =
        process_start_time_micros(pid).ok_or("could not identify the target process")?;
    let still_target = || process_start_time_micros(pid) == Some(generation);
    let initial_windows = windows(Some(pid)).ok_or("could not read on-screen window list")?;
    let target = largest_normal_window(&initial_windows, pid)
        .ok_or("target has no on-screen layer-0 window")?;
    let id = target.id.ok_or("target window ID is missing")?;
    println!(
        "covered_staleness_target {}",
        json!({
            "pid": pid,
            "window_id": id,
            "title_length_utf16": target.title_length,
            "frame_xywh": target.frame.coordinates(),
            "cover": read_cover(&initial_windows, pid, id),
        })
    );

    let start = Instant::now();
    let mut previous: Option<RawCapture> = None;
    for index in 0..seconds {
        let scheduled = Duration::from_secs(u64::from(index));
        std::thread::sleep(scheduled.saturating_sub(start.elapsed()));
        let elapsed = start.elapsed();
        let current_windows = windows(None).ok_or("could not read on-screen window list")?;
        let cover = read_cover(&current_windows, pid, id);
        // ScreenCaptureKit re-reads the owner before asking for pixels. An ID
        // can be reassigned after the window server's list was read.
        let current = capture_window_owned_by(id, Duration::from_secs(2), None, &mut |owner| {
            owner == pid && still_target()
        })
        .map_err(|error| format!("window {id} capture failed: {error:?}"))?;
        if current.owner_pid_at_capture != pid || !still_target() {
            return Err(format!(
                "window {id} changed process ownership during capture"
            ));
        }
        let png = encode_png(&current.bgra, current.width, current.height)?;
        let number = index + 1;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(out.join(format!("{number:03}.png")))
            .and_then(|mut file| file.write_all(&png))
            .map_err(|error| format!("cannot write sample {number}: {error}"))?;
        let before = previous.as_ref().map(Pixels::from);
        println!(
            "{}",
            sample_line(
                number,
                elapsed,
                cover,
                before.as_ref(),
                &Pixels::from(&current)
            )
        );
        previous = Some(current);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparison_counts_pixels_not_channels() {
        let before = Pixels {
            width: 2,
            height: 1,
            bgra: &[0, 0, 0, 0, 1, 2, 3, 4],
        };
        let after = Pixels {
            width: 2,
            height: 1,
            bgra: &[0, 0, 0, 0, 5, 6, 7, 8],
        };
        assert_eq!(changed_pixels(&before, &before), 0);
        assert_eq!(changed_pixels(&before, &after), 1);
    }

    #[test]
    fn comparison_uses_coordinates_and_counts_resize_edges() {
        let before = Pixels {
            width: 2,
            height: 2,
            bgra: &[1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4],
        };
        let after = Pixels {
            width: 1,
            height: 3,
            bgra: &[1, 1, 1, 1, 3, 3, 3, 3, 5, 5, 5, 5],
        };
        assert_eq!(changed_pixels(&before, &after), 3);
    }

    #[test]
    fn sample_line_reports_raw_digest_and_baseline_or_comparison() {
        let first = Pixels {
            width: 1,
            height: 1,
            bgra: &[1; 4],
        };
        let current = Pixels {
            width: 1,
            height: 1,
            bgra: &[0; 4],
        };
        let owners = BTreeSet::from([(Some(42), Some("Cover\nApp"))]);
        let cover = cover_json(
            Some((100.0, true, owners)),
            "Covered",
            "OverlappingWindow",
            &BTreeSet::new(),
        );
        let record = |previous| {
            let line = sample_line(
                2,
                Duration::from_millis(1001),
                cover.clone(),
                previous,
                &current,
            );
            assert_eq!(line.lines().count(), 1);
            serde_json::from_str::<Value>(line.strip_prefix("covered_staleness_sample ").unwrap())
                .unwrap()
        };
        assert_eq!(
            record(Some(&first)),
            json!({
                "sample": 2,
                "elapsed_ms": 1001,
                "cover": {
                    "cerebellum_visibility": {"state": "Covered", "rule": "OverlappingWindow", "covering_owners": []},
                    "probe_cover": {"percent": 100.0, "fully_overlaid": true, "covering_owners": [{"pid": 42, "name": "Cover\nApp"}]},
                },
                "sha256": "df3f619804a92fdb4057192dc43dd748ea778adc52bc498ce80524c014b81119",
                "differs": true,
                "changed_pixels": 1,
            })
        );
        let unchanged = record(Some(&current));
        assert_eq!(unchanged["differs"], false);
        assert_eq!(unchanged["changed_pixels"], 0);
        let baseline = record(None);
        assert_eq!(baseline["differs"], Value::Null);
        assert_eq!(baseline["changed_pixels"], Value::Null);
    }

    fn window(id: u32, layer: f64, alpha: f64, x: f64, width: f64) -> Window {
        Window {
            pid: Some(id),
            owner_name: Some(format!("App {id}")),
            id: Some(id),
            layer: Some(layer),
            alpha: Some(alpha),
            frame: Frame::new(x, 0.0, width, 10.0).unwrap(),
            title_length: None,
        }
    }

    #[test]
    fn probe_cover_counts_union_of_opaque_windows_above_target_on_any_layer() {
        let mut windows = [
            window(1, 0.0, 1.0, -5.0, 11.0),
            window(2, 8.0, 1.0, 4.0, 5.0),
            window(3, 0.0, 0.99, 0.0, 10.0),
            window(4, 0.0, 1.0, 0.0, 10.0),
            window(5, 0.0, 1.0, 0.0, 10.0),
        ];
        assert_eq!(
            probe_cover(&windows, 4, 4),
            Some((
                90.0,
                false,
                BTreeSet::from([(Some(1), Some("App 1")), (Some(2), Some("App 2")),])
            ))
        );
        windows[1].frame = Frame::new(4.0, 0.0, 8.0, 10.0).unwrap();
        let (percent, full, _) = probe_cover(&windows, 4, 4).unwrap();
        assert_eq!(percent, 100.0);
        assert!(full);
        assert!(probe_cover(&windows, 3, 4).is_none());
    }

    #[test]
    fn largest_window_filters_owner_and_layer_then_prefers_frontmost_on_ties() {
        let mut windows = [
            window(1, 0.0, 1.0, 0.0, 10.0),
            window(2, 1.0, 1.0, 0.0, 100.0),
            window(3, 0.0, 1.0, 0.0, 20.0),
            window(4, 0.0, 1.0, 0.0, 20.0),
            window(5, 0.0, 1.0, 0.0, 200.0),
        ];
        for window in &mut windows[..4] {
            window.pid = Some(1);
        }
        assert_eq!(largest_normal_window(&windows, 1).unwrap().id, Some(3));
    }
}
