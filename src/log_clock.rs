//! Fork: local wall-clock time on daemon log lines, to the millisecond, so a
//! log can be lined up with what the user did and with other logs.

use std::time::{SystemTime, UNIX_EPOCH};

use tracing_subscriber::fmt::{format::Writer, time::FormatTime};

pub struct LocalClock;

impl FormatTime for LocalClock {
    fn format_time(&self, w: &mut Writer<'_>) -> std::fmt::Result {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let (date, time) = civil(now.as_secs() as i64 + offset(now.as_secs() as i64));
        write!(
            w,
            "{}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
            date.0,
            date.1,
            date.2,
            time / 3600,
            time / 60 % 60,
            time % 60,
            now.subsec_millis()
        )
    }
}

/// Seconds east of UTC at that moment, from the system's time zone.
#[cfg(unix)]
fn offset(seconds: i64) -> i64 {
    // Same field order on macOS and glibc; only the offset is read.
    #[repr(C)]
    struct Tm {
        sec: i32,
        min: i32,
        hour: i32,
        mday: i32,
        mon: i32,
        year: i32,
        wday: i32,
        yday: i32,
        isdst: i32,
        gmtoff: i64,
        zone: *const std::ffi::c_char,
    }
    // `long` is 64 bits on every unix target this builds for.
    const _: () = assert!(size_of::<std::ffi::c_long>() == 8);
    unsafe extern "C" {
        fn localtime_r(time: *const i64, result: *mut Tm) -> *mut Tm;
    }
    let mut tm = std::mem::MaybeUninit::<Tm>::zeroed();
    // SAFETY: localtime_r only writes the struct it is given, and time_t is
    // 64 bits on every unix target this builds for.
    let filled = unsafe { localtime_r(&seconds, tm.as_mut_ptr()) };
    if filled.is_null() {
        return 0;
    }
    // SAFETY: localtime_r filled it.
    unsafe { tm.assume_init() }.gmtoff
}

#[cfg(not(unix))]
fn offset(_: i64) -> i64 {
    0
}

/// (year, month, day) and seconds into the day, from seconds since 1970.
fn civil(seconds: i64) -> ((i64, u32, u32), i64) {
    let days = seconds.div_euclid(86_400);
    let time = seconds.rem_euclid(86_400);
    // Howard Hinnant's days-to-civil algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    ((year, month, day), time)
}

#[cfg(test)]
mod tests {
    use super::civil;

    #[test]
    fn civil_dates_match_known_days() {
        assert_eq!(civil(0), ((1970, 1, 1), 0));
        assert_eq!(civil(951_782_400), ((2000, 2, 29), 0));
        assert_eq!(civil(1_709_251_199), ((2024, 2, 29), 86_399));
        assert_eq!(
            civil(1_798_000_000),
            ((2026, 12, 23), 4 * 3600 + 26 * 60 + 40)
        );
    }
}
