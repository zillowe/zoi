//! How much memory the machine has free.

/// `MemAvailable` in `meminfo` (`/proc/meminfo`), in bytes: what programs can
/// have without other memory being moved to the swap space.
fn mem_available(meminfo: &str) -> Option<u64> {
    meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

/// How many bytes one piece of work may take, so that the machine does not
/// run out of memory: three quarters of what is free now. `None` where that
/// is not known (only Linux tells).
#[must_use]
pub fn budget() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    Some(mem_available(&meminfo)? / 4 * 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_free_memory_is_read_from_meminfo() {
        let meminfo =
            "MemTotal:  16314536 kB\nMemFree: 1 kB\nMemAvailable:    2048 kB\n";
        assert_eq!(mem_available(meminfo), Some(2 << 20));
        assert_eq!(mem_available("MemTotal: 1 kB\n"), None);
        assert_eq!(mem_available("MemAvailable: much\n"), None);
    }
}
