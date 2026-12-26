//! Local UTC offset lookup for daily/hourly listening buckets (M6-03), cached
//! once by `App` so normal ticks never spawn a subprocess.

/// Parse offsets like `+0800`, `+08:00`, `+08` or `-0530` into seconds.
pub(crate) fn parse_utc_offset(text: &str) -> Option<i32> {
    let text = text.trim();
    let bytes = text.as_bytes();
    if bytes.is_empty() || (bytes[0] != b'+' && bytes[0] != b'-') {
        return None;
    }
    let sign = if bytes[0] == b'-' { -1 } else { 1 };
    let rest = &text[1..];
    let (h, m) = if let Some((hs, ms)) = rest.split_once(':') {
        (hs.parse::<i32>().ok()?, ms.parse::<i32>().ok()?)
    } else {
        match rest.len() {
            4 => (
                rest[..2].parse::<i32>().ok()?,
                rest[2..].parse::<i32>().ok()?,
            ),
            2 => (rest.parse::<i32>().ok()?, 0),
            _ => return None,
        }
    };
    if !(0..=23).contains(&h) || !(0..=59).contains(&m) {
        return None;
    }
    let secs = sign * (h * 3600 + m * 60);
    (-50_400..=50_400).contains(&secs).then_some(secs)
}

/// Query the machine's current local UTC offset in seconds (fallback UTC).
pub(crate) fn local_tz_offset_secs() -> i32 {
    static CACHE: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
    *CACHE.get_or_init(compute_local_tz_offset_secs)
}

fn compute_local_tz_offset_secs() -> i32 {
    if let Ok(out) = std::process::Command::new("date").arg("+%z").output()
        && out.status.success()
        && let Ok(text) = std::str::from_utf8(&out.stdout)
        && let Some(offset) = parse_utc_offset(text)
    {
        return offset;
    }
    #[cfg(unix)]
    if let Ok(data) = std::fs::read("/etc/localtime")
        && let Some(offset) = tzif_current_offset(&data, unix_now_secs())
    {
        return offset;
    }
    0
}

#[cfg(unix)]
fn unix_now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Minimal TZif parser (v1/v2/v3): returns `gmtoff` active at `now_secs`.
#[cfg(unix)]
fn tzif_current_offset(data: &[u8], now_secs: i64) -> Option<i32> {
    fn be32(d: &[u8], pos: usize) -> Option<i32> {
        let b: [u8; 4] = d.get(pos..pos + 4)?.try_into().ok()?;
        Some(i32::from_be_bytes(b))
    }
    fn be64(d: &[u8], pos: usize) -> Option<i64> {
        let b: [u8; 8] = d.get(pos..pos + 8)?.try_into().ok()?;
        Some(i64::from_be_bytes(b))
    }
    fn header_counts(d: &[u8], base: usize) -> Option<[usize; 6]> {
        let mut c = [0usize; 6];
        for (i, item) in c.iter_mut().enumerate() {
            *item = usize::try_from(be32(d, base + 20 + i * 4)?).ok()?;
        }
        Some(c)
    }
    fn block_size(c: &[usize; 6], time_len: usize) -> usize {
        // ttisgmtcnt, ttisstdcnt, leapcnt, timecnt, typecnt, charcnt
        c[3] * time_len + c[3] + c[4] * 6 + c[5] + c[2] * (time_len + 4) + c[1] + c[0]
    }
    if data.get(..4)? != b"TZif" {
        return None;
    }
    let version = *data.get(4)?;
    let (trans_base, time_len, counts) = if version >= b'2' {
        let c1 = header_counts(data, 0)?;
        let base2 = 44 + block_size(&c1, 4);
        (base2 + 20, 8usize, header_counts(data, base2)?)
    } else {
        (44usize, 4usize, header_counts(data, 0)?)
    };
    let timecnt = counts[3];
    let mut active_type = 0usize;
    for i in 0..timecnt {
        let pos = trans_base + i * (time_len + 1);
        let t = if time_len == 8 {
            be64(data, pos)?
        } else {
            i64::from(be32(data, pos)?)
        };
        if t > now_secs {
            break;
        }
        active_type = usize::from(*data.get(pos + time_len)?);
    }
    let ttinfo_base = trans_base + timecnt * (time_len + 1) + active_type * 6;
    be32(data, ttinfo_base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_offset_formats() {
        assert_eq!(parse_utc_offset("+0800\n"), Some(28_800));
        assert_eq!(parse_utc_offset("+05:30"), Some(19_800));
        assert_eq!(parse_utc_offset("-0530"), Some(-19_800));
        assert_eq!(parse_utc_offset("+09"), Some(32_400));
        assert_eq!(parse_utc_offset("UTC"), None);
        assert_eq!(parse_utc_offset("+2560"), None);
        assert_eq!(parse_utc_offset("+9999"), None);
    }

    #[cfg(unix)]
    #[test]
    fn local_offset_lookup_is_plausible() {
        let offset = local_tz_offset_secs();
        assert!((-50_400..=50_400).contains(&offset), "{offset}");
    }
}
