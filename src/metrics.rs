use std::fs;
use std::time::Instant;

use nix::unistd::{SysconfVar, sysconf};

/// Samples Linux `/proc` CPU utilization and RSS memory for a process group.
pub struct ProcSampler {
    clk_tck: f64,
    page_size: u64,
    prev_ticks: Option<u64>,
    prev_at: Option<Instant>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ProcMetrics {
    pub cpu_percent: f32,
    pub memory_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct HostStats {
    pub total_mem_bytes: u64,
    pub used_mem_bytes: u64,
    pub load_1m: f32,
    pub load_5m: f32,
    pub load_15m: f32,
}

/// Reads Linux host memory (`/proc/meminfo`) and load averages (`/proc/loadavg`).
pub fn read_host_stats() -> HostStats {
    let mut stats = HostStats::default();

    if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
        let mut total_kb = 0u64;
        let mut avail_kb = 0u64;
        for line in meminfo.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                total_kb = parse_kb_field(rest);
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                avail_kb = parse_kb_field(rest);
            }
        }
        stats.total_mem_bytes = total_kb.saturating_mul(1024);
        stats.used_mem_bytes = total_kb.saturating_sub(avail_kb).saturating_mul(1024);
    }

    if let Ok(loadavg) = fs::read_to_string("/proc/loadavg") {
        let mut parts = loadavg.split_whitespace();
        stats.load_1m = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
        stats.load_5m = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
        stats.load_15m = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
    }

    stats
}

fn parse_kb_field(raw: &str) -> u64 {
    raw.split_whitespace()
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
}

impl ProcSampler {
    pub fn new() -> Self {
        let clk_tck = sysconf(SysconfVar::CLK_TCK)
            .ok()
            .flatten()
            .filter(|&v| v > 0)
            .unwrap_or(100) as f64;
        let page_size = sysconf(SysconfVar::PAGE_SIZE)
            .ok()
            .flatten()
            .filter(|&v| v > 0)
            .unwrap_or(4096) as u64;

        Self {
            clk_tck,
            page_size,
            prev_ticks: None,
            prev_at: None,
        }
    }

    pub fn reset(&mut self) {
        self.prev_ticks = None;
        self.prev_at = None;
    }

    /// Samples the process group led by `root_pid` and computes CPU% since the last sample.
    pub fn sample_group(&mut self, root_pid: u32) -> ProcMetrics {
        let pgid = root_pid as i32;
        let mut total_ticks = 0u64;
        let mut total_rss_pages = 0u64;
        let mut found_any = false;

        if let Ok(entries) = fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let Some(name) = entry.file_name().to_str().map(|s| s.to_string()) else {
                    continue;
                };
                if !name.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let Ok(pid) = name.parse::<u32>() else {
                    continue;
                };

                if let Some((proc_pgrp, ticks)) = read_proc_stat(pid)
                    && (proc_pgrp == pgid || pid == root_pid)
                {
                    found_any = true;
                    total_ticks = total_ticks.saturating_add(ticks);
                    total_rss_pages = total_rss_pages.saturating_add(read_proc_rss_pages(pid));
                }
            }
        }

        if !found_any {
            if let Some((_pgrp, ticks)) = read_proc_stat(root_pid) {
                total_ticks = ticks;
                total_rss_pages = read_proc_rss_pages(root_pid);
            } else {
                self.reset();
                return ProcMetrics::default();
            }
        }

        let now = Instant::now();
        let cpu_percent = match (self.prev_ticks, self.prev_at) {
            (Some(prev_t), Some(prev_at)) => {
                let dt = now.duration_since(prev_at).as_secs_f64();
                if dt > 0.05 {
                    let delta_ticks = total_ticks.saturating_sub(prev_t) as f64;
                    let cpu_secs = delta_ticks / self.clk_tck;
                    ((cpu_secs / dt) * 100.0).max(0.0) as f32
                } else {
                    0.0
                }
            }
            _ => 0.0,
        };

        self.prev_ticks = Some(total_ticks);
        self.prev_at = Some(now);

        ProcMetrics {
            cpu_percent,
            memory_bytes: total_rss_pages.saturating_mul(self.page_size),
        }
    }
}

fn read_proc_stat(pid: u32) -> Option<(i32, u64)> {
    let raw = fs::read_to_string(format!("/proc/{}/stat", pid)).ok()?;
    let rparen = raw.rfind(')')?;
    let rest = raw.get(rparen + 2..)?;
    let fields: Vec<&str> = rest.split_whitespace().collect();

    // After "(comm) ", fields are: 0=state, 1=ppid, 2=pgrp, ..., 11=utime, 12=stime.
    let pgrp = fields.get(2)?.parse::<i32>().ok()?;
    let utime = fields.get(11)?.parse::<u64>().ok()?;
    let stime = fields.get(12)?.parse::<u64>().ok()?;
    Some((pgrp, utime.saturating_add(stime)))
}

fn read_proc_rss_pages(pid: u32) -> u64 {
    let Ok(raw) = fs::read_to_string(format!("/proc/{}/statm", pid)) else {
        return 0;
    };
    raw.split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_self_returns_nonzero_memory() {
        let mut sampler = ProcSampler::new();
        let pid = std::process::id();
        let m1 = sampler.sample_group(pid);
        assert!(m1.memory_bytes > 0);
        assert!(m1.cpu_percent >= 0.0);

        let host = read_host_stats();
        assert!(host.total_mem_bytes > 0);
    }
}
