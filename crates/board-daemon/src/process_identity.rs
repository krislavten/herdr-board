//! OS identity for a managed Pi process. A PID by itself is not a lifetime.

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Identity {
    pub pid: u32,
    pub generation: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Observation {
    Live(Identity),
    Gone,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Mismatch {
    Gone,
    Replaced(Identity),
}

/// In-memory evidence for one bound run identity, not a durable classification.
/// Call once per valid sampling interval; a failed sample must be passed as
/// Unknown so it breaks the consecutive-observation requirement.
#[derive(Default)]
pub(crate) struct Confirmation {
    previous: Option<(Identity, Mismatch)>,
}

impl Confirmation {
    pub fn sample(&mut self, expected: &Identity, observed: Observation) -> Option<Mismatch> {
        let mismatch = match observed {
            Observation::Gone => Some(Mismatch::Gone),
            Observation::Live(actual)
                if actual.pid != expected.pid || actual.generation != expected.generation =>
            {
                Some(Mismatch::Replaced(actual))
            }
            _ => None,
        };
        let sample = mismatch.map(|mismatch| (expected.clone(), mismatch));
        let previous = std::mem::replace(&mut self.previous, sample);
        previous
            .filter(|old| self.previous.as_ref() == Some(old))
            .map(|(_, reason)| reason)
    }
}

pub(crate) fn observe(pid: u32) -> Observation {
    match libc::pid_t::try_from(pid) {
        Ok(pid) if pid > 0 => observe_platform(pid),
        _ => Observation::Unknown,
    }
}

/// Signal zero never stops a process. Only ESRCH confirms absence; finding the
/// PID or not having permission tells us nothing about its generation.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn confirm_absent(pid: libc::pid_t) -> Observation {
    // SAFETY: observe() has checked that pid is positive, and signal 0 does not kill it.
    if unsafe { libc::kill(pid, 0) } != 0
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    {
        Observation::Gone
    } else {
        Observation::Unknown
    }
}

#[cfg(target_os = "macos")]
fn observe_platform(pid: libc::pid_t) -> Observation {
    use std::mem::{size_of, MaybeUninit};

    let mut info = MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: info is writable and correctly sized/aligned for PROC_PIDTBSDINFO.
    let bytes = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if bytes == 0 {
        // A failed inspection alone is not proof of exit.
        return confirm_absent(pid);
    }
    if bytes != size {
        return Observation::Unknown;
    }
    // SAFETY: proc_pidinfo reported that it filled the complete structure.
    let info = unsafe { info.assume_init() };
    if info.pbi_pid != pid as u32 {
        return Observation::Unknown;
    }
    if info.pbi_status == libc::SZOMB {
        return Observation::Gone;
    }
    if info.pbi_start_tvsec == 0 || info.pbi_start_tvusec >= 1_000_000 {
        return Observation::Unknown;
    }
    Observation::Live(Identity {
        pid: info.pbi_pid,
        generation: format!("darwin:{}:{}", info.pbi_start_tvsec, info.pbi_start_tvusec),
    })
}

#[cfg(target_os = "linux")]
fn observe_platform(pid: libc::pid_t) -> Observation {
    use std::fs;
    use std::io::ErrorKind;

    let stat = match fs::read(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat,
        Err(e) if e.kind() == ErrorKind::NotFound => return confirm_absent(pid),
        Err(_) => return Observation::Unknown,
    };
    let Some((state, ticks)) = linux_stat(pid, &stat) else {
        return Observation::Unknown;
    };
    if matches!(state, b'Z' | b'X' | b'x') {
        return Observation::Gone;
    }
    let Ok(boot) = fs::read_to_string("/proc/sys/kernel/random/boot_id") else {
        return Observation::Unknown;
    };
    let boot = boot.trim();
    if boot.len() != 36
        || !boot.bytes().enumerate().all(|(i, byte)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
    {
        return Observation::Unknown;
    }
    Observation::Live(Identity {
        pid: pid as u32,
        generation: format!("linux:{boot}:{ticks}"),
    })
}

#[cfg(any(target_os = "linux", test))]
fn linux_stat(pid: libc::pid_t, stat: &[u8]) -> Option<(u8, u64)> {
    // comm (field 2) may contain spaces, non-UTF-8 bytes, or parentheses.
    let prefix = format!("{pid} (");
    if !stat.starts_with(prefix.as_bytes()) {
        return None;
    }
    let end = stat.iter().rposition(|byte| *byte == b')')?;
    let mut fields = stat
        .get(end + 1..)?
        .strip_prefix(b" ")?
        .split(|b| b.is_ascii_whitespace())
        .filter(|field| !field.is_empty());
    let [state] = fields.next()? else {
        return None;
    }; // field 3
    let ticks = std::str::from_utf8(fields.nth(18)?).ok()?.parse().ok()?; // field 22
    Some((*state, ticks))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn observe_platform(_pid: libc::pid_t) -> Observation {
    Observation::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_linux_pid_start_ticks_independently_of_process_name() {
        let stat = b"123 (a \xff name) (test)) S 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 98765432 23";
        assert_eq!(linux_stat(123, stat), Some((b'S', 98_765_432)));
        assert_eq!(linux_stat(124, stat), None);
        assert_eq!(linux_stat(123, b"123 (name with spaces) S 4 5"), None);
    }

    #[test]
    fn invalid_pids_are_never_inspected() {
        assert_eq!(observe(0), Observation::Unknown);
        assert_eq!(observe(u32::MAX), Observation::Unknown);
    }

    fn identity(pid: u32, generation: &str) -> Identity {
        Identity {
            pid,
            generation: generation.into(),
        }
    }

    #[test]
    fn simultaneous_start_ticks_do_not_make_two_pids_the_same_process() {
        let mut check = Confirmation::default();
        let expected = identity(20, "same ticks");
        let other = identity(21, "same ticks");
        assert_eq!(
            check.sample(&expected, Observation::Live(other.clone())),
            None
        );
        assert_eq!(
            check.sample(&expected, Observation::Live(other.clone())),
            Some(Mismatch::Replaced(other))
        );
    }

    #[test]
    fn one_sample_never_confirms_and_unknown_or_live_break_the_sequence() {
        let mut check = Confirmation::default();
        let expected = identity(20, "original");
        assert_eq!(check.sample(&expected, Observation::Gone), None);
        assert_eq!(check.sample(&expected, Observation::Unknown), None);
        assert_eq!(check.sample(&expected, Observation::Gone), None);
        assert_eq!(
            check.sample(&expected, Observation::Live(expected.clone())),
            None
        );
        assert_eq!(check.sample(&expected, Observation::Gone), None);
        assert_eq!(
            check.sample(&expected, Observation::Gone),
            Some(Mismatch::Gone)
        );
    }

    #[test]
    fn pid_reuse_and_rebinding_require_consistent_independent_evidence() {
        let mut check = Confirmation::default();
        let prior = identity(20, "first");
        let next = identity(20, "second");
        let latter = identity(20, "third");
        assert_eq!(check.sample(&prior, Observation::Live(next.clone())), None);
        assert_eq!(
            check.sample(&prior, Observation::Live(latter.clone())),
            None
        );
        assert_eq!(check.sample(&next, Observation::Live(latter.clone())), None);
        assert_eq!(
            check.sample(&next, Observation::Live(latter.clone())),
            Some(Mismatch::Replaced(latter))
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn live_identity_is_stable_and_not_reported_after_owned_child_exits() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let pid = child.id();
        let first = observe(pid);
        let second = observe(pid);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(matches!(first, Observation::Live(_)), "{first:?}");
        assert_eq!(first, second);
        assert_eq!(observe(pid), Observation::Gone);
    }
}
