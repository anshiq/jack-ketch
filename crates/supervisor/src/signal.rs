use std::str::FromStr;

use crate::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Signal {
    Int,
    Term,
    Hup,
    Quit,
    Usr1,
    Usr2,
    Kill,
}

impl Signal {
    pub fn name(self) -> &'static str {
        match self {
            Self::Int => "SIGINT",
            Self::Term => "SIGTERM",
            Self::Hup => "SIGHUP",
            Self::Quit => "SIGQUIT",
            Self::Usr1 => "SIGUSR1",
            Self::Usr2 => "SIGUSR2",
            Self::Kill => "SIGKILL",
        }
    }

    #[cfg(unix)]
    fn raw(self) -> rustix::process::Signal {
        use rustix::process::Signal as Raw;
        match self {
            Self::Int => Raw::INT,
            Self::Term => Raw::TERM,
            Self::Hup => Raw::HUP,
            Self::Quit => Raw::QUIT,
            Self::Usr1 => Raw::USR1,
            Self::Usr2 => Raw::USR2,
            Self::Kill => Raw::KILL,
        }
    }
}

impl FromStr for Signal {
    type Err = Error;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        let lower = name.trim().to_ascii_lowercase();
        let short = lower.strip_prefix("sig").unwrap_or(&lower);
        match short {
            "int" => Ok(Self::Int),
            "term" => Ok(Self::Term),
            "hup" => Ok(Self::Hup),
            "quit" => Ok(Self::Quit),
            "usr1" => Ok(Self::Usr1),
            "usr2" => Ok(Self::Usr2),
            "kill" => Ok(Self::Kill),
            _ => Err(Error::UnknownSignal(name.to_owned())),
        }
    }
}

#[cfg(unix)]
pub(crate) fn signal_group(pid: u32, signal: Signal) -> Result<(), Error> {
    use rustix::io::Errno;
    use rustix::process::{Pid, kill_process_group};

    let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
        return Err(Error::Signal(format!("invalid pid {pid}")));
    };
    match kill_process_group(pid, signal.raw()) {
        Ok(()) | Err(Errno::SRCH) => Ok(()),
        Err(err) => Err(Error::Signal(err.to_string())),
    }
}

#[cfg(unix)]
pub fn pid_alive(pid: u32) -> bool {
    use rustix::io::Errno;
    use rustix::process::{Pid, test_kill_process};

    if pid == 0 {
        return false;
    }
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        && let Some(close) = stat.rfind(')')
        && let Some(state) = stat[close + 1..].split_whitespace().next()
    {
        return state != "Z" && state != "X";
    }
    let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else { return false };
    matches!(test_kill_process(pid), Ok(()) | Err(Errno::PERM))
}

#[cfg(unix)]
pub(crate) fn signal_name(raw: i32) -> String {
    match raw {
        1 => "SIGHUP".into(),
        2 => "SIGINT".into(),
        3 => "SIGQUIT".into(),
        6 => "SIGABRT".into(),
        9 => "SIGKILL".into(),
        11 => "SIGSEGV".into(),
        13 => "SIGPIPE".into(),
        15 => "SIGTERM".into(),
        other => format!("signal {other}"),
    }
}

#[cfg(windows)]
pub(crate) fn signal_group(pid: u32, signal: Signal) -> Result<(), Error> {
    match signal {
        Signal::Usr1 | Signal::Usr2 => Err(Error::Signal(format!("{} has no Windows equivalent", signal.name()))),
        _ => {
            if !crate::cgroup::kill_tree(pid) {
                crate::procfs::kill(pid);
            }
            Ok(())
        }
    }
}

#[cfg(windows)]
pub fn pid_alive(pid: u32) -> bool {
    crate::procfs::alive(pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_names_case_insensitively_with_or_without_prefix() {
        assert_eq!("SIGTERM".parse::<Signal>(), Ok(Signal::Term));
        assert_eq!("int".parse::<Signal>(), Ok(Signal::Int));
        assert_eq!("SigUsr2".parse::<Signal>(), Ok(Signal::Usr2));
        assert_eq!("SIGSTOP".parse::<Signal>(), Err(Error::UnknownSignal("SIGSTOP".into())));
    }

    #[test]
    fn own_pid_is_alive_and_absurd_pid_is_not() {
        assert!(pid_alive(std::process::id()));
        assert!(!pid_alive(0));
        assert!(!pid_alive(i32::MAX as u32));
    }
}
