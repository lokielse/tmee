//! Clock times where the user is.

use tmee_l10n::tr;

/// The short names of the months, in English.
pub(crate) const MONTHS: [&str; 12] = [t!("Jan"), t!("Feb"), t!("Mar"), t!("Apr"), t!("May"), t!("Jun"), t!("Jul"), t!("Aug"), t!("Sep"), t!("Oct"), t!("Nov"), t!("Dec")];

/// Unix seconds in the local time zone.
pub(crate) fn local_time(t: i64) -> libc::tm {
    // SAFETY: `tm` is plain data that localtime_r fills in; it outlives the call.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    }
}

/// "2026-12-18 10:02"
pub(crate) fn date_time(unix_ms: i64) -> String {
    let t = local_time(unix_ms.div_euclid(1000));
    format!("{}-{:02}-{:02} {:02}:{:02}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday, t.tm_hour, t.tm_min)
}

/// "Dec 18", in the language of the app.
pub(crate) fn day(unix_ms: i64) -> String {
    let t = local_time(unix_ms.div_euclid(1000));
    trf!("{month} {day}", month = tr(MONTHS[t.tm_mon.clamp(0, 11) as usize]), day = t.tm_mday)
}
