//! Process metrics: resident memory and CPU time.

use std::time::Duration;

/// Current resident set size in MB.
#[allow(deprecated)]
pub fn rss_mb() -> f64 {
    // SAFETY: plain mach call filling a zeroed POD struct of the declared size.
    unsafe {
        let mut info: libc::mach_task_basic_info = std::mem::zeroed();
        let mut count = (std::mem::size_of::<libc::mach_task_basic_info>()
            / std::mem::size_of::<libc::natural_t>())
            as libc::mach_msg_type_number_t;
        let kr = libc::task_info(
            libc::mach_task_self(),
            libc::MACH_TASK_BASIC_INFO as libc::task_flavor_t,
            &mut info as *mut _ as libc::task_info_t,
            &mut count,
        );
        if kr == 0 {
            info.resident_size as f64 / (1024.0 * 1024.0)
        } else {
            0.0
        }
    }
}

/// Total user+system CPU time consumed by the process so far.
pub fn cpu_time() -> Duration {
    // SAFETY: getrusage fills a zeroed rusage.
    unsafe {
        let mut ru: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut ru);
        let tv = |t: libc::timeval| Duration::new(t.tv_sec as u64, t.tv_usec as u32 * 1000);
        tv(ru.ru_utime) + tv(ru.ru_stime)
    }
}
