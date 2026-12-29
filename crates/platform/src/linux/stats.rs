//! Processor, memory, disks, network traffic. Read only while something shows them.
use crate::util;
use smooth_core::flow::{Count, Flow};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_ulong, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Disk {
    /// There are no drive letters here: always `/`, and `label` is where the disk is mounted.
    pub letter: char,
    pub label: String,
    pub free: u64,
    pub total: u64,
    /// How much of the time the drive it is on was at work, 0–1.
    pub busy: f32,
}
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Stats {
    /// 0–1.
    pub cpu: f32,
    pub mem_used: u64,
    pub mem_total: u64,
    pub disks: Vec<Disk>,
    /// Bytes per second.
    pub down: f64,
    pub up: f64,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Process {
    pub exe: String,
    pub cpu: f32,
    pub memory: u64,
}

#[derive(Default)]
pub struct Sampler {
    cpu: (u64, u64),
    net: Flow,
    net_at: Option<Instant>,
    /// Milliseconds at work of each drive, by its name, and when that was read.
    drives: HashMap<String, (u64, Instant)>,
    /// `(start_time, user + system)` per PID for `top()`.
    per_process: HashMap<u32, (u64, u64)>,
    process_total: u64,
    top_at: Option<Instant>,
}

fn cpu_times() -> (u64, u64) {
    util::read("/proc/stat").and_then(|s| parse_cpu(&s)).unwrap_or_default()
}

impl Sampler {
    pub fn sample(&mut self, disks: bool, disk_activity: bool) -> Stats {
        let (idle, total) = cpu_times();
        let (di, dt) = (idle.saturating_sub(self.cpu.0), total.saturating_sub(self.cpu.1));
        let first = self.cpu.1 == 0;
        self.cpu = (idle, total);
        let (mem_used, mem_total) = util::read("/proc/meminfo").and_then(|s| parse_memory(&s)).unwrap_or_default();
        let traffic = traffic();
        let now = Instant::now();
        let secs = self.net_at.replace(now).map_or(0.0, |at| (now - at).as_secs_f64());
        let (down, up) = self.net.speed(traffic, secs);
        let mut list = if disks { measured() } else { vec![] };
        if disk_activity && !list.is_empty() {
            self.activity(&mut list);
        } else {
            self.drives.clear();
        }
        let cpu = if first || dt == 0 { 0.0 } else { (1.0 - di as f32 / dt as f32).clamp(0.0, 1.0) };
        Stats { cpu, mem_used, mem_total, disks: list.into_iter().map(|(_, d)| d).collect(), down, up }
    }

    /// Partitions of one drive share its activity.
    fn activity(&mut self, disks: &mut [(Mount, Disk)]) {
        let table = util::read("/proc/diskstats").unwrap_or_default();
        let now = Instant::now();
        let mut seen = HashMap::new();
        for (mount, d) in disks {
            let Some(name) = drive(&mount.device) else { continue };
            let Some(ms) = parse_ticks(&table, &name) else { continue };
            d.busy = self.drives.get(&name).map_or(0.0, |(was, at)| busy(ms.saturating_sub(*was), now - *at));
            seen.insert(name, (ms, now));
        }
        self.drives = seen;
    }

    /// Drop cached per-process timings so reopening the widget starts fresh.
    pub fn clear_top(&mut self) {
        self.per_process.clear();
        self.process_total = 0;
        self.top_at = None;
    }

    /// The hungriest programs, processes of one program added together.
    pub fn top(&mut self, n: usize, by_memory: bool) -> Vec<Process> {
        let now = Instant::now();
        // When the widget was closed (e.g. with no stats island on the bar), old deltas are stale.
        if self.top_at.is_some_and(|t| now.saturating_duration_since(t) > Duration::from_secs(5)) {
            self.clear_top();
        }
        let mut by_exe: HashMap<String, (f32, u64)> = HashMap::new();
        let mut seen = HashMap::with_capacity(self.per_process.len());
        let (_, total) = cpu_times();
        let dt = total.saturating_sub(self.process_total).max(1);
        let Ok(proc) = std::fs::read_dir("/proc") else { return vec![] };
        for entry in proc.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            let dir = entry.path();
            // Kernel threads have no memory of their own, and are left out by this.
            let Some(memory) = util::read(dir.join("status")).and_then(|s| kilobytes(&s, "RssAnon:")) else { continue };
            let Some((name, started, used)) = util::read(dir.join("stat")).and_then(|s| parse_process(&s)) else { continue };
            // Where programs of other users lie is not told, so the name has to do.
            let exe = std::fs::read_link(dir.join("exe")).map_or(name, |p| p.to_string_lossy().trim_end_matches(" (deleted)").to_string());
            let cpu = process_cpu(self.per_process.get(&pid).copied(), started, used, dt);
            seen.insert(pid, (started, used));
            let sum = by_exe.entry(exe).or_insert((0.0, 0));
            sum.0 += cpu;
            sum.1 += memory;
        }
        self.per_process = seen;
        self.process_total = total;
        self.top_at = Some(now);
        let mut out: Vec<Process> = by_exe.into_iter().map(|(exe, (cpu, memory))| Process { exe, cpu, memory }).collect();
        if by_memory {
            out.sort_by_key(|p| Reverse(p.memory));
        } else {
            out.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then(b.memory.cmp(&a.memory)));
        }
        out.truncate(n);
        out
    }
}

fn process_cpu(old: Option<(u64, u64)>, created: u64, used: u64, dt: u64) -> f32 {
    match old {
        // Ignore a reused PID so a new process does not inherit an old one's CPU delta.
        Some((old_created, old_used)) if old_created == created && dt > 0 => used.saturating_sub(old_used) as f32 / dt as f32,
        _ => 0.0,
    }
}

/// Idle and total time of all processors together, in clock ticks.
fn parse_cpu(stat: &str) -> Option<(u64, u64)> {
    let mut words = stat.lines().next()?.split_ascii_whitespace();
    if words.next()? != "cpu" {
        return None;
    }
    // user, nice, system, idle, iowait, irq, softirq, steal. Time for guests is part of user already.
    let t: Vec<u64> = words.take(8).map_while(|w| w.parse().ok()).collect();
    Some((t.get(3)? + t.get(4).copied().unwrap_or(0), t.iter().sum()))
}

/// The name, the time of birth and the time at work from `/proc/<pid>/stat`, in clock ticks.
fn parse_process(stat: &str) -> Option<(String, u64, u64)> {
    // The name is in brackets, and may have brackets and spaces of its own.
    let (head, tail) = stat.rsplit_once(')')?;
    let name = head.split_once('(')?.1;
    let mut words = tail.split_ascii_whitespace().skip(11);
    let used = words.next()?.parse::<u64>().ok()? + words.next()?.parse::<u64>().ok()?;
    let started = words.nth(6)?.parse().ok()?;
    Some((name.to_string(), started, used))
}

/// A line like `RssAnon:   1234 kB`, in bytes.
fn kilobytes(text: &str, key: &str) -> Option<u64> {
    let value = text.lines().find_map(|l| l.strip_prefix(key))?;
    Some(value.split_ascii_whitespace().next()?.parse::<u64>().ok()? * 1024)
}

/// Used and total bytes, from `/proc/meminfo`.
fn parse_memory(meminfo: &str) -> Option<(u64, u64)> {
    let total = kilobytes(meminfo, "MemTotal:")?;
    Some((total.saturating_sub(kilobytes(meminfo, "MemAvailable:")?), total))
}

fn traffic() -> Option<Count> {
    // Only the interface that leads to the internet; virtual ones would count twice.
    let name = parse_route(&util::read("/proc/net/route")?, [1, 1, 1, 1])?;
    let (down, up) = parse_dev(&util::read("/proc/net/dev")?, &name)?;
    let adapter = util::read(format!("/sys/class/net/{name}/ifindex"))?.trim().parse().ok()?;
    Some(Count { adapter, down, up })
}

/// The interface the way to `to` goes through, from `/proc/net/route`: the narrowest route that holds it, then the cheapest.
fn parse_route(route: &str, to: [u8; 4]) -> Option<String> {
    // Addresses are written as the number they are in memory.
    let to = u32::from_ne_bytes(to);
    let routes = route.lines().skip(1).filter_map(|l| {
        let w: Vec<&str> = l.split_ascii_whitespace().collect();
        let hex = |i: usize| u32::from_str_radix(w.get(i)?, 16).ok();
        let (dest, flags, metric, mask) = (hex(1)?, hex(3)?, w.get(6)?.parse::<u32>().ok()?, hex(7)?);
        // 1: the route is up.
        (flags & 1 != 0 && to & mask == dest).then_some((mask.count_ones(), Reverse(metric), w[0]))
    });
    routes.max().map(|r| r.2.to_string())
}

/// Bytes received and sent by an interface, from `/proc/net/dev`.
fn parse_dev(dev: &str, name: &str) -> Option<(u64, u64)> {
    let (_, counts) = dev.lines().find_map(|l| l.split_once(':').filter(|(n, _)| n.trim() == name))?;
    let mut words = counts.split_ascii_whitespace();
    Some((words.next()?.parse().ok()?, words.nth(7)?.parse().ok()?))
}

/// Milliseconds a drive has spent at work, from `/proc/diskstats`.
fn parse_ticks(diskstats: &str, name: &str) -> Option<u64> {
    diskstats.lines().find_map(|l| {
        let mut words = l.split_ascii_whitespace().skip(2);
        if words.next()? != name {
            return None;
        }
        words.nth(9)?.parse().ok()
    })
}

/// The part of the time between two readings that the drive was at work.
fn busy(ms: u64, of: Duration) -> f32 {
    if of.is_zero() {
        return 0.0;
    }
    (ms as f64 / (of.as_secs_f64() * 1000.0)).min(1.0) as f32
}

/// The whole drive under a device: the one a partition is on, and below encryption or volume groups the first one.
fn drive(device: &str) -> Option<String> {
    let mut block = Path::new("/sys/class/block").join(std::fs::canonicalize(device).ok()?.file_name()?);
    // There are only a few layers.
    for _ in 0..8 {
        let real = std::fs::canonicalize(&block).ok()?;
        if real.join("partition").exists() {
            block = real.parent()?.into();
        } else if let Some(under) = std::fs::read_dir(real.join("slaves")).ok().and_then(|d| d.flatten().map(|e| e.path()).min()) {
            block = under;
        } else {
            return Some(real.file_name()?.to_string_lossy().into_owned());
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Mount {
    pub device: String,
    pub point: PathBuf,
}

/// The disks in `/proc/mounts` that hold files, each device once, where it is mounted highest.
fn parse_mounts(mounts: &str) -> Vec<Mount> {
    const KINDS: [&str; 13] = ["bcachefs", "btrfs", "exfat", "ext2", "ext3", "ext4", "f2fs", "fuseblk", "jfs", "ntfs3", "vfat", "xfs", "zfs"];
    let mut out: Vec<Mount> = vec![];
    for line in mounts.lines() {
        let mut words = line.split(' ');
        let (Some(device), Some(point), Some(kind)) = (words.next(), words.next(), words.next()) else { continue };
        let real = if kind == "zfs" { true } else { device.starts_with("/dev/") && !device.starts_with("/dev/loop") };
        if !real || !KINDS.contains(&kind) {
            continue;
        }
        // The sets of one ZFS pool share its space.
        let device = unescape(if kind == "zfs" { device.split('/').next().unwrap_or(device) } else { device });
        let point = PathBuf::from(unescape(point));
        if point.starts_with("/boot") || point.starts_with("/efi") {
            continue;
        }
        match out.iter_mut().find(|m| m.device == device) {
            Some(m) if point.components().count() < m.point.components().count() => m.point = point,
            Some(_) => {}
            None => out.push(Mount { device, point }),
        }
    }
    out
}

/// `/proc/mounts` writes spaces and the like as `\040`.
fn unescape(s: &str) -> String {
    let mut parts = s.split('\\');
    let mut out = parts.next().unwrap_or_default().as_bytes().to_vec();
    for part in parts {
        match part.get(..3).and_then(|octal| u8::from_str_radix(octal, 8).ok()) {
            Some(byte) => {
                out.push(byte);
                out.extend_from_slice(&part.as_bytes()[3..]);
            }
            None => {
                out.push(b'\\');
                out.extend_from_slice(part.as_bytes());
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The disks that are built in, or behave like it.
pub(crate) fn fixed() -> Vec<Mount> {
    let removable = |m: &Mount| drive(&m.device).and_then(|d| util::read(format!("/sys/class/block/{d}/removable"))).is_some_and(|s| s.trim() == "1");
    let mut mounts = parse_mounts(&util::read("/proc/self/mounts").unwrap_or_default());
    // The system counts wherever it is.
    mounts.retain(|m| m.point == Path::new("/") || !removable(m));
    mounts
}

extern "C" {
    fn statvfs(path: *const c_char, out: *mut c_ulong) -> c_int;
}
/// Bytes free to the user, and in total.
fn space(point: &Path) -> Option<(u64, u64)> {
    let path = CString::new(point.as_os_str().as_bytes()).ok()?;
    // `struct statvfs` is all `unsigned long` at its start: block size, fragment size, blocks, free, free to users. The
    // array has room to spare for the rest of it.
    let mut out = [0 as c_ulong; 40];
    (unsafe { statvfs(path.as_ptr(), out.as_mut_ptr()) } == 0).then(|| {
        // Narrower than this on 32-bit systems.
        #[allow(clippy::unnecessary_cast)]
        let bytes = |blocks: c_ulong| blocks as u64 * out[1] as u64;
        (bytes(out[4]), bytes(out[2]))
    })
}

fn measured() -> Vec<(Mount, Disk)> {
    let measure = |m: Mount| {
        let (free, total) = space(&m.point).filter(|s| s.1 > 0)?;
        let disk = Disk { letter: '/', label: m.point.to_string_lossy().into_owned(), free, total, busy: 0.0 };
        Some((m, disk))
    };
    fixed().into_iter().filter_map(measure).collect()
}
pub fn disks() -> Vec<Disk> {
    measured().into_iter().map(|(_, d)| d).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processor_and_memory() {
        assert_eq!(parse_cpu("cpu  10 1 5 70 4 2 3 5 9 9\ncpu0 1 1 1 1\n"), Some((74, 100)));
        assert_eq!(parse_cpu("intr 1"), None);
        assert_eq!(parse_memory("MemTotal:  1000 kB\nMemFree: 1 kB\nMemAvailable: 400 kB\n"), Some((600 * 1024, 1000 * 1024)));
        assert_eq!(parse_memory("MemTotal:  1000 kB\n"), None);
    }

    #[test]
    fn a_process() {
        let stat = "42 (a) b (c) S 1 2 3 4 5 6 7 8 9 10 30 12 0 0 20 0 1 0 999 5 5";
        assert_eq!(parse_process(stat), Some(("a) b (c".into(), 999, 42)));
        assert_eq!(parse_process("42 (cut) S 1"), None);
        assert_eq!(process_cpu(None, 10, 50, 100), 0.0);
        assert_eq!(process_cpu(Some((10, 20)), 10, 45, 100), 0.25);
        assert_eq!(process_cpu(Some((10, 20)), 99, 45, 100), 0.0);
    }

    #[test]
    fn the_way_to_the_internet() {
        type Route<'a> = (&'a str, [u8; 4], u32, u32, [u8; 4]);
        let route = |lines: &[Route]| {
            let hex = |a: [u8; 4]| format!("{:08X}", u32::from_ne_bytes(a));
            let lines = lines.iter().map(|(name, dest, flags, metric, mask)| format!("{name}\t{}\t0\t{flags:04X}\t0\t0\t{metric}\t{}\t0\t0\t0\n", hex(*dest), hex(*mask)));
            parse_route(&format!("Iface\tDestination\n{}", lines.collect::<String>()), [1, 1, 1, 1])
        };
        let (all, half) = ([0; 4], [128, 0, 0, 0]);
        assert_eq!(route(&[("wlan0", all, 3, 600, all), ("eth0", all, 3, 100, all), ("lan", [192, 168, 0, 0], 1, 0, [255, 255, 0, 0])]), Some("eth0".into()));
        assert_eq!(route(&[("eth0", all, 3, 0, all), ("tun0", all, 3, 50, half)]), Some("tun0".into()), "a VPN that takes both halves");
        assert_eq!(route(&[("eth0", all, 2, 0, all)]), None, "down");
    }

    #[test]
    fn counted_by_the_kernel() {
        let dev = "Inter-| Receive\n face |bytes\n  eth0:123 2 0 0 0 0 0 0 456 7\n";
        assert_eq!((parse_dev(dev, "eth0"), parse_dev(dev, "eth")), (Some((123, 456)), None));
        let disks = " 259 0 nvme0n1 1 2 3 4 5 6 7 8 9 250 11\n 259 1 nvme0n1p1 1 2 3 4 5 6 7 8 9 99 11\n";
        assert_eq!((parse_ticks(disks, "nvme0n1"), parse_ticks(disks, "sda")), (Some(250), None));
        assert_eq!(busy(250, Duration::from_secs(1)), 0.25);
        assert_eq!((busy(2000, Duration::from_secs(1)), busy(1, Duration::ZERO)), (1.0, 0.0));
    }

    #[test]
    fn disks_that_hold_files() {
        let mounts = "proc /proc proc rw 0 0\n\
            /dev/sda2 /home btrfs rw 0 0\n\
            /dev/sda2 / btrfs rw 0 0\n\
            /dev/sda1 /boot/efi vfat rw 0 0\n\
            /dev/loop3 /snap/x squashfs ro 0 0\n\
            /dev/sdb1 /mnt/My\\040Games ext4 rw 0 0\n\
            tank/a /tank/a zfs rw 0 0\n\
            tank /tank zfs rw 0 0\n\
            server:/x /mnt/nfs nfs rw 0 0\n";
        let got: Vec<_> = parse_mounts(mounts).into_iter().map(|m| (m.device, m.point)).collect();
        let want = [("/dev/sda2", "/"), ("/dev/sdb1", "/mnt/My Games"), ("tank", "/tank")].map(|(d, p)| (d.to_string(), PathBuf::from(p)));
        assert_eq!(got, want);
        assert_eq!((unescape(r"a\134b"), unescape(r"a\zz")), (r"a\b".into(), r"a\zz".into()));
    }

    #[test]
    fn reads_this_machine() {
        let mut s = Sampler::default();
        s.drives.insert("sda".into(), (1, Instant::now()));
        let out = s.sample(false, false);
        assert!(out.mem_total > 0 && out.disks.is_empty() && s.drives.is_empty());
        assert!(space(Path::new("/")).is_some_and(|(free, total)| free <= total && total > 0));
        let me = std::env::current_exe().unwrap().to_string_lossy().into_owned();
        assert!(s.top(usize::MAX, true).iter().any(|p| p.exe == me && p.memory > 0));
        s.clear_top();
        assert!(s.per_process.is_empty() && s.process_total == 0 && s.top_at.is_none());
    }
}
